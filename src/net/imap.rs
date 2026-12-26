//! IMAP-Client auf Basis von `async-imap`.
//!
//! `async-imap` verwirft bei LIST, SEARCH und FETCH den abschließenden
//! Serverstatus und meldet einen Verbindungsabbruch nicht. Eine unvollständige
//! Antwort sähe dann aus wie „alles gelöscht“. Deshalb wertet [`ImapClient::exec`]
//! die Antworten selbst aus und liefert nur vollständige Ergebnisse.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, NameAttribute, Response, ResponseCode, Status,
};
use async_imap::{Authenticator, Client, Session};
use chrono::{DateTime, NaiveDate};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::{TlsConnector, rustls};

use super::parse::RawMessage;
use super::secrets::Credential;
use super::transfer_timeout;
use crate::error::{Error, Result};
use crate::models::{Flag, Flags, FolderRole, Security, ServerConfig};
use crate::storage::folders::RemoteFolder;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Für kurze Befehle auf einer Verbindung, die inzwischen tot sein könnte
const ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(90);

/// Pro Nachricht werden höchstens so viele Bytes geladen. Textteile stehen
/// praktisch immer vor den Anhängen, sodass große Anhänge weder Speicher noch
/// Datenvolumen kosten.
const MAX_MESSAGE_BYTES: u32 = 512 * 1024;

const RAW_CHUNK: usize = 1024 * 1024;

/// Obergrenze für UID-Bereiche pro Befehl; Server begrenzen die Zeilenlänge.
const MAX_RANGES: usize = 200;

async fn timed<T, E>(
    limit: Duration,
    future: impl Future<Output = std::result::Result<T, E>>,
) -> Result<T>
where
    Error: From<E>,
{
    Ok(tokio::time::timeout(limit, future)
        .await
        .map_err(|_| Error::Timeout)??)
}

fn tls_connector() -> Result<TlsConnector> {
    static CONNECTOR: OnceLock<TlsConnector> = OnceLock::new();
    if let Some(connector) = CONNECTOR.get() {
        return Ok(connector.clone());
    }
    let mut roots = rustls::RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    for error in &found.errors {
        tracing::warn!(%error, "Zertifikatsspeicher nur teilweise lesbar");
    }
    roots.add_parsable_certificates(found.certs);
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Internal(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(CONNECTOR
        .get_or_init(|| TlsConnector::from(Arc::new(config)))
        .clone())
}

/// Zustand eines Ordners beim Öffnen.
#[derive(Debug, Clone, Copy, Default)]
pub struct Selected {
    pub exists: u32,
    pub uid_validity: Option<u32>,
    pub highest_modseq: Option<i64>,
    /// UID, die der Server als nächste vergibt
    pub uid_next: Option<u32>,
}

pub struct ImapClient {
    session: Session<TlsStream<TcpStream>>,
    capabilities: HashSet<String>,
}

impl ImapClient {
    pub async fn connect(server: &ServerConfig, credential: &Credential) -> Result<Self> {
        let tcp = timed(
            CONNECT_TIMEOUT,
            TcpStream::connect((server.host.as_str(), server.port)),
        )
        .await?;
        tcp.set_nodelay(true)?;
        // Beim Warten auf neue Mails fiele eine tote Verbindung (Standby,
        // WLAN-Wechsel) sonst erst nach Stunden auf.
        socket2::SockRef::from(&tcp).set_tcp_keepalive(
            &socket2::TcpKeepalive::new()
                .with_time(Duration::from_secs(60))
                .with_interval(Duration::from_secs(15))
                .with_retries(4),
        )?;
        let name = ServerName::try_from(server.host.clone())
            .map_err(|_| Error::Invalid(format!("Ungültiger Servername: {}", server.host)))?;
        let connector = tls_connector()?;

        let client = match server.security {
            Security::Tls => {
                let tls = timed(CONNECT_TIMEOUT, connector.connect(name, tcp)).await?;
                let mut client = Client::new(tls);
                let hello = timed(CONNECT_TIMEOUT, client.read_response()).await?;
                greeting(hello.as_ref().map(|r| r.parsed()))?;
                client
            }
            Security::StartTls => {
                let mut plain = Client::new(tcp);
                let hello = timed(CONNECT_TIMEOUT, plain.read_response()).await?;
                greeting(hello.as_ref().map(|r| r.parsed()))?;
                timed(
                    CONNECT_TIMEOUT,
                    plain.run_command_and_check_ok("STARTTLS", None),
                )
                .await?;
                // Verwirft unverschlüsselt Gepuffertes und damit eingeschleuste Antworten.
                let tcp = plain.into_inner();
                Client::new(timed(CONNECT_TIMEOUT, connector.connect(name, tcp)).await?)
            }
        };

        let login = async {
            match credential {
                Credential::Password(password) => client.login(&server.username, password).await,
                Credential::OAuth2(token) => {
                    let first = format!("user={}\x01auth=Bearer {token}\x01\x01", server.username);
                    client.authenticate("XOAUTH2", OAuth2(Some(first))).await
                }
            }
        };
        let session = tokio::time::timeout(RESPONSE_TIMEOUT, login)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|(error, _)| match (Error::from(error), credential) {
                (Error::Rejected(_), Credential::Password(_)) => {
                    Error::Auth("Benutzername oder Passwort wurde abgelehnt".into())
                }
                (Error::Rejected(reason), Credential::OAuth2(_)) => Error::Auth(reason),
                (other, _) => other,
            })?;

        let mut client = Self {
            session,
            capabilities: HashSet::new(),
        };
        let mut capabilities = HashSet::new();
        client
            .exec("CAPABILITY", |response| {
                if let Response::Capabilities(list) = response {
                    use async_imap::imap_proto::Capability;
                    capabilities.extend(list.iter().filter_map(|c| match c {
                        Capability::Atom(name) => Some(name.to_ascii_uppercase()),
                        _ => None,
                    }));
                }
            })
            .await?;
        client.capabilities = capabilities;
        Ok(client)
    }

    fn supports(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }

    /// Führt einen Befehl aus und reicht alle Zwischenantworten an `on_response`.
    /// `Ok` gibt es nur nach einem abschließenden `OK` des Servers.
    async fn exec(
        &mut self,
        command: &str,
        mut on_response: impl FnMut(&Response<'_>) + Send,
    ) -> Result<()> {
        let tag = timed(RESPONSE_TIMEOUT, self.session.run_command(command)).await?;
        loop {
            let response = timed(RESPONSE_TIMEOUT, self.session.read_response())
                .await?
                .ok_or(Error::ConnectionLost)?;
            match response.parsed() {
                Response::Done {
                    tag: done,
                    status,
                    outcome,
                } if *done == tag => {
                    return match status {
                        Status::Ok => Ok(()),
                        _ => Err(Error::Rejected(
                            outcome.information.as_deref().unwrap_or("").to_owned(),
                        )),
                    };
                }
                Response::Data {
                    status: Status::Bye,
                    ..
                } => return Err(Error::ConnectionLost),
                other => on_response(other),
            }
        }
    }

    /// Prüft, ob die Verbindung noch steht.
    pub async fn is_alive(&mut self) -> bool {
        matches!(
            tokio::time::timeout(ALIVE_TIMEOUT, self.exec("NOOP", |_| {})).await,
            Ok(Ok(()))
        )
    }

    pub fn can_idle(&self) -> bool {
        self.supports("IDLE")
    }

    /// Wartet im geöffneten Ordner, bis der Server eine Änderung meldet (`true`)
    /// oder `interrupt` fertig ist (`false`). `exists` ist die bekannte Anzahl:
    /// manche Server melden sie zu Beginn unverändert noch einmal.
    pub async fn idle(&mut self, exists: u32, interrupt: impl Future<Output = ()>) -> Result<bool> {
        let tag = timed(RESPONSE_TIMEOUT, self.session.run_command("IDLE")).await?;
        let mut changed = false;
        loop {
            let response = timed(RESPONSE_TIMEOUT, self.session.read_response())
                .await?
                .ok_or(Error::ConnectionLost)?;
            match response.parsed() {
                Response::Continue { .. } => break,
                Response::Done { outcome, .. } => {
                    return Err(Error::Rejected(
                        outcome.information.as_deref().unwrap_or("").to_owned(),
                    ));
                }
                other => changed |= is_change(other, exists),
            }
        }

        tokio::pin!(interrupt);
        while !changed {
            tokio::select! {
                response = self.session.read_response() => {
                    let response = response?.ok_or(Error::ConnectionLost)?;
                    if let Response::Data { status: Status::Bye, .. } = response.parsed() {
                        return Err(Error::ConnectionLost);
                    }
                    changed = is_change(response.parsed(), exists);
                }
                () = &mut interrupt => break,
            }
        }

        timed(ALIVE_TIMEOUT, self.session.run_command_untagged("DONE")).await?;
        loop {
            let response = timed(ALIVE_TIMEOUT, self.session.read_response())
                .await?
                .ok_or(Error::ConnectionLost)?;
            match response.parsed() {
                Response::Done { tag: done, .. } if *done == tag => return Ok(changed),
                other => changed |= is_change(other, exists),
            }
        }
    }

    pub async fn logout(mut self) {
        // Beim Abmelden antwortet der Server mit BYE; das Ergebnis ist unerheblich.
        let _ = tokio::time::timeout(Duration::from_secs(5), self.exec("LOGOUT", |_| {})).await;
    }

    pub async fn folders(&mut self) -> Result<Vec<RemoteFolder>> {
        let mut found: Vec<(RemoteFolder, bool)> = Vec::new();
        self.exec("LIST \"\" \"*\"", |response| {
            let Response::MailboxData(MailboxDatum::List(entry)) = response else {
                return;
            };
            let mut role = None;
            for attribute in &entry.name_attributes {
                role = match attribute {
                    NameAttribute::NoSelect => return,
                    NameAttribute::Extension(name)
                        if name.eq_ignore_ascii_case("\\NonExistent") =>
                    {
                        return;
                    }
                    NameAttribute::Drafts => Some(FolderRole::Drafts),
                    NameAttribute::Sent => Some(FolderRole::Sent),
                    NameAttribute::Archive | NameAttribute::All => Some(FolderRole::Archive),
                    NameAttribute::Junk => Some(FolderRole::Junk),
                    NameAttribute::Trash => Some(FolderRole::Trash),
                    _ => role,
                };
            }
            let decoded = decode_utf7(&entry.name);
            let leaf = entry
                .delimiter
                .as_deref()
                .filter(|d| !d.is_empty())
                .and_then(|d| decoded.rsplit(d).next())
                .unwrap_or(&decoded)
                .to_owned();
            found.push((
                RemoteFolder {
                    role: role.unwrap_or_else(|| FolderRole::guess(&entry.name, &leaf)),
                    path: entry.name.to_string(),
                    name: leaf,
                    delimiter: entry.delimiter.as_deref().map(str::to_owned),
                },
                role.is_some(),
            ));
        })
        .await?;

        // Jede Funktion nur einmal vergeben; Angaben des Servers haben Vorrang.
        found.sort_by_key(|(_, special_use)| !special_use);
        let mut taken = HashSet::new();
        let mut folders: Vec<_> = found
            .into_iter()
            .map(|(mut folder, _)| {
                if folder.role != FolderRole::Custom && !taken.insert(folder.role) {
                    folder.role = FolderRole::Custom;
                }
                folder
            })
            .collect();
        if !taken.contains(&FolderRole::Inbox) {
            return Err(Error::Rejected(
                "Der Server meldet keinen Posteingang".into(),
            ));
        }
        folders.sort_by_key(|f| f.role.as_db());
        Ok(folders)
    }

    pub async fn select(&mut self, path: &str) -> Result<Selected> {
        let condstore = if self.supports("CONDSTORE") {
            " (CONDSTORE)"
        } else {
            ""
        };
        let command = format!("SELECT {}{condstore}", quote(path)?);
        let mut state = Selected::default();
        self.exec(&command, |response| match response {
            Response::MailboxData(MailboxDatum::Exists(count)) => state.exists = *count,
            Response::Data { outcome, .. } => match outcome.code {
                Some(ResponseCode::UidValidity(value)) => state.uid_validity = Some(value),
                Some(ResponseCode::HighestModSeq(value)) => {
                    state.highest_modseq = i64::try_from(value).ok();
                }
                Some(ResponseCode::UidNext(value)) => state.uid_next = Some(value),
                _ => {}
            },
            _ => {}
        })
        .await?;
        Ok(state)
    }

    /// UIDs aller nicht gelöschten Nachrichten, optional ab einem Datum.
    pub async fn search(&mut self, since: Option<NaiveDate>) -> Result<HashSet<u32>> {
        let mut command = String::from("UID SEARCH NOT DELETED");
        if let Some(date) = since {
            command.push_str(&format!(" SINCE {}", date.format("%-d-%b-%Y")));
        }
        let mut uids = HashSet::new();
        self.exec(&command, |response| {
            if let Response::MailboxData(MailboxDatum::Search(ids)) = response {
                uids.extend(ids);
            }
        })
        .await?;
        Ok(uids)
    }

    /// Flags der angegebenen Nachrichten; mit `since_modseq` nur geänderte.
    pub async fn fetch_flags(
        &mut self,
        uids: &[u32],
        since_modseq: Option<i64>,
    ) -> Result<Vec<(u32, Flags)>> {
        let changed = since_modseq
            .map(|modseq| format!(" (CHANGEDSINCE {modseq})"))
            .unwrap_or_default();
        let mut result = Vec::new();
        for set in uid_sets(uids) {
            self.exec(
                &format!("UID FETCH {set} (UID FLAGS){changed}"),
                |response| {
                    if let Some(FetchData {
                        uid: Some(uid),
                        flags: Some(flags),
                        ..
                    }) = FetchData::from(response)
                    {
                        result.push((uid, flags));
                    }
                },
            )
            .await?;
        }
        Ok(result)
    }

    pub async fn fetch_messages(&mut self, uids: &[u32]) -> Result<Vec<RawMessage>> {
        let mut result = Vec::with_capacity(uids.len());
        for set in uid_sets(uids) {
            let command = format!(
                "UID FETCH {set} (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[]<0.{MAX_MESSAGE_BYTES}>)"
            );
            self.exec(&command, |response| {
                if let Some(FetchData {
                    uid: Some(uid),
                    flags,
                    internal_date,
                    size,
                    body: Some(body),
                }) = FetchData::from(response)
                {
                    result.push(RawMessage {
                        uid,
                        flags: flags.unwrap_or_default(),
                        internal_date,
                        truncated: size > MAX_MESSAGE_BYTES,
                        body: body.to_vec(),
                    });
                }
            })
            .await?;
        }
        Ok(result)
    }

    /// Lädt eine Nachricht vollständig, aber höchstens `limit` Bytes.
    ///
    /// Stückweise, damit auch über langsame Leitungen kein Abschnitt in eine
    /// Zeitüberschreitung läuft.
    pub async fn fetch_raw(&mut self, uid: u32, limit: usize) -> Result<Vec<u8>> {
        let mut raw = Vec::new();
        loop {
            let (mut total, mut chunk) = (None, Vec::new());
            let command = format!(
                "UID FETCH {uid} (UID RFC822.SIZE BODY.PEEK[]<{}.{RAW_CHUNK}>)",
                raw.len()
            );
            self.exec(&command, |response| {
                if let Some(FetchData {
                    uid: Some(found),
                    size,
                    body: Some(body),
                    ..
                }) = FetchData::from(response)
                    && found == uid
                {
                    total = Some(size as usize);
                    chunk = body.to_vec();
                }
            })
            .await?;
            let total = total.ok_or_else(|| {
                Error::Invalid("Die Nachricht liegt nicht mehr auf dem Server".into())
            })?;
            if total > limit {
                return Err(Error::Invalid(format!(
                    "Die Nachricht ist mit {} MB zu groß",
                    total / 1_000_000
                )));
            }
            let done = chunk.len() < RAW_CHUNK;
            raw.extend(chunk);
            // Manche Server runden RFC822.SIZE; maßgeblich ist das letzte Stück.
            if done {
                return Ok(raw);
            }
            if raw.len() > limit + RAW_CHUNK {
                return Err(Error::Invalid("Die Nachricht ist zu groß".into()));
            }
        }
    }

    pub async fn store_flag(&mut self, uids: &[u32], flag: Flag, value: bool) -> Result<()> {
        let sign = if value { '+' } else { '-' };
        for set in uid_sets(uids) {
            let command = format!("UID STORE {set} {sign}FLAGS.SILENT ({})", flag.imap());
            self.exec(&command, |_| {}).await?;
        }
        Ok(())
    }

    pub async fn move_to(&mut self, uids: &[u32], target: &str) -> Result<()> {
        let target = quote(target)?;
        for set in uid_sets(uids) {
            if self.supports("MOVE") {
                self.exec(&format!("UID MOVE {set} {target}"), |_| {})
                    .await?;
            } else {
                self.exec(&format!("UID COPY {set} {target}"), |_| {})
                    .await?;
                self.expunge_set(&set).await?;
            }
        }
        Ok(())
    }

    pub async fn expunge(&mut self, uids: &[u32]) -> Result<()> {
        for set in uid_sets(uids) {
            self.expunge_set(&set).await?;
        }
        Ok(())
    }

    async fn expunge_set(&mut self, set: &str) -> Result<()> {
        self.exec(
            &format!("UID STORE {set} +FLAGS.SILENT (\\Deleted)"),
            |_| {},
        )
        .await?;
        // Ohne UIDPLUS würde EXPUNGE auch fremde, nur markierte Mails löschen.
        // Dann bleibt es bei der Markierung, die unsere Suche ausblendet.
        if self.supports("UIDPLUS") {
            self.exec(&format!("UID EXPUNGE {set}"), |_| {}).await?;
        }
        Ok(())
    }

    pub async fn create(&mut self, path: &str) -> Result<()> {
        self.exec(&format!("CREATE {}", quote(path)?), |_| {}).await
    }

    /// Legt eine gelesene Nachricht oder einen Entwurf ab.
    pub async fn append(&mut self, path: &str, data: &[u8], draft: bool) -> Result<()> {
        let flags = if draft {
            "(\\Seen \\Draft)"
        } else {
            "(\\Seen)"
        };
        timed(
            transfer_timeout(data.len()),
            self.session.append(path, Some(flags), None, data),
        )
        .await
    }
}

/// SASL XOAUTH2: Auf eine zweite Aufforderung (Fehlerdetails) folgt eine leere
/// Antwort, erst danach meldet der Server die Ablehnung.
struct OAuth2(Option<String>);

impl Authenticator for OAuth2 {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> String {
        self.0.take().unwrap_or_default()
    }
}

fn is_change(response: &Response<'_>, exists: u32) -> bool {
    match response {
        Response::MailboxData(MailboxDatum::Exists(count)) => *count != exists,
        Response::Expunge(_) | Response::Vanished { .. } | Response::Fetch(..) => true,
        _ => false,
    }
}

fn greeting(response: Option<&Response<'_>>) -> Result<()> {
    match response.ok_or(Error::ConnectionLost)? {
        Response::Data {
            status: Status::Ok, ..
        } => Ok(()),
        Response::Data { outcome, .. } => Err(Error::Rejected(
            outcome.information.as_deref().unwrap_or("").to_owned(),
        )),
        _ => Err(Error::Rejected("Unerwartete Begrüßung".into())),
    }
}

#[derive(Default)]
struct FetchData<'a> {
    uid: Option<u32>,
    flags: Option<Flags>,
    internal_date: Option<i64>,
    size: u32,
    body: Option<&'a [u8]>,
}

impl<'a> FetchData<'a> {
    fn from(response: &'a Response<'_>) -> Option<Self> {
        let Response::Fetch(_, attributes) = response else {
            return None;
        };
        let mut data = Self::default();
        for attribute in attributes {
            match attribute {
                AttributeValue::Uid(uid) => data.uid = Some(*uid),
                AttributeValue::Rfc822Size(size) => data.size = *size,
                AttributeValue::InternalDate(date) => {
                    data.internal_date =
                        DateTime::parse_from_str(date.trim(), "%d-%b-%Y %H:%M:%S %z")
                            .ok()
                            .map(|d| d.timestamp());
                }
                AttributeValue::Flags(flags) => {
                    let has = |flag: Flag| {
                        flags
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(flag.imap()))
                    };
                    data.flags = Some(Flags {
                        seen: has(Flag::Seen),
                        flagged: has(Flag::Flagged),
                        answered: has(Flag::Answered),
                    });
                }
                AttributeValue::BodySection {
                    section: None,
                    data: body,
                    ..
                } => data.body = Some(body.as_deref().unwrap_or_default()),
                _ => {}
            }
        }
        Some(data)
    }
}

fn quote(value: &str) -> Result<String> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(Error::Invalid("Ungültiger Ordnername".into()));
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Fasst UIDs zu kompakten Mengen wie `1:5,9` zusammen.
fn uid_sets(uids: &[u32]) -> Vec<String> {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for uid in sorted {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == uid => *end = uid,
            _ => ranges.push((uid, uid)),
        }
    }
    ranges
        .chunks(MAX_RANGES)
        .map(|chunk| {
            let parts: Vec<_> = chunk
                .iter()
                .map(|(start, end)| {
                    if start == end {
                        start.to_string()
                    } else {
                        format!("{start}:{end}")
                    }
                })
                .collect();
            parts.join(",")
        })
        .collect()
}

/// Dekodiert modifiziertes UTF-7 (RFC 3501, 5.1.3) für die Anzeige.
/// Fehlerhafte Eingaben bleiben unverändert.
fn decode_utf7(input: &str) -> String {
    fn decode_block(block: &str) -> Option<String> {
        let (mut bits, mut count) = (0u32, 0);
        let mut units = Vec::new();
        for c in block.bytes() {
            let value = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b',' => 63,
                _ => return None,
            };
            bits = (bits << 6) | u32::from(value);
            count += 6;
            if count >= 16 {
                count -= 16;
                units.push((bits >> count) as u16);
                bits &= (1 << count) - 1;
            }
        }
        String::from_utf16(&units).ok()
    }

    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find('&') {
        let Some(length) = rest[start..].find('-') else {
            return input.to_owned();
        };
        out.push_str(&rest[..start]);
        match &rest[start + 1..start + length] {
            "" => out.push('&'),
            block => match decode_block(block) {
                Some(text) => out.push_str(&text),
                None => return input.to_owned(),
            },
        }
        rest = &rest[start + length + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names() {
        assert_eq!(decode_utf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_utf7("A &- B"), "A & B");
        assert_eq!(decode_utf7("&ZeVnLIqe-"), "日本語");
        assert_eq!(decode_utf7("kaputt &x"), "kaputt &x");
        assert_eq!(quote("a\"b\\c").unwrap(), r#""a\"b\\c""#);
        assert!(quote("a\r\nb").is_err());
    }

    #[test]
    fn compact_uid_sets() {
        assert_eq!(uid_sets(&[9, 1, 2, 3, 5, 2]), ["1:3,5,9"]);
        assert!(uid_sets(&[]).is_empty());
        let sparse: Vec<u32> = (0..500).map(|n| n * 2 + 1).collect();
        assert_eq!(uid_sets(&sparse).len(), 3);
    }
}
