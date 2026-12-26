//! Zwischenspeicher für vollständige Nachrichten, damit Anhänge und
//! eingebettete Bilder nicht mehrfach vom Server geladen werden.

use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tokio::sync::Mutex;

use crate::error::{Error, Result};
use crate::storage::messages::Location;

const MAX_BYTES: u64 = 200_000_000;

pub struct MailCache {
    directory: PathBuf,
    /// Lädt nacheinander: verhindert doppelte Abrufe derselben Nachricht und
    /// mehr Verbindungen, als Anbieter erlauben.
    loading: Mutex<()>,
}

impl Default for MailCache {
    fn default() -> Self {
        Self {
            directory: adw::glib::user_cache_dir().join("mailclient"),
            loading: Mutex::default(),
        }
    }
}

impl MailCache {
    fn path(&self, location: &Location) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        location.path.hash(&mut hasher);
        self.directory.join(format!(
            "{}-{:x}-{}-{}.eml",
            location.account_id,
            hasher.finish(),
            location.uid_validity.unwrap_or_default(),
            location.uid.unwrap_or_default(),
        ))
    }

    /// Liefert die Nachricht aus dem Cache oder lädt sie mit `fetch`.
    pub async fn get(
        &self,
        location: &Location,
        limit: usize,
        fetch: impl Future<Output = Result<Vec<u8>>>,
    ) -> Result<Vec<u8>> {
        let path = self.path(location);
        let _guard = self.loading.lock().await;
        if let Ok(raw) = tokio::fs::read(&path).await {
            if raw.len() > limit {
                return Err(Error::Invalid("Die Nachricht ist zu groß".into()));
            }
            // Zuletzt Benutztes bleibt beim Aufräumen am längsten erhalten.
            let touched =
                std::fs::File::open(&path).and_then(|file| file.set_modified(SystemTime::now()));
            if let Err(error) = touched {
                tracing::debug!(%error, "Cache-Zeitstempel nicht gesetzt");
            }
            return Ok(raw);
        }
        let raw = fetch.await?;
        let (directory, copy) = (self.directory.clone(), raw.clone());
        let stored = tokio::task::spawn_blocking(move || store(&directory, &path, &copy)).await?;
        if let Err(error) = stored {
            tracing::warn!(%error, "Nachricht nicht zwischengespeichert");
        }
        Ok(raw)
    }

    /// Kontonummern werden wiederverwendet; Reste dürfen nicht übrig bleiben.
    pub async fn forget_account(&self, account_id: i64) {
        let _guard = self.loading.lock().await;
        let prefix = format!("{account_id}-");
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn store(directory: &Path, path: &Path, raw: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    // Erst vollständig schreiben, dann sichtbar machen.
    let partial = path.with_extension("part");
    std::fs::write(&partial, raw)?;
    std::fs::rename(&partial, path)?;

    let mut files: Vec<_> = std::fs::read_dir(directory)?
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(|meta| meta.is_file())?;
            Some((meta.modified().ok()?, meta.len(), entry.path()))
        })
        .collect();
    files.sort_by_key(|(modified, ..)| std::cmp::Reverse(*modified));
    let mut total = 0;
    for (_, size, file) in files {
        total += size;
        if total > MAX_BYTES && file != path {
            std::fs::remove_file(file)?;
        }
    }
    Ok(())
}
