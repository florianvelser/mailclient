//! Zentraler Fehlertyp; die Texte werden dem Nutzer direkt angezeigt.

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Datenbankfehler: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("Netzwerkfehler: {0}")]
    Io(#[from] std::io::Error),
    #[error("Zeitüberschreitung bei der Kommunikation mit dem Server")]
    Timeout,
    #[error("Die Verbindung zum Server wurde getrennt")]
    ConnectionLost,
    #[error("Anmeldung fehlgeschlagen: {0}")]
    Auth(String),
    #[error("Der Server hat die Anfrage abgelehnt: {0}")]
    Rejected(String),
    #[error("IMAP-Fehler: {0}")]
    Imap(async_imap::error::Error),
    #[error("SMTP-Fehler: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    #[error("Die Nachricht konnte nicht erstellt werden: {0}")]
    Compose(#[from] lettre::error::Error),
    #[error("Schlüsselbund nicht verfügbar: {0}")]
    Keyring(#[from] oo7::Error),
    #[error("D-Bus-Fehler: {0}")]
    DBus(#[from] zbus::Error),
    #[error("Für dieses Konto ist kein Passwort im Schlüsselbund hinterlegt")]
    MissingPassword,
    #[error("Ungültige Daten: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
    #[error("Interner Fehler: {0}")]
    Internal(String),
}

impl From<async_imap::error::Error> for Error {
    fn from(error: async_imap::error::Error) -> Self {
        use async_imap::error::Error as Imap;
        match error {
            Imap::Io(e) => Self::Io(e),
            Imap::ConnectionLost => Self::ConnectionLost,
            Imap::No(text) | Imap::Bad(text) => Self::Rejected(text),
            other => Self::Imap(other),
        }
    }
}

impl From<tokio::task::JoinError> for Error {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Internal(error.to_string())
    }
}
