use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;
use crate::models::Settings;

fn flag(conn: &Connection, key: &str, default: bool) -> Result<bool> {
    let value: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(value.map_or(default, |value| value == "1"))
}

pub fn load(conn: &Connection) -> Result<Settings> {
    let default = Settings::default();
    Ok(Settings {
        notifications: flag(conn, "notifications", default.notifications)?,
        background: flag(conn, "background", default.background)?,
    })
}

pub fn save(conn: &Connection, settings: Settings) -> Result<()> {
    for (key, value) in [
        ("notifications", settings.notifications),
        ("background", settings.background),
    ] {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, if value { "1" } else { "0" }],
        )?;
    }
    Ok(())
}

pub fn trust(conn: &Connection, email: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO trusted_senders (email) VALUES (?1)",
        [email],
    )?;
    Ok(())
}
