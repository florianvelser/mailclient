use serde::{Deserialize, Serialize};

use super::FolderRole;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: String,
    pub email: String,
}

impl Address {
    /// Name, falls vorhanden, sonst die Adresse.
    pub fn display(&self) -> &str {
        if self.name.is_empty() {
            &self.email
        } else {
            &self.name
        }
    }

    /// Schreibweise für Kopfzeilen und Eingabefelder, z. B. `"Meier, Eva" <eva@example.org>`.
    pub fn to_header(&self) -> String {
        if self.name.is_empty() {
            return self.email.clone();
        }
        let plain = self
            .name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
        if plain {
            format!("{} <{}>", self.name, self.email)
        } else {
            let escaped = self.name.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\" <{}>", self.email)
        }
    }
}

pub fn format_addresses(addresses: &[Address]) -> String {
    let parts: Vec<_> = addresses.iter().map(Address::to_header).collect();
    parts.join(", ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    Seen,
    Flagged,
    Answered,
}

impl Flag {
    pub fn imap(self) -> &'static str {
        match self {
            Self::Seen => "\\Seen",
            Self::Flagged => "\\Flagged",
            Self::Answered => "\\Answered",
        }
    }

    /// Spaltenname in `messages` und Kennung in `pending_ops`.
    pub fn column(self) -> &'static str {
        match self {
            Self::Seen => "seen",
            Self::Flagged => "flagged",
            Self::Answered => "answered",
        }
    }

    pub fn from_column(name: &str) -> Option<Self> {
        [Self::Seen, Self::Flagged, Self::Answered]
            .into_iter()
            .find(|f| f.column() == name)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
}

/// Ein Anhang, wie er in der Nachricht steht. Der Inhalt bleibt auf dem Server,
/// bis er gebraucht wird.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredAttachment")]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub size: u64,
}

/// Ältere Datenbanken enthalten nur Dateinamen.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredAttachment {
    Name(String),
    Full {
        name: String,
        mime: String,
        size: u64,
    },
}

impl From<StoredAttachment> for Attachment {
    fn from(stored: StoredAttachment) -> Self {
        match stored {
            StoredAttachment::Name(name) => Self {
                name,
                mime: "application/octet-stream".into(),
                size: 0,
            },
            StoredAttachment::Full { name, mime, size } => Self { name, mime, size },
        }
    }
}

/// Ein Anhang samt Inhalt, bereit zum Senden oder Speichern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingAttachment {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// Eine vom Server geladene und geparste Nachricht vor dem Speichern.
#[derive(Debug, Clone, Default)]
pub struct ParsedMessage {
    pub uid: u32,
    pub flags: Flags,
    pub message_id: Option<String>,
    /// `References` und `In-Reply-To`, älteste zuerst.
    pub references: Vec<String>,
    pub subject: String,
    pub from: Address,
    pub reply_to: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub date: i64,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    pub truncated: bool,
}

/// Kopfdaten einer Nachricht, wie sie Aktionen und Listen benötigen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailSummary {
    pub id: i64,
    pub folder_id: i64,
    pub folder_role: FolderRole,
    pub subject: String,
    pub from: Address,
    pub date: i64,
    pub flags: Flags,
    pub preview: String,
}

/// Vollständige Nachricht für die Leseansicht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailDetail {
    pub summary: EmailSummary,
    pub message_id: Option<String>,
    pub references: Vec<String>,
    pub reply_to: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub attachments: Vec<Attachment>,
    pub truncated: bool,
    /// Reiner Text, für Zitate.
    pub text: String,
    /// HTML-Fassung, falls vorhanden; nur in der isolierten Webansicht zeigen.
    pub html: Option<String>,
    /// Sicheres Pango-Markup für Nachrichten ohne HTML.
    pub markup: String,
    /// Externe Bilder dieses Absenders ohne Nachfrage laden.
    pub trusted: bool,
}

/// Eine Konversation, wie sie in der Nachrichtenliste erscheint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: i64,
    /// Ordner der neuesten Nachricht; Aktionen beziehen sich auf diesen Ordner.
    pub folder_id: i64,
    pub subject: String,
    pub participants: String,
    pub preview: String,
    pub date: i64,
    pub count: u32,
    pub unread: u32,
    pub flagged: bool,
    pub has_attachments: bool,
    /// Suchtreffer: Aktionen gelten für die Konversation in allen Ordnern.
    pub everywhere: bool,
}

impl Thread {
    pub fn reference(&self) -> ThreadRef {
        ThreadRef {
            id: self.id,
            folder_id: self.folder_id,
            everywhere: self.everywhere,
        }
    }
}

/// Ziel einer Aktion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadRef {
    pub id: i64,
    pub folder_id: i64,
    pub everywhere: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutgoingMessage {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    /// Lokale ID der beantworteten Nachricht, um sie als beantwortet zu markieren.
    pub answers: Option<i64>,
    /// Lokale ID des Entwurfs, den diese Nachricht ersetzt.
    pub draft: Option<i64>,
    pub attachments: Vec<OutgoingAttachment>,
}

/// Zerlegt eine Empfängereingabe wie `Eva <eva@example.org>, max@example.org`.
///
/// Bewusst streng: ein unverständlicher Teil ist ein Fehler, damit kein
/// Empfänger stillschweigend verloren geht.
pub fn parse_addresses(input: &str) -> Result<Vec<Address>, String> {
    let mut parts = vec![String::new()];
    let (mut quoted, mut escaped, mut angle) = (false, false, false);
    for c in input.chars() {
        let separator = matches!(c, ',' | ';' | '\n') && !quoted && !angle;
        if separator {
            parts.push(String::new());
            continue;
        }
        match c {
            '"' if !escaped => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            _ => {}
        }
        escaped = c == '\\' && !escaped;
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }

    let mut result = Vec::new();
    for part in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let invalid = || format!("Ungültige Adresse: {part}");
        let (name, email) = match part.rfind('<') {
            Some(start) => {
                let email = part[start + 1..].strip_suffix('>').ok_or_else(invalid)?;
                (part[..start].trim(), email.trim())
            }
            None => ("", part),
        };
        email.parse::<lettre::Address>().map_err(|_| invalid())?;
        let name = match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
            Some(inner) => inner.replace("\\\"", "\"").replace("\\\\", "\\"),
            None => name.to_owned(),
        };
        result.push(Address {
            name,
            email: email.to_owned(),
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_roundtrip() {
        let list = vec![
            Address {
                name: "Meier, \"Eva\"".into(),
                email: "eva@example.org".into(),
            },
            Address {
                name: "Jürgen Groß".into(),
                email: "j@example.org".into(),
            },
            Address {
                name: String::new(),
                email: "max@example.org".into(),
            },
        ];
        assert_eq!(parse_addresses(&format_addresses(&list)), Ok(list));
        assert_eq!(parse_addresses(" , "), Ok(vec![]));
    }

    #[test]
    fn no_recipient_is_dropped_silently() {
        assert!(parse_addresses("eva@example.org, kaputt").is_err());
        assert!(parse_addresses("eva@example.org max@example.org").is_err());
        assert!(parse_addresses("Eva <eva@example.org").is_err());
    }
}
