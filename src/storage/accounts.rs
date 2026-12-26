use rusqlite::{Connection, Row, named_params, params};

use crate::error::Result;
use crate::models::{Account, Security, ServerConfig, SyncPeriod};

fn from_row(row: &Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get("id")?,
        secret_key: row.get("secret_key")?,
        goa_id: row.get("goa_id")?,
        sender_name: row.get("sender_name")?,
        email: row.get("email")?,
        imap: ServerConfig {
            host: row.get("imap_host")?,
            port: row.get("imap_port")?,
            security: Security::from_db(row.get("imap_security")?),
            username: row.get("imap_user")?,
        },
        smtp: ServerConfig {
            host: row.get("smtp_host")?,
            port: row.get("smtp_port")?,
            security: Security::from_db(row.get("smtp_security")?),
            username: row.get("smtp_user")?,
        },
        sync_period: SyncPeriod::from_days(row.get("sync_days")?),
        prune_old: row.get("prune_old")?,
    })
}

pub fn list(conn: &Connection) -> Result<Vec<Account>> {
    let mut stmt = conn.prepare_cached("SELECT * FROM accounts ORDER BY id")?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Account> {
    Ok(conn.query_row("SELECT * FROM accounts WHERE id = ?1", [id], from_row)?)
}

pub fn email_exists(conn: &Connection, email: &str, except_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE email = ?1 AND id <> ?2)",
        params![email, except_id],
        |row| row.get(0),
    )?)
}

/// Legt das Konto an (`id == 0`) oder aktualisiert es und gibt die ID zurück.
pub fn save(conn: &Connection, account: &Account) -> Result<i64> {
    let sql = if account.id == 0 {
        "INSERT INTO accounts (secret_key, sender_name, email,
             imap_host, imap_port, imap_security, imap_user,
             smtp_host, smtp_port, smtp_security, smtp_user, sync_days, prune_old, goa_id)
         VALUES (:key, :name, :email, :ih, :ip, :is, :iu, :sh, :sp, :ss, :su, :days, :prune, :goa)
         RETURNING id"
    } else {
        "UPDATE accounts SET secret_key = :key, sender_name = :name, email = :email,
             imap_host = :ih, imap_port = :ip, imap_security = :is, imap_user = :iu,
             smtp_host = :sh, smtp_port = :sp, smtp_security = :ss, smtp_user = :su,
             sync_days = :days, prune_old = :prune, goa_id = :goa
         WHERE id = :id RETURNING id"
    };
    let mut stmt = conn.prepare(sql)?;
    let base = named_params! {
        ":key": account.secret_key, ":name": account.sender_name, ":email": account.email,
        ":ih": account.imap.host, ":ip": account.imap.port,
        ":is": account.imap.security.as_db(), ":iu": account.imap.username,
        ":sh": account.smtp.host, ":sp": account.smtp.port,
        ":ss": account.smtp.security.as_db(), ":su": account.smtp.username,
        ":days": account.sync_period.days(), ":prune": account.prune_old, ":goa": account.goa_id,
    };
    let mut values = base.to_vec();
    if account.id != 0 {
        values.push((":id", &account.id));
    }
    Ok(stmt.query_row(values.as_slice(), |row| row.get(0))?)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    // `messages.thread_id` kaskadiert bewusst nicht, deshalb zuerst die Nachrichten.
    conn.execute("DELETE FROM messages WHERE account_id = ?1", [id])?;
    conn.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
    Ok(())
}
