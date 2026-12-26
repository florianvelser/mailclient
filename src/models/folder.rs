#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    Custom,
}

impl FolderRole {
    /// Dient zugleich als Sortierreihenfolge der Ordnerliste.
    pub fn as_db(self) -> i64 {
        match self {
            Self::Inbox => 0,
            Self::Drafts => 1,
            Self::Sent => 2,
            Self::Archive => 3,
            Self::Junk => 4,
            Self::Trash => 5,
            Self::Custom => 6,
        }
    }

    pub fn from_db(value: i64) -> Self {
        match value {
            0 => Self::Inbox,
            1 => Self::Drafts,
            2 => Self::Sent,
            3 => Self::Archive,
            4 => Self::Junk,
            5 => Self::Trash,
            _ => Self::Custom,
        }
    }

    /// Rückfallebene für Server ohne SPECIAL-USE (RFC 6154).
    pub fn guess(path: &str, leaf: &str) -> Self {
        if path.eq_ignore_ascii_case("INBOX") {
            return Self::Inbox;
        }
        match leaf.to_lowercase().as_str() {
            "drafts" | "draft" | "entwürfe" | "entwurf" => Self::Drafts,
            "sent" | "sent items" | "sent messages" | "sent mail" | "gesendet"
            | "gesendete objekte" | "gesendete elemente" => Self::Sent,
            "archive" | "archives" | "archiv" => Self::Archive,
            "junk" | "spam" | "junk e-mail" | "junk-e-mail" | "spamverdacht" => Self::Junk,
            "trash"
            | "papierkorb"
            | "deleted items"
            | "deleted messages"
            | "gelöscht"
            | "gelöschte objekte"
            | "gelöschte elemente" => Self::Trash,
            _ => Self::Custom,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    /// Name in der Kodierung des Servers (modifiziertes UTF-7).
    pub path: String,
    /// Dekodierter Name der letzten Hierarchieebene.
    pub name: String,
    pub delimiter: Option<String>,
    pub role: FolderRole,
    pub unread: u32,
}

impl Folder {
    pub fn display_name(&self) -> &str {
        match self.role {
            FolderRole::Inbox => "Posteingang",
            FolderRole::Drafts => "Entwürfe",
            FolderRole::Sent => "Gesendet",
            FolderRole::Archive => "Archiv",
            FolderRole::Junk => "Spam",
            FolderRole::Trash => "Papierkorb",
            FolderRole::Custom => &self.name,
        }
    }

    pub fn icon_name(&self) -> &'static str {
        match self.role {
            FolderRole::Inbox => "mail-unread-symbolic",
            FolderRole::Drafts => "document-edit-symbolic",
            FolderRole::Sent => "mail-send-symbolic",
            FolderRole::Archive => "folder-download-symbolic",
            FolderRole::Junk => "mail-mark-junk-symbolic",
            FolderRole::Trash => "user-trash-symbolic",
            FolderRole::Custom => "folder-symbolic",
        }
    }

    /// Hierarchietiefe für die Einrückung eigener Ordner.
    pub fn depth(&self) -> usize {
        match (&self.delimiter, self.role) {
            (Some(delimiter), FolderRole::Custom) if !delimiter.is_empty() => {
                self.path.matches(delimiter.as_str()).count()
            }
            _ => 0,
        }
    }
}
