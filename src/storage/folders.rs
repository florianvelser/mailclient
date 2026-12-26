use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::Result;
use crate::models::{Folder, FolderRole};

/// Vom Server gemeldeter Ordner.
#[derive(Debug, Clone)]
pub struct RemoteFolder {
    pub path: String,
    pub name: String,
    pub delimiter: Option<String>,
    pub role: FolderRole,
}

/// Stand des letzten vollständigen Abgleichs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncState {
    pub uid_validity: Option<u32>,
    pub highest_modseq: Option<i64>,
    /// `None` vor dem ersten vollständigen Abgleich.
    pub uid_next: Option<u32>,
}

const SELECT: &str = "SELECT f.id, f.account_id, f.path, f.name, f.delimiter, f.role,
    (SELECT count(*) FROM messages m WHERE m.folder_id = f.id AND m.seen = 0) AS unread
    FROM folders f";

fn from_row(row: &Row<'_>) -> rusqlite::Result<Folder> {
    Ok(Folder {
        id: row.get(0)?,
        account_id: row.get(1)?,
        path: row.get(2)?,
        name: row.get(3)?,
        delimiter: row.get(4)?,
        role: FolderRole::from_db(row.get(5)?),
        unread: row.get(6)?,
    })
}

/// Alle Ordner, sortiert nach Konto, Funktion und Name.
pub fn list(conn: &Connection) -> Result<Vec<Folder>> {
    let mut stmt = conn.prepare_cached(&format!(
        "{SELECT} ORDER BY f.account_id, f.role, f.path COLLATE NOCASE"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn by_role(conn: &Connection, account_id: i64, role: FolderRole) -> Result<Option<Folder>> {
    Ok(conn
        .prepare_cached(&format!(
            "{SELECT} WHERE f.account_id = ?1 AND f.role = ?2 LIMIT 1"
        ))?
        .query_row(params![account_id, role.as_db()], from_row)
        .optional()?)
}

pub fn insert(conn: &Connection, account_id: i64, folder: &RemoteFolder) -> Result<i64> {
    Ok(conn.query_row(
        "INSERT INTO folders (account_id, path, name, delimiter, role)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (account_id, path) DO UPDATE SET
             name = excluded.name, delimiter = excluded.delimiter, role = excluded.role
         RETURNING id",
        params![
            account_id,
            folder.path,
            folder.name,
            folder.delimiter,
            folder.role.as_db()
        ],
        |row| row.get(0),
    )?)
}

/// Gleicht die Ordnerliste ab. `true`, wenn sich etwas geändert hat.
pub fn reconcile(conn: &Connection, account_id: i64, remote: &[RemoteFolder]) -> Result<bool> {
    let known: Vec<Folder> = list(conn)?
        .into_iter()
        .filter(|f| f.account_id == account_id)
        .collect();
    let mut changed = false;
    for folder in known {
        if !remote.iter().any(|r| r.path == folder.path) {
            // Offline angelegte Ordner stehen noch in der Warteschlange.
            let pending: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM pending_ops WHERE kind = 'create' AND folder_id = ?1)",
                [folder.id],
                |row| row.get(0),
            )?;
            if !pending {
                conn.execute("DELETE FROM folders WHERE id = ?1", [folder.id])?;
                changed = true;
            }
        }
    }
    for folder in remote {
        let same = conn
            .prepare_cached(
                "SELECT 1 FROM folders WHERE account_id = ?1 AND path = ?2 AND name = ?3
                 AND delimiter IS ?4 AND role = ?5",
            )?
            .exists(params![
                account_id,
                folder.path,
                folder.name,
                folder.delimiter,
                folder.role.as_db()
            ])?;
        if !same {
            insert(conn, account_id, folder)?;
            changed = true;
        }
    }
    if changed {
        super::messages::remove_empty_threads(conn, account_id)?;
    }
    Ok(changed)
}

pub fn sync_state(conn: &Connection, folder_id: i64) -> Result<SyncState> {
    Ok(conn.query_row(
        "SELECT uid_validity, highest_modseq, uid_next FROM folders WHERE id = ?1",
        [folder_id],
        |row| {
            Ok(SyncState {
                uid_validity: row.get(0)?,
                highest_modseq: row.get(1)?,
                uid_next: row.get(2)?,
            })
        },
    )?)
}

pub fn set_sync_state(conn: &Connection, folder_id: i64, state: SyncState) -> Result<()> {
    conn.execute(
        "UPDATE folders SET uid_validity = ?2, highest_modseq = ?3, uid_next = ?4 WHERE id = ?1",
        params![
            folder_id,
            state.uid_validity,
            state.highest_modseq,
            state.uid_next
        ],
    )?;
    Ok(())
}
