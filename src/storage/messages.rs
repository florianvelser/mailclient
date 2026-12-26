use std::collections::{BTreeSet, HashSet};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::Result;
use crate::models::{
    Address, EmailDetail, EmailSummary, Flag, Flags, FolderRole, ParsedMessage, Thread, ThreadRef,
};

const PREVIEW_CHARS: usize = 160;

/// Ergebnis von [`store`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    Added {
        message_id: i64,
        thread_id: i64,
    },
    /// Eine lokal verschobene Nachricht wurde im Zielordner wiedererkannt.
    Adopted,
    Skipped,
}

/// Speichert eine geladene Nachricht samt Volltextindex und Konversation.
///
/// Lokal verschobene oder gelöschte Nachrichten werden übergangen, auch wenn der
/// Server sie noch oder kurzzeitig wieder meldet.
pub fn store(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    msg: &ParsedMessage,
) -> Result<Stored> {
    let leaving: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM pending_ops
             WHERE folder_id = ?1 AND uid = ?2 AND kind IN ('move', 'expunge'))
             OR EXISTS (SELECT 1 FROM departed WHERE folder_id = ?1 AND uid = ?2)",
        )?
        .query_row(params![folder_id, msg.uid], |row| row.get(0))?;
    if leaving {
        return Ok(Stored::Skipped);
    }

    // Eine lokal hierher verschobene Nachricht bekommt nur ihre neue UID.
    if let Some(message_id) = &msg.message_id {
        let moved: Option<i64> = conn
            .prepare_cached(
                "SELECT id FROM messages
                 WHERE folder_id = ?1 AND uid IS NULL AND message_id = ?2 LIMIT 1",
            )?
            .query_row(params![folder_id, message_id], |row| row.get(0))
            .optional()?;
        if let Some(id) = moved {
            conn.execute(
                "UPDATE messages SET uid = ?2 WHERE id = ?1",
                params![id, msg.uid],
            )?;
            update_flags(conn, folder_id, msg.uid, msg.flags)?;
            return Ok(Stored::Adopted);
        }
    }

    let thread_id = assign_thread(conn, account_id, msg)?;
    let to_display = msg
        .to
        .iter()
        .map(Address::display)
        .collect::<Vec<_>>()
        .join(", ");
    let inserted: Option<i64> = conn
        .prepare_cached(
            "INSERT INTO messages (account_id, folder_id, thread_id, uid, message_id, refs,
                 subject, from_name, from_addr, reply_to, to_addrs, cc_addrs, to_display, date,
                 seen, flagged, answered, has_attachments, truncated, preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                 ?17, ?18, ?19, ?20)
             ON CONFLICT (folder_id, uid) DO NOTHING RETURNING id",
        )?
        .query_row(
            params![
                account_id,
                folder_id,
                thread_id,
                msg.uid,
                msg.message_id,
                serde_json::to_string(&msg.references)?,
                msg.subject,
                msg.from.name,
                msg.from.email,
                serde_json::to_string(&msg.reply_to)?,
                serde_json::to_string(&msg.to)?,
                serde_json::to_string(&msg.cc)?,
                to_display,
                msg.date,
                msg.flags.seen,
                msg.flags.flagged,
                msg.flags.answered,
                !msg.attachments.is_empty(),
                msg.truncated,
                preview(&msg.text),
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = inserted else {
        return Ok(Stored::Skipped);
    };

    store_content(conn, id, msg)?;
    Ok(Stored::Added {
        message_id: id,
        thread_id,
    })
}

fn store_content(conn: &Connection, id: i64, msg: &ParsedMessage) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO bodies (message_id, text, html, attachments) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![
        id,
        msg.text,
        msg.html,
        serde_json::to_string(&msg.attachments)?
    ])?;

    let recipients: Vec<String> = msg
        .to
        .iter()
        .chain(&msg.cc)
        .map(|a| format!("{} {}", a.name, a.email))
        .collect();
    conn.prepare_cached(
        "INSERT INTO messages_fts (rowid, subject, sender, recipients, body)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        id,
        msg.subject,
        format!("{} {}", msg.from.name, msg.from.email),
        recipients.join(" "),
        msg.text,
    ])?;
    Ok(())
}

/// Ersetzt den Inhalt einer zunächst nur teilweise geladenen Nachricht.
pub fn complete(conn: &Connection, id: i64, msg: &ParsedMessage) -> Result<()> {
    let known = conn.execute(
        "UPDATE messages SET truncated = 0, has_attachments = ?2, preview = ?3 WHERE id = ?1",
        params![id, !msg.attachments.is_empty(), preview(&msg.text)],
    )?;
    if known > 0 {
        conn.execute("DELETE FROM bodies WHERE message_id = ?1", [id])?;
        conn.execute("DELETE FROM messages_fts WHERE rowid = ?1", [id])?;
        store_content(conn, id, msg)?;
    }
    Ok(())
}

/// Wo eine Nachricht auf dem Server liegt.
#[derive(Debug, Clone)]
pub struct Location {
    pub account_id: i64,
    pub path: String,
    pub uid: Option<u32>,
    pub uid_validity: Option<u32>,
}

pub fn location(conn: &Connection, id: i64) -> Result<Location> {
    Ok(conn.query_row(
        "SELECT m.account_id, f.path, m.uid, f.uid_validity
         FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
        [id],
        |row| {
            Ok(Location {
                account_id: row.get(0)?,
                path: row.get(1)?,
                uid: row.get(2)?,
                uid_validity: row.get(3)?,
            })
        },
    )?)
}

fn preview(text: &str) -> String {
    let mut out = String::new();
    let words = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .flat_map(str::split_whitespace);
    let mut chars = 0;
    for word in words {
        if chars > 0 {
            out.push(' ');
        }
        out.extend(word.chars().take(PREVIEW_CHARS));
        chars += word.chars().count() + 1;
        if chars > PREVIEW_CHARS {
            break;
        }
    }
    out
}

/// Findet die Konversation über `Message-ID`, `In-Reply-To` und `References`.
///
/// Verbindet die Nachricht zuvor getrennte Konversationen (Mails kommen oft in
/// falscher Reihenfolge an), werden diese zusammengeführt.
fn assign_thread(conn: &Connection, account_id: i64, msg: &ParsedMessage) -> Result<i64> {
    let refs: BTreeSet<&str> = msg
        .references
        .iter()
        .chain(&msg.message_id)
        .map(String::as_str)
        .collect();

    let mut threads = BTreeSet::new();
    let mut lookup = conn
        .prepare_cached("SELECT thread_id FROM thread_refs WHERE account_id = ?1 AND ref = ?2")?;
    for reference in &refs {
        if let Some(id) = lookup
            .query_row(params![account_id, reference], |row| row.get::<_, i64>(0))
            .optional()?
        {
            threads.insert(id);
        }
    }

    let mut threads = threads.into_iter();
    let thread_id = match threads.next() {
        Some(id) => id,
        None => {
            conn.execute("INSERT INTO threads (account_id) VALUES (?1)", [account_id])?;
            conn.last_insert_rowid()
        }
    };
    for other in threads {
        let merge = params![thread_id, other];
        conn.execute(
            "UPDATE messages SET thread_id = ?1 WHERE thread_id = ?2",
            merge,
        )?;
        conn.execute(
            "UPDATE thread_refs SET thread_id = ?1 WHERE thread_id = ?2",
            merge,
        )?;
        conn.execute("DELETE FROM threads WHERE id = ?1", [other])?;
    }

    let mut insert = conn.prepare_cached(
        "INSERT OR IGNORE INTO thread_refs (account_id, ref, thread_id) VALUES (?1, ?2, ?3)",
    )?;
    for reference in refs {
        insert.execute(params![account_id, reference, thread_id])?;
    }
    Ok(thread_id)
}

pub fn remove_empty_threads(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM threads WHERE account_id = ?1
         AND NOT EXISTS (SELECT 1 FROM messages WHERE thread_id = threads.id)",
        [account_id],
    )?;
    Ok(())
}

/// Alle dem Server bekannten UIDs eines Ordners.
pub fn uids(conn: &Connection, folder_id: i64) -> Result<HashSet<u32>> {
    let mut stmt =
        conn.prepare_cached("SELECT uid FROM messages WHERE folder_id = ?1 AND uid IS NOT NULL")?;
    let rows = stmt.query_map([folder_id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_uids(conn: &Connection, folder_id: i64, uids: &[u32]) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM messages WHERE folder_id = ?1 AND uid = ?2")?;
    for uid in uids {
        stmt.execute(params![folder_id, uid])?;
    }
    Ok(())
}

/// Ein Server, der eine Aktion nach dieser Zeit noch nicht zeigt, hat sie
/// wirklich nicht ausgeführt; dann gilt wieder sein Stand.
const DEPARTED_SECONDS: i64 = 60 * 60;

/// UIDs, die durch eigene Aktionen gerade erst verschwunden sind.
pub fn departed(conn: &Connection, folder_id: i64, now: i64) -> Result<HashSet<u32>> {
    conn.execute(
        "DELETE FROM departed WHERE at < ?1",
        [now - DEPARTED_SECONDS],
    )?;
    let mut stmt = conn.prepare_cached("SELECT uid FROM departed WHERE folder_id = ?1")?;
    let rows = stmt.query_map([folder_id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Entfernt alle Nachrichten eines Ordners, weil seine UIDs ungültig wurden.
pub fn reset_folder(conn: &Connection, folder_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM pending_ops WHERE folder_id = ?1 AND kind IN ('move', 'expunge')",
        [folder_id],
    )?;
    conn.execute("DELETE FROM departed WHERE folder_id = ?1", [folder_id])?;
    conn.execute(
        "DELETE FROM messages WHERE folder_id = ?1 AND uid IS NOT NULL",
        [folder_id],
    )?;
    Ok(())
}

/// Entfernt verschobene Nachrichten, die der Server nicht wiedererkennbar
/// bestätigt hat (etwa weil sie außerhalb des Sync-Zeitraums liegen).
pub fn drop_unconfirmed(conn: &Connection, folder_id: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM messages WHERE folder_id = ?1 AND uid IS NULL
         AND NOT EXISTS (SELECT 1 FROM pending_ops
             WHERE message_id = messages.id AND kind = 'move')",
        [folder_id],
    )?)
}

/// Übernimmt Flags vom Server, außer dort, wo eine lokale Änderung noch aussteht.
pub fn update_flags(conn: &Connection, folder_id: i64, uid: u32, flags: Flags) -> Result<bool> {
    let mut changed = 0;
    for (flag, value) in [
        (Flag::Seen, flags.seen),
        (Flag::Flagged, flags.flagged),
        (Flag::Answered, flags.answered),
    ] {
        let column = flag.column();
        changed += conn
            .prepare_cached(&format!(
                "UPDATE messages SET {column} = ?3
                 WHERE folder_id = ?1 AND uid = ?2 AND {column} <> ?3
                 AND NOT EXISTS (SELECT 1 FROM pending_ops
                     WHERE message_id = messages.id AND kind = 'flag' AND flag = ?4)"
            ))?
            .execute(params![folder_id, uid, value, column])?;
    }
    Ok(changed > 0)
}

/// Konversationen eines Ordners, neueste zuerst.
pub fn threads(conn: &Connection, folder_id: i64, limit: u32) -> Result<Vec<Thread>> {
    query_threads(conn, "m.folder_id = ?1", params![folder_id, limit])
}

/// Volltextsuche über alle Ordner eines Kontos. Papierkorb und Spam zählen nur,
/// wenn sie selbst gerade geöffnet sind; sonst blieben gelöschte Mails Treffer.
pub fn search(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    query: &str,
    limit: u32,
) -> Result<Vec<Thread>> {
    let Some(query) = fts_query(query) else {
        return Ok(Vec::new());
    };
    let mut threads = query_threads(
        conn,
        "m.account_id = ?1 AND (f.role NOT IN (4, 5) OR m.folder_id = ?4) AND m.id IN
             (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?3)",
        params![account_id, limit, query, folder_id],
    )?;
    let discarded: HashSet<i64> = super::folders::list(conn)?
        .into_iter()
        .filter(|f| matches!(f.role, FolderRole::Junk | FolderRole::Trash))
        .map(|f| f.id)
        .collect();
    for thread in &mut threads {
        thread.everywhere = !discarded.contains(&thread.folder_id);
    }
    Ok(threads)
}

fn query_threads(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<Thread>> {
    // SQLite liest einfache Spalten neben einem einzelnen MAX() garantiert aus
    // der Zeile mit dem Maximum, hier also aus der neuesten Nachricht.
    let sql = format!(
        "SELECT m.thread_id, m.folder_id, MAX(m.date), m.subject, m.preview,
             count(*), sum(m.seen = 0), sum(m.flagged), sum(m.has_attachments),
             group_concat(DISTINCT CASE
                 WHEN f.role IN (1, 2) THEN 'An: ' || m.to_display
                 WHEN m.from_name <> '' THEN m.from_name
                 ELSE m.from_addr END)
         FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE {filter}
         GROUP BY m.thread_id ORDER BY 3 DESC, 1 DESC LIMIT ?2"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params, |row| {
        let participants: String = row.get(9)?;
        Ok(Thread {
            id: row.get(0)?,
            folder_id: row.get(1)?,
            date: row.get(2)?,
            subject: row.get(3)?,
            preview: row.get(4)?,
            count: row.get(5)?,
            unread: row.get(6)?,
            flagged: row.get::<_, u32>(7)? > 0,
            has_attachments: row.get::<_, u32>(8)? > 0,
            everywhere: false,
            participants: participants
                .split(',')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(", "),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Wandelt eine Nutzereingabe in eine FTS5-Abfrage: alle Wörter müssen
/// vorkommen, jeweils als Präfix. Anführungszeichen neutralisieren FTS-Syntax.
fn fts_query(input: &str) -> Option<String> {
    let terms: Vec<String> = input
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

const SUMMARY_COLUMNS: &str = "m.id, m.folder_id, f.role, m.subject, m.from_name, m.from_addr,
    m.date, m.seen, m.flagged, m.answered, m.preview";

fn summary_from_row(row: &Row<'_>) -> rusqlite::Result<EmailSummary> {
    Ok(EmailSummary {
        id: row.get(0)?,
        folder_id: row.get(1)?,
        folder_role: FolderRole::from_db(row.get(2)?),
        subject: row.get(3)?,
        from: Address {
            name: row.get(4)?,
            email: row.get(5)?,
        },
        date: row.get(6)?,
        flags: Flags {
            seen: row.get(7)?,
            flagged: row.get(8)?,
            answered: row.get(9)?,
        },
        preview: row.get(10)?,
    })
}

/// Nachrichten, auf die sich eine Aktion bezieht, älteste zuerst.
///
/// Bei Suchtreffern sind das alle Ordner außer Spam und Papierkorb; `received`
/// lässt dort zusätzlich Gesendetes und Entwürfe aus, etwa beim Archivieren.
pub fn in_thread(
    conn: &Connection,
    thread: ThreadRef,
    received: bool,
) -> Result<Vec<EmailSummary>> {
    let filter = match (thread.everywhere, received) {
        (false, _) => "m.folder_id = ?2",
        (true, false) => "(m.folder_id = ?2 OR f.role NOT IN (4, 5))",
        (true, true) => "f.role NOT IN (1, 2, 4, 5) AND ?2 = ?2",
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE m.thread_id = ?1 AND {filter} ORDER BY m.date, m.id"
    ))?;
    let rows = stmt.query_map([thread.id, thread.folder_id], summary_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Vollständige Konversation über alle Ordner, älteste Nachricht zuerst.
///
/// Entwürfe, Spam und Papierkorb erscheinen nur, wenn die Konversation von dort
/// geöffnet wurde. Kopien derselben Nachricht (z. B. Gmails „Alle Nachrichten“)
/// werden zusammengefasst. `markup` füllt der Aufrufer außerhalb der
/// Datenbanksperre.
pub fn details(conn: &Connection, thread_id: i64, folder_id: i64) -> Result<Vec<EmailDetail>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS}, m.message_id, m.refs, m.reply_to, m.to_addrs, m.cc_addrs,
             m.truncated, b.attachments, b.text, b.html,
             EXISTS (SELECT 1 FROM trusted_senders t WHERE t.email = m.from_addr)
         FROM messages m JOIN folders f ON f.id = m.folder_id
         JOIN bodies b ON b.message_id = m.id
         WHERE m.thread_id = ?1 AND (m.folder_id = ?2 OR f.role NOT IN (1, 4, 5))
         ORDER BY m.folder_id <> ?2, m.id"
    ))?;
    let mut rows = stmt.query([thread_id, folder_id])?;
    let mut seen_ids = HashSet::new();
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let message_id: Option<String> = row.get(11)?;
        if let Some(id) = &message_id
            && !seen_ids.insert(id.clone())
        {
            continue;
        }
        let detail = EmailDetail {
            summary: summary_from_row(row)?,
            message_id,
            references: serde_json::from_str(&row.get::<_, String>(12)?)?,
            reply_to: serde_json::from_str(&row.get::<_, String>(13)?)?,
            to: serde_json::from_str(&row.get::<_, String>(14)?)?,
            cc: serde_json::from_str(&row.get::<_, String>(15)?)?,
            truncated: row.get(16)?,
            attachments: serde_json::from_str(&row.get::<_, String>(17)?)?,
            text: row.get(18)?,
            html: row.get(19)?,
            trusted: row.get(20)?,
            markup: String::new(),
        };
        result.push(detail);
    }
    result.sort_by_key(|d| (d.summary.date, d.summary.id));
    Ok(result)
}
