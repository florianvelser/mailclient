CREATE TABLE accounts (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    secret_key    TEXT    NOT NULL UNIQUE,
    sender_name   TEXT    NOT NULL,
    email         TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    imap_host     TEXT    NOT NULL,
    imap_port     INTEGER NOT NULL,
    imap_security INTEGER NOT NULL,
    imap_user     TEXT    NOT NULL,
    smtp_host     TEXT    NOT NULL,
    smtp_port     INTEGER NOT NULL,
    smtp_security INTEGER NOT NULL,
    smtp_user     TEXT    NOT NULL,
    sync_days     INTEGER,             -- NULL: unbegrenzt
    prune_old     INTEGER NOT NULL
);

CREATE TABLE folders (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id     INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    path           TEXT    NOT NULL,
    name           TEXT    NOT NULL,
    delimiter      TEXT,
    role           INTEGER NOT NULL,
    uid_validity   INTEGER,
    highest_modseq INTEGER,
    UNIQUE (account_id, path)
);

CREATE TABLE threads (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE
);

-- Jede bekannte oder nur referenzierte Message-ID verweist auf ihre Konversation.
CREATE TABLE thread_refs (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    ref        TEXT    NOT NULL,
    thread_id  INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    PRIMARY KEY (account_id, ref)
) WITHOUT ROWID;
CREATE INDEX thread_refs_thread ON thread_refs(thread_id);

CREATE TABLE messages (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    folder_id       INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    thread_id       INTEGER NOT NULL REFERENCES threads(id),
    uid             INTEGER,           -- NULL: lokal verschoben, neue UID noch unbekannt
    message_id      TEXT,
    refs            TEXT    NOT NULL,  -- JSON
    subject         TEXT    NOT NULL,
    from_name       TEXT    NOT NULL,
    from_addr       TEXT    NOT NULL,
    reply_to        TEXT    NOT NULL,  -- JSON
    to_addrs        TEXT    NOT NULL,  -- JSON
    cc_addrs        TEXT    NOT NULL,  -- JSON
    to_display      TEXT    NOT NULL,
    date            INTEGER NOT NULL,
    seen            INTEGER NOT NULL,
    flagged         INTEGER NOT NULL,
    answered        INTEGER NOT NULL,
    has_attachments INTEGER NOT NULL,
    truncated       INTEGER NOT NULL,
    preview         TEXT    NOT NULL,
    UNIQUE (folder_id, uid)
);
CREATE INDEX messages_folder_thread ON messages(folder_id, thread_id, date);
CREATE INDEX messages_thread  ON messages(thread_id);
CREATE INDEX messages_account ON messages(account_id);
CREATE INDEX messages_unread  ON messages(folder_id) WHERE seen = 0;
CREATE INDEX messages_moved   ON messages(folder_id) WHERE uid IS NULL;

-- Getrennt von den Kopfdaten, damit Listenabfragen keine großen Zeilen lesen.
CREATE TABLE bodies (
    message_id  INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    text        TEXT NOT NULL,
    html        TEXT,
    attachments TEXT NOT NULL          -- JSON
);

-- Offline ausgeführte Aktionen, die der Server noch nicht kennt.
CREATE TABLE pending_ops (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id       INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    kind             TEXT    NOT NULL, -- create | flag | move | expunge | append
    folder_id        INTEGER REFERENCES folders(id) ON DELETE CASCADE,
    uid              INTEGER,
    message_id       INTEGER REFERENCES messages(id) ON DELETE CASCADE,
    target_folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
    flag             TEXT,
    value            INTEGER,
    data             BLOB
);
CREATE INDEX pending_ops_account ON pending_ops(account_id);
CREATE INDEX pending_ops_message ON pending_ops(message_id);
CREATE INDEX pending_ops_source  ON pending_ops(folder_id, uid);
CREATE INDEX pending_ops_target  ON pending_ops(target_folder_id);

-- Kontextloser Index: der Text liegt nur einmal (in `bodies`) auf der Platte.
CREATE VIRTUAL TABLE messages_fts USING fts5(
    subject, sender, recipients, body,
    content = '', contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);
CREATE TRIGGER messages_fts_delete AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid = old.id;
END;
