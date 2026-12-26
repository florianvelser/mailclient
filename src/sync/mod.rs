//! Bindeglied zwischen UI und Hintergrundarbeit.
//!
//! Die UI ruft [`Engine::run`] auf und wartet asynchron auf das Ergebnis, ohne
//! den GTK-Main-Thread zu blockieren. Pro Konto läuft ein eigener Worker auf
//! Tokio; er meldet Änderungen als [`Event`] über einen Channel.

mod cache;
mod worker;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::error::{Error, Result};
use crate::models::{
    Account, EmailDetail, Flag, Flags, Folder, FolderRole, OutgoingAttachment, OutgoingMessage,
    Settings, Thread, ThreadRef,
};
use crate::net::imap::ImapClient;
use crate::net::secrets::{Credential, Secrets, Service};
use crate::net::{goa, parse, smtp};
use crate::render;
use crate::storage::{Storage, accounts, folders, messages, ops, settings};
use cache::MailCache;
use worker::{Scope, Worker};

/// Bis zu dieser Größe werden Nachrichten beim Öffnen von selbst vervollständigt.
const AUTOMATIC_LIMIT: usize = 10_000_000;
const MAX_MAIL: usize = 100_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    SyncStarted {
        account_id: i64,
    },
    SyncFinished {
        account_id: i64,
    },
    SyncFailed {
        account_id: i64,
        message: String,
    },
    /// Ordner, Nachrichten oder Flags haben sich geändert.
    Changed,
    /// Ungelesene Mails sind im Posteingang eingetroffen.
    NewMail(Vec<NewMail>),
    /// Hinweis für den Nutzer, der keine laufende Aktion betrifft.
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMail {
    pub thread: ThreadRef,
    pub from: String,
    pub subject: String,
}

struct WorkerHandle {
    commands: mpsc::UnboundedSender<Scope>,
    task: AbortHandle,
}

struct Inner {
    storage: Storage,
    secrets: Arc<Secrets>,
    runtime: tokio::runtime::Handle,
    events: async_channel::Sender<Event>,
    workers: Mutex<HashMap<i64, WorkerHandle>>,
    cache: MailCache,
}

#[derive(Clone)]
pub struct Engine(Arc<Inner>);

/// Was die Nachrichtenliste zeigt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListSource {
    Folder(i64),
    Search {
        account_id: i64,
        /// Ordner, aus dem heraus gesucht wird
        folder_id: i64,
        query: String,
    },
}

impl Engine {
    pub fn new(
        storage: Storage,
        runtime: tokio::runtime::Handle,
    ) -> (Self, async_channel::Receiver<Event>) {
        let (events, receiver) = async_channel::unbounded();
        let engine = Self(Arc::new(Inner {
            storage,
            secrets: Arc::new(Secrets::default()),
            runtime,
            events,
            workers: Mutex::default(),
            cache: MailCache::default(),
        }));
        (engine, receiver)
    }

    /// Führt eine Operation auf der Tokio-Runtime aus. Das zurückgegebene
    /// Future lässt sich im GLib-Main-Context abwarten; wird es verworfen,
    /// läuft die Operation trotzdem zu Ende.
    pub fn run<T, F, Fut>(&self, operation: F) -> impl Future<Output = Result<T>> + use<T, F, Fut>
    where
        F: FnOnce(Engine) -> Fut,
        T: Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let task = self.0.runtime.spawn(operation(self.clone()));
        async move { task.await? }
    }

    /// Startet die Worker aller gespeicherten Konten.
    pub async fn start(self) -> Result<Vec<Account>> {
        let accounts = self.accounts().await?;
        for account in &accounts {
            self.spawn_worker(account.id);
        }
        Ok(accounts)
    }

    fn spawn_worker(&self, account_id: i64) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let worker = Worker::new(
            account_id,
            self.0.storage.clone(),
            self.0.secrets.clone(),
            self.0.events.clone(),
        );
        let task = self.0.runtime.spawn(worker.run(receiver)).abort_handle();
        let previous = self
            .workers()
            .insert(account_id, WorkerHandle { commands, task });
        if let Some(previous) = previous {
            previous.task.abort();
        }
    }

    fn workers(&self) -> std::sync::MutexGuard<'_, HashMap<i64, WorkerHandle>> {
        self.0
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Stößt bei allen Konten einen vollständigen Abgleich an.
    pub fn sync_all(&self) {
        for worker in self.workers().values() {
            let _ = worker.commands.send(Scope::Full);
        }
    }

    /// Lässt vorgemerkte Aktionen übertragen und die UI aktualisieren.
    fn push(&self, account_id: i64) {
        if let Some(worker) = self.workers().get(&account_id) {
            let _ = worker.commands.send(Scope::Push);
        }
        let _ = self.0.events.try_send(Event::Changed);
    }

    // --- Konten ---

    pub async fn accounts(&self) -> Result<Vec<Account>> {
        self.0.storage.read(accounts::list).await
    }

    /// Prüft die Zugangsdaten und speichert das Konto. Leere Passwörter lassen
    /// bei bestehenden Konten die hinterlegten unverändert.
    pub async fn save_account(
        self,
        mut account: Account,
        imap_password: String,
        smtp_password: String,
    ) -> Result<()> {
        let (email, id) = (account.email.clone(), account.id);
        let exists = self
            .0
            .storage
            .read(move |conn| accounts::email_exists(conn, &email, id))
            .await?;
        if exists {
            return Err(Error::Invalid(
                "Für diese Adresse ist bereits ein Konto eingerichtet".into(),
            ));
        }
        if account.secret_key.is_empty() {
            account.secret_key = uuid::Uuid::new_v4().to_string();
        }
        let secrets = &self.0.secrets;
        if account.goa_id.is_some() {
            let (imap, outgoing) = tokio::join!(
                secrets.credential(&account, Service::Imap),
                secrets.credential(&account, Service::Smtp)
            );
            verify(&account, &imap?, &outgoing?).await?;
            return self.update_account(account).await;
        }

        let key = account.secret_key.clone();
        let imap_effective = if imap_password.is_empty() {
            secrets.load(&key, Service::Imap).await?
        } else {
            imap_password.clone()
        };
        let smtp_effective = if !smtp_password.is_empty() {
            smtp_password.clone()
        } else if account.id == 0 {
            imap_effective.clone()
        } else {
            // Ein eigenes SMTP-Passwort gilt weiter, sonst das (neue) IMAP-Passwort.
            secrets
                .find(&key, Service::Smtp)
                .await?
                .unwrap_or_else(|| imap_effective.clone())
        };
        verify(
            &account,
            &Credential::Password(imap_effective),
            &Credential::Password(smtp_effective),
        )
        .await?;

        if !imap_password.is_empty() {
            secrets
                .store(&key, Service::Imap, &account.email, &imap_password)
                .await?;
        }
        if !smtp_password.is_empty() {
            secrets
                .store(&key, Service::Smtp, &account.email, &smtp_password)
                .await?;
        }
        self.update_account(account).await
    }

    /// Speichert Kontoeinstellungen und startet den Abgleich damit neu.
    pub async fn update_account(self, account: Account) -> Result<()> {
        let id = self
            .0
            .storage
            .write(move |tx| accounts::save(tx, &account))
            .await?;
        self.spawn_worker(id);
        Ok(())
    }

    pub async fn remove_account(self, account: Account) -> Result<()> {
        if let Some(worker) = self.workers().remove(&account.id) {
            worker.task.abort();
        }
        let id = account.id;
        self.0
            .storage
            .write(move |tx| accounts::delete(tx, id))
            .await?;
        self.0.cache.forget_account(id).await;
        if account.goa_id.is_some() {
            return Ok(());
        }
        for service in [Service::Imap, Service::Smtp] {
            self.0.secrets.delete(&account.secret_key, service).await?;
        }
        Ok(())
    }

    /// In GNOME eingerichtete Mailkonten, die hier noch fehlen.
    pub async fn goa_accounts(self) -> Result<Vec<Account>> {
        let known = self.accounts().await?;
        let mut found = goa::accounts().await?;
        found.retain(|a| !known.iter().any(|k| k.email.eq_ignore_ascii_case(&a.email)));
        Ok(found)
    }

    // --- Einstellungen ---

    pub async fn settings(self) -> Result<Settings> {
        self.0.storage.read(settings::load).await
    }

    pub async fn save_settings(self, value: Settings) -> Result<()> {
        self.0
            .storage
            .write(move |tx| settings::save(tx, value))
            .await
    }

    /// Lädt externe Bilder dieses Absenders künftig ohne Nachfrage.
    pub async fn trust_sender(self, email: String) -> Result<()> {
        self.0
            .storage
            .write(move |tx| settings::trust(tx, &email))
            .await
    }

    // --- Lesen ---

    pub async fn folders(self) -> Result<Vec<Folder>> {
        self.0.storage.read(folders::list).await
    }

    pub async fn threads(self, source: ListSource, limit: u32) -> Result<Vec<Thread>> {
        self.0
            .storage
            .read(move |conn| match source {
                ListSource::Folder(id) => messages::threads(conn, id, limit),
                ListSource::Search {
                    account_id,
                    folder_id,
                    query,
                } => messages::search(conn, account_id, folder_id, &query, limit),
            })
            .await
    }

    /// Lädt eine Konversation und bereitet reine Textmails für die Anzeige auf.
    pub async fn thread_details(self, thread_id: i64, folder_id: i64) -> Result<Vec<EmailDetail>> {
        let mut details = self
            .0
            .storage
            .read(move |conn| messages::details(conn, thread_id, folder_id))
            .await?;
        let details = tokio::task::spawn_blocking(move || {
            for detail in &mut details {
                if detail.html.is_none() {
                    detail.markup = render::text_to_markup(&detail.text);
                }
            }
            details
        })
        .await?;
        Ok(details)
    }

    /// Vollständiger Quelltext einer Nachricht, aus dem Cache oder vom Server.
    async fn raw(&self, message_id: i64, limit: usize) -> Result<Vec<u8>> {
        let (location, account) = self.located(message_id).await?;
        self.0
            .cache
            .get(&location, limit, async {
                let credential = self.0.secrets.credential(&account, Service::Imap).await?;
                let mut client = ImapClient::connect(&account.imap, &credential).await?;
                let selected = client.select(&location.path).await?;
                if selected.uid_validity != location.uid_validity {
                    return Err(Error::Invalid(
                        "Der Ordner wurde auf dem Server neu aufgebaut, bitte aktualisieren".into(),
                    ));
                }
                let uid = location.uid.ok_or(Error::ConnectionLost)?;
                let raw = client.fetch_raw(uid, limit).await?;
                client.logout().await;
                Ok(raw)
            })
            .await
    }

    /// Eine eben verschobene Nachricht hat kurz keine UID; darauf wird gewartet.
    async fn located(&self, message_id: i64) -> Result<(messages::Location, Account)> {
        for _ in 0..20 {
            let (location, account) = self
                .0
                .storage
                .read(move |conn| {
                    let location = messages::location(conn, message_id)?;
                    let account = accounts::get(conn, location.account_id)?;
                    Ok((location, account))
                })
                .await?;
            if location.uid.is_some() {
                return Ok((location, account));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(Error::Invalid(
            "Die Nachricht wird noch verschoben, bitte gleich noch einmal versuchen".into(),
        ))
    }

    /// Ergänzt eine nur teilweise geladene Nachricht.
    pub async fn load_full(self, message_id: i64, automatic: bool) -> Result<()> {
        let limit = if automatic { AUTOMATIC_LIMIT } else { MAX_MAIL };
        let raw = self.raw(message_id, limit).await?;
        let parsed = tokio::task::spawn_blocking(move || {
            parse::parse(&parse::RawMessage {
                uid: 0,
                flags: Flags::default(),
                internal_date: None,
                truncated: false,
                body: raw,
            })
        })
        .await?;
        self.0
            .storage
            .write(move |tx| messages::complete(tx, message_id, &parsed))
            .await?;
        let _ = self.0.events.try_send(Event::Changed);
        Ok(())
    }

    /// Alle Anhänge einer Nachricht samt Inhalt.
    pub async fn attachments(self, message_id: i64) -> Result<Vec<OutgoingAttachment>> {
        let raw = self.raw(message_id, MAX_MAIL).await?;
        Ok(tokio::task::spawn_blocking(move || parse::attachments(&raw)).await?)
    }

    /// Ein einzelner Anhang, benannt durch Position und Dateinamen.
    pub async fn attachment(
        self,
        message_id: i64,
        index: usize,
        name: String,
    ) -> Result<OutgoingAttachment> {
        let mut all = self.attachments(message_id).await?;
        // Bei teilweise geladenen Nachrichten können Positionen abweichen.
        let position = Some(index)
            .filter(|index| all.get(*index).is_some_and(|a| a.name == name))
            .or_else(|| all.iter().position(|a| a.name == name))
            .ok_or_else(|| Error::Invalid(format!("„{name}“ fehlt in der Nachricht")))?;
        Ok(all.swap_remove(position))
    }

    /// Ein im HTML über seine Content-ID eingebettetes Bild.
    pub async fn embedded(self, message_id: i64, content_id: String) -> Result<(String, Vec<u8>)> {
        let raw = self.raw(message_id, MAX_MAIL).await?;
        tokio::task::spawn_blocking(move || parse::embedded(&raw, &content_id))
            .await?
            .ok_or_else(|| Error::Invalid("Bild fehlt in der Nachricht".into()))
    }

    // --- Aktionen ---

    pub async fn set_flag(self, threads: Vec<ThreadRef>, flag: Flag, value: bool) -> Result<()> {
        let touched = self
            .0
            .storage
            .write(move |tx| {
                let mut touched = HashSet::new();
                for thread in threads {
                    let mut ids = message_ids(tx, thread, false)?;
                    // „Ungelesen“ und „Markiert“ meinen die neueste Nachricht,
                    // „Gelesen“ und „Nicht markiert“ die ganze Konversation.
                    if value == (flag == Flag::Flagged) {
                        ids.drain(..ids.len().saturating_sub(1));
                    }
                    ops::set_flag(tx, &ids, flag, value)?;
                    touched.insert(account_of(tx, thread.folder_id)?);
                }
                Ok(touched)
            })
            .await?;
        self.push_all(touched);
        Ok(())
    }

    pub async fn move_threads(self, threads: Vec<ThreadRef>, target: MoveTarget) -> Result<()> {
        let (touched, skipped) = self
            .0
            .storage
            .write(move |tx| {
                let (mut touched, mut skipped) = (HashSet::new(), 0);
                for thread in threads {
                    let account_id = account_of(tx, thread.folder_id)?;
                    let target_id = match target {
                        MoveTarget::Folder(id) => id,
                        MoveTarget::Archive => {
                            ops::ensure_folder(tx, account_id, FolderRole::Archive)?
                        }
                        MoveTarget::Trash => ops::ensure_folder(tx, account_id, FolderRole::Trash)?,
                    };
                    let ids = message_ids(tx, thread, target != MoveTarget::Trash)?;
                    skipped += ops::move_messages(tx, &ids, target_id)?;
                    touched.insert(account_id);
                }
                Ok((touched, skipped))
            })
            .await?;
        self.report_skipped(skipped);
        self.push_all(touched);
        Ok(())
    }

    /// Löscht unwiderruflich; die UI fragt vorher nach.
    pub async fn delete_permanently(self, threads: Vec<ThreadRef>) -> Result<()> {
        let (touched, skipped) = self
            .0
            .storage
            .write(move |tx| {
                let (mut touched, mut skipped) = (HashSet::new(), 0);
                for thread in threads {
                    let account_id = account_of(tx, thread.folder_id)?;
                    let ids = message_ids(tx, thread, false)?;
                    skipped += ops::expunge(tx, account_id, &ids)?;
                    touched.insert(account_id);
                }
                Ok((touched, skipped))
            })
            .await?;
        self.report_skipped(skipped);
        self.push_all(touched);
        Ok(())
    }

    fn push_all(&self, account_ids: HashSet<i64>) {
        for id in account_ids {
            self.push(id);
        }
    }

    fn report_skipped(&self, count: usize) {
        if count > 0 {
            let _ = self.0.events.try_send(Event::Notice(
                "Einige Nachrichten werden gerade übertragen, bitte gleich noch einmal versuchen"
                    .into(),
            ));
        }
    }

    /// Lädt einen gespeicherten Entwurf zum Weiterschreiben.
    pub async fn draft(self, message_id: i64) -> Result<OutgoingMessage> {
        let raw = self.raw(message_id, MAX_MAIL).await?;
        let mut mail = tokio::task::spawn_blocking(move || parse::draft(&raw)).await?;
        mail.draft = Some(message_id);
        Ok(mail)
    }

    /// Legt einen Entwurf ab und entfernt die Fassung, die er ersetzt.
    pub async fn save_draft(self, account_id: i64, mail: OutgoingMessage) -> Result<()> {
        let account = self
            .0
            .storage
            .read(move |conn| accounts::get(conn, account_id))
            .await?;
        self.0
            .storage
            .write(move |tx| {
                let data = smtp::build_draft(&account, &mail)?.formatted();
                let folder = ops::ensure_folder(tx, account_id, FolderRole::Drafts)?;
                ops::append(tx, account_id, folder, &data, true)?;
                discard_draft(tx, account_id, mail.draft)
            })
            .await?;
        self.push(account_id);
        Ok(())
    }

    /// Versendet eine Nachricht und legt eine Kopie unter „Gesendet“ ab.
    pub async fn send(self, account_id: i64, mail: OutgoingMessage) -> Result<()> {
        let account = self
            .0
            .storage
            .read(move |conn| accounts::get(conn, account_id))
            .await?;
        let message = smtp::build(&account, &mail)?;
        let copy = message.formatted();
        let credential = self.0.secrets.credential(&account, Service::Smtp).await?;
        smtp::send(&account.smtp, &credential, message).await?;

        // Gmail legt gesendete Mails selbst ab.
        let host = account.smtp.host.to_lowercase();
        let saved_by_server = host.ends_with("gmail.com") || host.ends_with("googlemail.com");
        let result = self
            .0
            .storage
            .write(move |tx| {
                if let Some(id) = mail.answers {
                    ops::set_flag(tx, &[id], Flag::Answered, true)?;
                }
                if !saved_by_server
                    && let Some(sent) = folders::by_role(tx, account_id, FolderRole::Sent)?
                {
                    ops::append(tx, account_id, sent.id, &copy, false)?;
                }
                discard_draft(tx, account_id, mail.draft)
            })
            .await;
        // Die Mail ist unterwegs; ein Fehler hier darf nicht zum erneuten Senden verleiten.
        if let Err(error) = result {
            let _ = self.0.events.try_send(Event::Notice(format!(
                "Gesendet, aber nicht unter „Gesendet“ abgelegt: {error}"
            )));
        }
        self.push(account_id);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveTarget {
    Folder(i64),
    Archive,
    Trash,
}

async fn verify(account: &Account, imap: &Credential, outgoing: &Credential) -> Result<()> {
    let (imap, outgoing) = tokio::join!(
        ImapClient::connect(&account.imap, imap),
        smtp::verify(&account.smtp, outgoing)
    );
    imap?.logout().await;
    outgoing
}

/// `received`: ohne eigene Nachrichten, siehe [`messages::in_thread`].
fn message_ids(conn: &rusqlite::Connection, thread: ThreadRef, received: bool) -> Result<Vec<i64>> {
    let mut found = messages::in_thread(conn, thread, received)?;
    if found.is_empty() && received {
        // Der Treffer besteht nur aus eigenen Nachrichten: dann sind sie gemeint.
        found = messages::in_thread(conn, thread, false)?;
    }
    Ok(found.iter().map(|m| m.id).collect())
}

fn discard_draft(conn: &rusqlite::Connection, account_id: i64, draft: Option<i64>) -> Result<()> {
    if let Some(id) = draft
        && messages::location(conn, id).is_ok()
    {
        ops::expunge(conn, account_id, &[id])?;
    }
    Ok(())
}

fn account_of(conn: &rusqlite::Connection, folder_id: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT account_id FROM folders WHERE id = ?1",
        [folder_id],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests;
