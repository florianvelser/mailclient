//! Lokale Änderungen und die Warteschlange, die sie zum Server trägt.
//!
//! Jede Aktion wirkt sofort in der Datenbank und wird in derselben Transaktion
//! als `pending_ops`-Eintrag vorgemerkt. So funktioniert alles auch offline.

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{Error, Result};
use crate::models::{Flag, FolderRole};

use super::folders::{self, RemoteFolder};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpKind {
    Create,
    Flag {
        flag: Flag,
        value: bool,
    },
    Move {
        target_id: i64,
        target_path: String,
    },
    Expunge,
    /// Entwürfe tragen `\Draft`, Kopien gesendeter Mails `\Seen`.
    Append {
        data: Vec<u8>,
        draft: bool,
    },
}

/// Eine vorgemerkte Aktion mit allem, was der Server dafür braucht.
#[derive(Debug, Clone)]
pub struct PendingOp {
    pub id: i64,
    pub kind: OpKind,
    pub folder_id: i64,
    pub folder_path: String,
    pub uid: Option<u32>,
}

pub fn set_flag(conn: &Connection, message_ids: &[i64], flag: Flag, value: bool) -> Result<()> {
    let column = flag.column();
    for id in message_ids {
        let changed = conn
            .prepare_cached(&format!(
                "UPDATE messages SET {column} = ?2 WHERE id = ?1 AND {column} <> ?2"
            ))?
            .execute(params![id, value])?;
        if changed == 0 {
            continue;
        }
        conn.execute(
            "DELETE FROM pending_ops WHERE message_id = ?1 AND kind = 'flag' AND flag = ?2",
            params![id, column],
        )?;
        conn.execute(
            "INSERT INTO pending_ops (account_id, kind, message_id, flag, value)
             SELECT account_id, 'flag', id, ?2, ?3 FROM messages WHERE id = ?1",
            params![id, column, value],
        )?;
    }
    Ok(())
}

/// Eine vorgemerkte, noch nicht begonnene Verschiebung: Kennung, Quellordner, UID.
fn waiting_move(conn: &Connection, message_id: i64) -> Result<Option<(i64, i64, u32)>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, folder_id, uid FROM pending_ops
             WHERE message_id = ?1 AND kind = 'move' AND started = 0",
        )?
        .query_row([message_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?)
}

/// Verschiebt Nachrichten und liefert die Anzahl derer, die gerade übertragen
/// werden und deshalb unverändert blieben.
pub fn move_messages(conn: &Connection, message_ids: &[i64], target_id: i64) -> Result<usize> {
    let mut skipped = 0;
    for id in message_ids {
        let (folder_id, uid): (i64, Option<u32>) = conn.query_row(
            "SELECT folder_id, uid FROM messages WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if folder_id == target_id {
            continue;
        }
        let mut new_uid = None;
        if let Some(uid) = uid {
            conn.execute(
                "INSERT INTO pending_ops
                     (account_id, kind, folder_id, uid, message_id, target_folder_id)
                 SELECT account_id, 'move', folder_id, ?2, id, ?3 FROM messages WHERE id = ?1",
                params![id, uid, target_id],
            )?;
        } else if let Some((op, source_id, uid)) = waiting_move(conn, *id)? {
            if source_id == target_id {
                conn.execute("DELETE FROM pending_ops WHERE id = ?1", [op])?;
                new_uid = Some(uid);
            } else {
                conn.execute(
                    "UPDATE pending_ops SET target_folder_id = ?2 WHERE id = ?1",
                    params![op, target_id],
                )?;
            }
        } else {
            skipped += 1;
            continue;
        }
        conn.execute(
            "UPDATE messages SET folder_id = ?2, uid = ?3 WHERE id = ?1",
            params![id, target_id, new_uid],
        )?;
    }
    Ok(skipped)
}

/// Löscht endgültig, lokal wie auf dem Server. Rückgabe wie bei [`move_messages`].
pub fn expunge(conn: &Connection, account_id: i64, message_ids: &[i64]) -> Result<usize> {
    let mut skipped = 0;
    for id in message_ids {
        let (folder_id, uid): (i64, Option<u32>) = conn.query_row(
            "SELECT folder_id, uid FROM messages WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let source = match uid {
            Some(uid) => Some((folder_id, uid)),
            None => waiting_move(conn, *id)?.map(|(_, folder_id, uid)| (folder_id, uid)),
        };
        let Some((folder_id, uid)) = source else {
            skipped += 1;
            continue;
        };
        conn.execute(
            "INSERT INTO pending_ops (account_id, kind, folder_id, uid)
             VALUES (?1, 'expunge', ?2, ?3)",
            params![account_id, folder_id, uid],
        )?;
        // Löscht über den Fremdschlüssel auch eine wartende Verschiebung.
        conn.execute("DELETE FROM messages WHERE id = ?1", [id])?;
    }
    super::messages::remove_empty_threads(conn, account_id)?;
    Ok(skipped)
}

pub fn append(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    data: &[u8],
    draft: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO pending_ops (account_id, kind, folder_id, data, value)
         VALUES (?1, 'append', ?2, ?3, ?4)",
        params![account_id, folder_id, data, draft],
    )?;
    Ok(())
}

/// ID des Ordners mit dieser Funktion; legt ihn bei Bedarf an (auch auf dem Server).
pub fn ensure_folder(conn: &Connection, account_id: i64, role: FolderRole) -> Result<i64> {
    let (path, name) = match role {
        FolderRole::Archive => ("Archiv", "Archiv"),
        // Pfade stehen in modifiziertem UTF-7.
        FolderRole::Drafts => ("Entw&APw-rfe", "Entwürfe"),
        FolderRole::Trash => ("Papierkorb", "Papierkorb"),
        _ => return Err(Error::Internal("Ordner nicht anlegbar".into())),
    };
    if let Some(folder) = folders::by_role(conn, account_id, role)? {
        return Ok(folder.id);
    }
    let siblings: Vec<_> = folders::list(conn)?
        .into_iter()
        .filter(|f| f.account_id == account_id)
        .collect();
    let delimiter = siblings.iter().find_map(|f| f.delimiter.clone());
    // Manche Server erlauben Ordner nur unterhalb von INBOX.
    let prefix = delimiter
        .as_ref()
        .map(|d| format!("INBOX{d}"))
        .filter(|prefix| {
            siblings.len() > 1
                && siblings
                    .iter()
                    .all(|f| f.role == FolderRole::Inbox || f.path.starts_with(prefix.as_str()))
        })
        .unwrap_or_default();
    let id = folders::insert(
        conn,
        account_id,
        &RemoteFolder {
            path: format!("{prefix}{path}"),
            name: name.into(),
            delimiter,
            role,
        },
    )?;
    conn.execute(
        "INSERT INTO pending_ops (account_id, kind, folder_id) VALUES (?1, 'create', ?2)",
        [account_id, id],
    )?;
    Ok(id)
}

/// Ausführbare Aktionen in der Reihenfolge ihrer Übertragung.
///
/// Ordner entstehen zuerst. Flags folgen vor den Verschiebungen: sie gelten dann
/// noch für die alte UID im Quellordner. Flags bereits verschobener Nachrichten
/// ohne neue UID bleiben stehen, bis der Zielordner abgeglichen ist.
pub fn pending(conn: &Connection, account_id: i64) -> Result<Vec<PendingOp>> {
    let mut stmt = conn.prepare_cached(
        "SELECT op.id, op.kind, f.id, f.path, coalesce(op.uid, m.uid, mv.uid),
             op.flag, op.value, op.target_folder_id, t.path, op.data
         FROM pending_ops op
         LEFT JOIN messages m ON m.id = op.message_id
         LEFT JOIN pending_ops mv
             ON op.kind = 'flag' AND mv.kind = 'move' AND mv.message_id = op.message_id
         JOIN folders f ON f.id = coalesce(op.folder_id, mv.folder_id, m.folder_id)
         LEFT JOIN folders t ON t.id = op.target_folder_id
         WHERE op.account_id = ?1
         ORDER BY CASE op.kind WHEN 'create' THEN 0 WHEN 'flag' THEN 1 ELSE 2 END, op.id",
    )?;
    let mut rows = stmt.query([account_id])?;
    let mut ops = Vec::new();
    while let Some(row) = rows.next()? {
        let uid: Option<u32> = row.get(4)?;
        let kind: String = row.get(1)?;
        let kind = match kind.as_str() {
            "create" => OpKind::Create,
            "append" => OpKind::Append {
                data: row.get(9)?,
                draft: row.get::<_, Option<bool>>(6)?.unwrap_or_default(),
            },
            _ if uid.is_none() => continue,
            "expunge" => OpKind::Expunge,
            "move" => OpKind::Move {
                target_id: row.get(7)?,
                target_path: row.get(8)?,
            },
            "flag" => {
                let name: String = row.get(5)?;
                let Some(flag) = Flag::from_column(&name) else {
                    continue;
                };
                OpKind::Flag {
                    flag,
                    value: row.get(6)?,
                }
            }
            _ => continue,
        };
        ops.push(PendingOp {
            id: row.get(0)?,
            kind,
            folder_id: row.get(2)?,
            folder_path: row.get(3)?,
            uid,
        });
    }
    Ok(ops)
}

pub fn has_pending(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(!pending(conn, account_id)?.is_empty())
}

/// Die nächsten gleichartigen Aktionen, die sich einen Befehl teilen können.
///
/// Sie gelten damit als begonnen und lassen sich nicht mehr umlenken.
pub fn begin(conn: &Connection, account_id: i64) -> Result<Vec<PendingOp>> {
    let mut group = pending(conn, account_id)?;
    let length = group
        .chunk_by(|a, b| {
            a.folder_id == b.folder_id
                && a.kind == b.kind
                && !matches!(a.kind, OpKind::Append { .. } | OpKind::Create)
        })
        .next()
        .map_or(0, <[_]>::len);
    group.truncate(length);
    let mut stmt = conn.prepare_cached("UPDATE pending_ops SET started = 1 WHERE id = ?1")?;
    for op in &group {
        stmt.execute([op.id])?;
    }
    Ok(group)
}

pub fn finish(conn: &Connection, op_ids: &[i64], now: i64) -> Result<()> {
    let mut departed = conn.prepare_cached(
        "INSERT OR REPLACE INTO departed (folder_id, uid, at)
         SELECT folder_id, uid, ?2 FROM pending_ops
         WHERE id = ?1 AND kind IN ('move', 'expunge')",
    )?;
    for id in op_ids {
        departed.execute([*id, now])?;
    }
    let mut stmt = conn.prepare_cached("DELETE FROM pending_ops WHERE id = ?1")?;
    for id in op_ids {
        stmt.execute([id])?;
    }
    Ok(())
}

/// Verwirft vom Server abgelehnte Aktionen und erzwingt, dass der nächste
/// Abgleich den tatsächlichen Stand des Servers wiederherstellt.
pub fn reject(conn: &Connection, op_ids: &[i64]) -> Result<()> {
    for id in op_ids {
        let moved: Option<(i64, i64)> = conn
            .query_row(
                "SELECT message_id, folder_id FROM pending_ops WHERE id = ?1 AND kind = 'move'",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        conn.execute(
            "UPDATE folders SET highest_modseq = NULL WHERE id IN (
                 SELECT coalesce(op.folder_id, m.folder_id) FROM pending_ops op
                 LEFT JOIN messages m ON m.id = op.message_id WHERE op.id = ?1)",
            [id],
        )?;
        conn.execute("DELETE FROM pending_ops WHERE id = ?1", [id])?;
        if let Some((message_id, _)) = moved {
            // Liegt auf dem Server weiter im Quellordner und wird neu geladen.
            conn.execute(
                "DELETE FROM messages WHERE id = ?1 AND uid IS NULL",
                [message_id],
            )?;
        }
    }
    Ok(())
}
