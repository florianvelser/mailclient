#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Bei neuen Nachrichten im Posteingang benachrichtigen.
    pub notifications: bool,
    /// Nach dem Schließen des Fensters weiter Mails empfangen.
    pub background: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            notifications: true,
            background: false,
        }
    }
}
