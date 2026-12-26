//! Lokaler SQLite-Speicher.
//!
//! Alle Zugriffe laufen über `spawn_blocking`. Lesen und Schreiben nutzen
//! getrennte Verbindungen (WAL), damit ein laufender Sync die UI nicht ausbremst.

pub mod accounts;
pub mod folders;
pub mod messages;
pub mod ops;
pub mod settings;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::error::{Error, Result};

/// Migration `n` hebt die Datenbank von Version `n` auf `n + 1`.
const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("002_push_and_attachments.sql"),
];

#[derive(Clone)]
pub struct Storage {
    reader: Arc<Mutex<Connection>>,
    writer: Arc<Mutex<Connection>>,
    directory: Arc<Path>,
}

impl Storage {
    /// Öffnet die Datenbank und führt ausstehende Migrationen aus (blockierend).
    pub fn open(path: &Path) -> Result<Self> {
        let mut writer = connect(path)?;
        migrate(&mut writer)?;
        let reader = connect(path)?;
        reader.pragma_update(None, "query_only", true)?;
        Ok(Self {
            reader: Arc::new(Mutex::new(reader)),
            writer: Arc::new(Mutex::new(writer)),
            directory: path.parent().unwrap_or(Path::new(".")).into(),
        })
    }

    /// Hebt eine Nachricht auf, die sich nicht auf dem Server ablegen ließ.
    pub async fn rescue(&self, data: Vec<u8>) -> Result<PathBuf> {
        let directory = self.directory.join("rescued");
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&directory)?;
            let path = directory.join(format!("{}.eml", uuid::Uuid::new_v4()));
            std::fs::write(&path, data)?;
            Ok(path)
        })
        .await?
    }

    pub async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        let reader = self.reader.clone();
        tokio::task::spawn_blocking(move || {
            f(&reader.lock().unwrap_or_else(PoisonError::into_inner))
        })
        .await?
    }

    /// Führt `f` in einer Transaktion aus; ein Fehler rollt alles zurück.
    pub async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    {
        let writer = self.writer.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = writer.lock().unwrap_or_else(PoisonError::into_inner);
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let result = f(&tx)?;
            tx.commit()?;
            Ok(result)
        })
        .await?
    }
}

fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.set_prepared_statement_cache_capacity(64);
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version: usize =
        conn.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))? as usize;
    if version > MIGRATIONS.len() {
        return Err(Error::Invalid(
            "Die Datenbank stammt von einer neueren Programmversion".into(),
        ));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (index + 1) as u32)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
