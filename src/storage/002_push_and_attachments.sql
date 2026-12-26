-- Konto aus den GNOME-Online-Konten; NULL: Passwort im Schlüsselbund
ALTER TABLE accounts ADD COLUMN goa_id TEXT;
-- Erste UID, die beim nächsten Abgleich als neu eingegangen gilt
ALTER TABLE folders ADD COLUMN uid_next INTEGER;
-- 1, sobald die Übertragung begonnen hat; danach ist die Aktion unveränderlich
ALTER TABLE pending_ops ADD COLUMN started INTEGER NOT NULL DEFAULT 0;

-- Eben verschobene oder gelöschte UIDs. Manche Server melden sie noch kurz
-- weiter; ohne diesen Vermerk tauchten solche Mails wieder auf.
CREATE TABLE departed (
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid       INTEGER NOT NULL,
    at        INTEGER NOT NULL,
    PRIMARY KEY (folder_id, uid)
) WITHOUT ROWID;

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

-- Absender, deren externe Bilder immer geladen werden
CREATE TABLE trusted_senders (
    email TEXT PRIMARY KEY COLLATE NOCASE
) WITHOUT ROWID;
