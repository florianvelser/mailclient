use chrono::{Days, NaiveDate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Tls,
    StartTls,
}

impl Security {
    pub const ALL: [Self; 2] = [Self::Tls, Self::StartTls];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tls => "TLS",
            Self::StartTls => "STARTTLS",
        }
    }

    pub fn as_db(self) -> i64 {
        match self {
            Self::Tls => 0,
            Self::StartTls => 1,
        }
    }

    pub fn from_db(value: i64) -> Self {
        if value == 1 {
            Self::StartTls
        } else {
            Self::Tls
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
}

/// Zeitraum, für den Nachrichten lokal vorgehalten werden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncPeriod {
    Week,
    #[default]
    Month,
    Quarter,
    Year,
    All,
}

impl SyncPeriod {
    pub const ALL: [Self; 5] = [
        Self::Week,
        Self::Month,
        Self::Quarter,
        Self::Year,
        Self::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Week => "Letzte 7 Tage",
            Self::Month => "Letzte 30 Tage",
            Self::Quarter => "Letzte 90 Tage",
            Self::Year => "Letztes Jahr",
            Self::All => "Alle Nachrichten",
        }
    }

    /// Anzahl der Tage, `None` für unbegrenzt.
    pub fn days(self) -> Option<u32> {
        match self {
            Self::Week => Some(7),
            Self::Month => Some(30),
            Self::Quarter => Some(90),
            Self::Year => Some(365),
            Self::All => None,
        }
    }

    pub fn from_days(days: Option<u32>) -> Self {
        Self::ALL
            .into_iter()
            .find(|p| p.days() == days)
            .unwrap_or_default()
    }

    /// Erster Tag des Zeitraums, bezogen auf `today`.
    pub fn since(self, today: NaiveDate) -> Option<NaiveDate> {
        self.days()
            .and_then(|days| today.checked_sub_days(Days::new(days.into())))
    }
}

/// Ein E-Mail-Konto. Passwörter liegen ausschließlich im Schlüsselbund und
/// werden dort über `secret_key` gefunden.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// 0, solange das Konto noch nicht gespeichert ist.
    pub id: i64,
    pub secret_key: String,
    /// Kennung in den GNOME-Online-Konten; diese verwalten dann die Anmeldung.
    pub goa_id: Option<String>,
    pub sender_name: String,
    pub email: String,
    pub imap: ServerConfig,
    pub smtp: ServerConfig,
    pub sync_period: SyncPeriod,
    /// Lokale Kopien außerhalb des Zeitraums entfernen.
    pub prune_old: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_roundtrip_and_cutoff() {
        for period in SyncPeriod::ALL {
            assert_eq!(SyncPeriod::from_days(period.days()), period);
        }
        let today = NaiveDate::from_ymd_opt(2026, 3, 5).unwrap();
        assert_eq!(
            SyncPeriod::Week.since(today),
            NaiveDate::from_ymd_opt(2026, 2, 26)
        );
        assert_eq!(SyncPeriod::All.since(today), None);
    }
}
