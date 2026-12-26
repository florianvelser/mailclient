//! Hintergrund-Worker eines Kontos: überträgt lokale Aktionen und gleicht
//! Ordner inkrementell mit dem Server ab.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Event, NewMail};
use crate::error::{Error, Result};
use crate::models::{Account, Folder, FolderRole, ThreadRef};
use crate::net::imap::ImapClient;
use crate::net::parse;
use crate::net::secrets::{Secrets, Service};
use crate::storage::folders::SyncState;
use crate::storage::messages::Stored;
use crate::storage::ops::{OpKind, PendingOp};
use crate::storage::{Storage, accounts, folders, messages, ops};

const SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Wenn der Server neue Mails selbst meldet, genügt das für die übrigen Ordner.
const IDLE_SYNC_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Bricht das Warten schneller ab, liegt es nicht an einer üblichen Trennung.
const STABLE_IDLE: Duration = Duration::from_secs(60);
const RETRY_INTERVAL: Duration = Duration::from_secs(60);
/// Falsche Zugangsdaten nicht ständig wiederholen, sonst sperren Anbieter das Konto.
const AUTH_RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Nachrichten pro Abruf; begrenzt den Speicherbedarf auf wenige Megabyte.
const BATCH: usize = 20;

/// Umfang eines Durchlaufs, aufsteigend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Nur vorgemerkte Aktionen übertragen.
    Push,
    /// Zusätzlich den Posteingang abgleichen.
    Inbox,
    /// Alle Ordner abgleichen.
    Full,
}

pub struct Worker {
    account_id: i64,
    storage: Storage,
    secrets: Arc<Secrets>,
    events: async_channel::Sender<Event>,
    /// Bleibt zwischen den Durchläufen verbunden; nach Fehlern `None`.
    client: Option<ImapClient>,
}

impl Worker {
    pub fn new(
        account_id: i64,
        storage: Storage,
        secrets: Arc<Secrets>,
        events: async_channel::Sender<Event>,
    ) -> Self {
        Self {
            account_id,
            storage,
            secrets,
            events,
            client: None,
        }
    }

    pub async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Scope>) {
        let account_id = self.account_id;
        let mut next_sync = Instant::now();
        let mut scope = Scope::Full;
        loop {
            if scope == Scope::Full {
                self.emit(Event::SyncStarted { account_id });
            }
            match self.cycle(scope).await {
                Ok(()) if scope == Scope::Full => {
                    let pushed = self.client.as_ref().is_some_and(ImapClient::can_idle);
                    next_sync = Instant::now()
                        + if pushed {
                            IDLE_SYNC_INTERVAL
                        } else {
                            SYNC_INTERVAL
                        };
                    self.emit(Event::SyncFinished { account_id });
                }
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(account_id, %error, "Abgleich fehlgeschlagen");
                    self.client = None;
                    let delay = match error {
                        Error::Auth(_) | Error::MissingPassword | Error::Keyring(_) => {
                            AUTH_RETRY_INTERVAL
                        }
                        _ => RETRY_INTERVAL,
                    };
                    next_sync = Instant::now() + delay;
                    self.emit(Event::SyncFailed {
                        account_id,
                        message: error.to_string(),
                    });
                }
            }

            let waiting_since = Instant::now();
            let mut received = None;
            let wake = async {
                tokio::select! {
                    command = commands.recv() => received = Some(command),
                    () = tokio::time::sleep_until(next_sync) => {}
                }
            };
            let pushed = match self.wait(wake).await {
                Ok(pushed) => pushed,
                Err(error) => {
                    // Server trennen Wartende gelegentlich; dann einfach neu verbinden.
                    tracing::info!(account_id, %error, "Warten auf neue Mails unterbrochen");
                    self.client = None;
                    if waiting_since.elapsed() < STABLE_IDLE {
                        next_sync = next_sync.min(Instant::now() + RETRY_INTERVAL);
                        if received.is_none() {
                            tokio::select! {
                                command = commands.recv() => received = Some(command),
                                () = tokio::time::sleep_until(next_sync) => {}
                            }
                        }
                    }
                    false
                }
            };
            scope = match received {
                Some(Some(scope)) => scope,
                Some(None) => return,
                None if pushed => Scope::Inbox,
                None => Scope::Full,
            };
            while let Ok(command) = commands.try_recv() {
                scope = scope.max(command);
            }
        }
    }

    /// Wartet, bis `wake` fertig ist oder der Server im Posteingang etwas Neues
    /// meldet; nur dann ist das Ergebnis `true`.
    async fn wait(&mut self, wake: impl Future<Output = ()>) -> Result<bool> {
        let inbox = self.inbox().await?;
        let (Some(client), Some(inbox)) = (
            self.client.as_mut().filter(|client| client.can_idle()),
            inbox,
        ) else {
            wake.await;
            return Ok(false);
        };
        let selected = client.select(&inbox.path).await?;
        let known = self
            .storage
            .read(move |conn| folders::sync_state(conn, inbox.id))
            .await?;
        // Seit dem letzten Abgleich ist bereits etwas eingetroffen.
        if known.uid_next.is_some() && selected.uid_next > known.uid_next {
            return Ok(true);
        }
        client.idle(selected.exists, wake).await
    }

    fn emit(&self, event: Event) {
        let _ = self.events.try_send(event);
    }

    async fn cycle(&mut self, scope: Scope) -> Result<()> {
        let id = self.account_id;
        let account = self
            .storage
            .read(move |conn| accounts::get(conn, id))
            .await?;
        if scope == Scope::Push && !self.has_pending().await? {
            return Ok(());
        }
        let mut client = self.connected(&account).await?;
        // Bei einem Fehler wird `client` verworfen und später neu verbunden.
        self.exchange(&mut client, &account, scope).await?;
        self.client = Some(client);
        Ok(())
    }

    async fn connected(&mut self, account: &Account) -> Result<ImapClient> {
        if let Some(mut client) = self.client.take()
            && client.is_alive().await
        {
            return Ok(client);
        }
        let credential = self.secrets.credential(account, Service::Imap).await?;
        ImapClient::connect(&account.imap, &credential).await
    }

    async fn exchange(
        &mut self,
        client: &mut ImapClient,
        account: &Account,
        scope: Scope,
    ) -> Result<()> {
        // Ordner, deren Inhalt sich durch eigene Aktionen geändert hat.
        let mut dirty = self.push(client).await?;

        if scope == Scope::Full {
            let remote = client.folders().await?;
            let id = self.account_id;
            let changed = self
                .storage
                .write(move |tx| folders::reconcile(tx, id, &remote))
                .await?;
            if changed {
                self.emit(Event::Changed);
            }
            dirty.clear();
            for folder in self.folders().await? {
                self.sync_folder(client, account, &folder, &mut dirty)
                    .await?;
            }
        } else if scope == Scope::Inbox {
            dirty.extend(self.inbox().await?.map(|folder| folder.id));
        }

        // Verschobene Mails erhalten im Zielordner neue UIDs. Erst danach lassen
        // sich weitere Aktionen auf ihnen übertragen, daher eine zweite Runde.
        for _ in 0..3 {
            dirty.extend(self.push(client).await?);
            if dirty.is_empty() {
                break;
            }
            let ids = std::mem::take(&mut dirty);
            for folder in self.folders().await? {
                if ids.contains(&folder.id) {
                    self.sync_folder(client, account, &folder, &mut dirty)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn folders(&self) -> Result<Vec<Folder>> {
        let mut folders = self.storage.read(folders::list).await?;
        folders.retain(|f| f.account_id == self.account_id);
        Ok(folders)
    }

    async fn inbox(&self) -> Result<Option<Folder>> {
        let folders = self.folders().await?;
        Ok(folders.into_iter().find(|f| f.role == FolderRole::Inbox))
    }

    async fn has_pending(&self) -> Result<bool> {
        let id = self.account_id;
        self.storage
            .read(move |conn| ops::has_pending(conn, id))
            .await
    }

    /// Überträgt vorgemerkte Aktionen und meldet die betroffenen Zielordner.
    async fn push(&self, client: &mut ImapClient) -> Result<HashSet<i64>> {
        let id = self.account_id;
        let mut dirty = HashSet::new();
        loop {
            let group = self.storage.write(move |tx| ops::begin(tx, id)).await?;
            let Some(first) = group.first() else {
                break;
            };
            let ids: Vec<i64> = group.iter().map(|op| op.id).collect();
            match self.execute(client, first, &group).await {
                Ok(()) => {
                    match &first.kind {
                        OpKind::Move { target_id, .. } => {
                            dirty.insert(*target_id);
                        }
                        OpKind::Append { .. } => {
                            dirty.insert(first.folder_id);
                        }
                        _ => {}
                    }
                    self.storage
                        .write(move |tx| ops::finish(tx, &ids, chrono::Utc::now().timestamp()))
                        .await?;
                }
                Err(
                    error @ (Error::Rejected(_)
                    | Error::Invalid(_)
                    | Error::Imap(async_imap::error::Error::Append)),
                ) => {
                    // Endgültig abgelehnt: verwerfen und Serverstand wiederherstellen.
                    tracing::warn!(%error, folder = %first.folder_path, "Aktion abgelehnt");
                    dirty.insert(first.folder_id);
                    let mut notice = format!("Aktion nicht möglich: {error}");
                    if let OpKind::Append { data, .. } = &first.kind {
                        let path = self.storage.rescue(data.clone()).await?;
                        notice = format!(
                            "Ablegen in „{}“ nicht möglich, Nachricht gesichert unter {}",
                            first.folder_path,
                            path.display()
                        );
                    }
                    self.storage.write(move |tx| ops::reject(tx, &ids)).await?;
                    self.emit(Event::Notice(notice));
                    self.emit(Event::Changed);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(dirty)
    }

    async fn execute(
        &self,
        client: &mut ImapClient,
        first: &PendingOp,
        group: &[PendingOp],
    ) -> Result<()> {
        match &first.kind {
            OpKind::Create => {
                // Abgelehnt heißt hier meist: gibt es schon. Ob der Ordner
                // wirklich existiert, zeigt der nächste Abgleich der Ordnerliste.
                return match client.create(&first.folder_path).await {
                    Err(Error::Rejected(_)) => Ok(()),
                    other => other,
                };
            }
            OpKind::Append { data, draft } => {
                return client.append(&first.folder_path, data, *draft).await;
            }
            _ => {}
        }

        let selected = client.select(&first.folder_path).await?;
        let folder_id = first.folder_id;
        let known = self
            .storage
            .read(move |conn| folders::sync_state(conn, folder_id))
            .await?;
        // Mit fremder UIDVALIDITY träfe die Aktion womöglich eine andere Mail.
        if known.uid_validity != selected.uid_validity {
            return Err(Error::Rejected(
                "Der Ordner wurde auf dem Server neu aufgebaut".into(),
            ));
        }
        let uids: Vec<u32> = group.iter().filter_map(|op| op.uid).collect();
        match &first.kind {
            OpKind::Flag { flag, value } => client.store_flag(&uids, *flag, *value).await,
            OpKind::Move { target_path, .. } => client.move_to(&uids, target_path).await,
            OpKind::Expunge => client.expunge(&uids).await,
            OpKind::Create | OpKind::Append { .. } => Ok(()),
        }
    }

    async fn sync_folder(
        &mut self,
        client: &mut ImapClient,
        account: &Account,
        folder: &Folder,
        dirty: &mut HashSet<i64>,
    ) -> Result<()> {
        match self.try_sync_folder(client, account, folder, dirty).await {
            // Ein einzelner unzugänglicher Ordner hält die übrigen nicht auf.
            Err(Error::Rejected(reason)) => {
                tracing::warn!(folder = %folder.path, reason, "Ordner übersprungen");
                Ok(())
            }
            other => other,
        }
    }

    async fn try_sync_folder(
        &mut self,
        client: &mut ImapClient,
        account: &Account,
        folder: &Folder,
        dirty: &mut HashSet<i64>,
    ) -> Result<()> {
        let (account_id, folder_id) = (self.account_id, folder.id);
        let selected = client.select(&folder.path).await?;
        if selected.uid_validity.is_none() {
            return Err(Error::Rejected("Ordner ohne UIDVALIDITY".into()));
        }
        let mut state = self
            .storage
            .read(move |conn| folders::sync_state(conn, folder_id))
            .await?;
        if state.uid_validity != selected.uid_validity {
            state = SyncState {
                uid_validity: selected.uid_validity,
                highest_modseq: None,
                uid_next: None,
            };
            self.storage
                .write(move |tx| {
                    messages::reset_folder(tx, folder_id)?;
                    folders::set_sync_state(tx, folder_id, state)
                })
                .await?;
        }

        // 1. Welche Nachrichten sollen lokal vorliegen?
        let since = account.sync_period.since(chrono::Local::now().date_naive());
        let remote = if selected.exists == 0 {
            HashSet::new()
        } else {
            client.search(since).await?
        };
        let local = self
            .storage
            .read(move |conn| messages::uids(conn, folder_id))
            .await?;

        // 2. Verschwundene oder aus dem Zeitraum gefallene Nachrichten entfernen.
        let mut gone: Vec<u32> = local.difference(&remote).copied().collect();
        if !gone.is_empty() && since.is_some() && !account.prune_old {
            // Alte Kopien behalten, aber nur, solange der Server sie noch hat.
            let all = client.search(None).await?;
            gone.retain(|uid| !all.contains(uid));
        }
        let mut changed = !gone.is_empty();
        let mut kept = local.clone();
        for uid in &gone {
            kept.remove(uid);
        }
        if !gone.is_empty() {
            self.storage
                .write(move |tx| {
                    messages::delete_uids(tx, folder_id, &gone)?;
                    messages::remove_empty_threads(tx, account_id)
                })
                .await?;
        }

        // 3. Geänderte Flags; dank CONDSTORE meist ohne oder mit winziger Anfrage.
        let unchanged =
            selected.highest_modseq.is_some() && selected.highest_modseq == state.highest_modseq;
        if !kept.is_empty() && !unchanged {
            let kept: Vec<u32> = kept.into_iter().collect();
            let since_modseq = selected.highest_modseq.and(state.highest_modseq);
            let flags = client.fetch_flags(&kept, since_modseq).await?;
            changed |= self
                .storage
                .write(move |tx| {
                    let mut changed = false;
                    for (uid, flags) in flags {
                        changed |= messages::update_flags(tx, folder_id, uid, flags)?;
                    }
                    Ok(changed)
                })
                .await?;
        }
        if changed {
            self.emit(Event::Changed);
        }

        // 4. Neue Nachrichten, die neuesten zuerst.
        let departed = self
            .storage
            .write(move |tx| messages::departed(tx, folder_id, chrono::Utc::now().timestamp()))
            .await?;
        let mut new: Vec<u32> = remote
            .difference(&local)
            .filter(|uid| !departed.contains(uid))
            .copied()
            .collect();
        let mut arrived = Vec::new();
        let first_new = state.uid_next.filter(|_| folder.role == FolderRole::Inbox);
        new.sort_unstable_by(|a, b| b.cmp(a));
        for batch in new.chunks(BATCH) {
            // Aktionen des Nutzers nicht bis zum Ende eines langen Abrufs aufschieben.
            if self.has_pending().await? {
                dirty.extend(self.push(client).await?);
                client.select(&folder.path).await?;
            }
            let raw = client.fetch_messages(batch).await?;
            let parsed = tokio::task::spawn_blocking(move || {
                raw.iter().map(parse::parse).collect::<Vec<_>>()
            })
            .await?;
            arrived.extend(
                self.storage
                    .write(move |tx| {
                        let mut arrived = Vec::new();
                        for message in parsed {
                            let stored = messages::store(tx, account_id, folder_id, &message)?;
                            if let Stored::Added { thread_id, .. } = stored
                                && first_new.is_some_and(|first| message.uid >= first)
                                && !message.flags.seen
                            {
                                arrived.push(NewMail {
                                    thread: ThreadRef {
                                        id: thread_id,
                                        folder_id,
                                        everywhere: false,
                                    },
                                    from: message.from.display().to_owned(),
                                    subject: message.subject,
                                });
                            }
                        }
                        Ok(arrived)
                    })
                    .await?,
            );
            self.emit(Event::Changed);
        }
        if !arrived.is_empty() {
            self.emit(Event::NewMail(arrived));
        }

        // 5. Erst jetzt gilt der Stand als vollständig übernommen.
        state.highest_modseq = selected.highest_modseq;
        // Während des Abgleichs Eingetroffenes ist bereits übernommen.
        let seen = remote.iter().max().map(|uid| uid.saturating_add(1));
        state.uid_next = selected.uid_next.max(seen).max(state.uid_next).or(Some(1));
        let dropped = self
            .storage
            .write(move |tx| {
                folders::set_sync_state(tx, folder_id, state)?;
                messages::drop_unconfirmed(tx, folder_id)
            })
            .await?;
        if dropped > 0 {
            self.emit(Event::Changed);
        }
        Ok(())
    }
}
