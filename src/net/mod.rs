//! Netzwerk- und Schlüsselbundzugriffe, unabhängig von UI und Datenbank.

pub mod goa;
pub mod imap;
pub mod parse;
pub mod secrets;
pub mod smtp;

use std::time::Duration;

/// Großzügige Frist für Übertragungen: auch 50 KB/s genügen.
fn transfer_timeout(bytes: usize) -> Duration {
    Duration::from_secs(90 + bytes as u64 / 50_000)
}
