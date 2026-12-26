//! Reine Datenstrukturen ohne Abhängigkeit zu GTK, Netzwerk oder Datenbank.

mod account;
mod folder;
mod message;
mod settings;

pub use account::{Account, Security, ServerConfig, SyncPeriod};
pub use folder::{Folder, FolderRole};
pub use message::{
    Address, Attachment, EmailDetail, EmailSummary, Flag, Flags, OutgoingAttachment,
    OutgoingMessage, ParsedMessage, Thread, ThreadRef, format_addresses, parse_addresses,
};
pub use settings::Settings;
