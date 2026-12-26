use super::folders::RemoteFolder;
use super::messages::Stored;
use super::*;
use crate::models::*;

fn db() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    migrate(&mut conn).unwrap();
    conn
}

fn account(conn: &Connection) -> i64 {
    let server = ServerConfig {
        host: "mail.example.org".into(),
        port: 993,
        security: Security::Tls,
        username: "eva".into(),
    };
    let account = Account {
        id: 0,
        secret_key: "key".into(),
        goa_id: Some("account_1".into()),
        sender_name: "Eva".into(),
        email: "eva@example.org".into(),
        imap: server.clone(),
        smtp: server,
        sync_period: SyncPeriod::Quarter,
        prune_old: true,
    };
    let id = accounts::save(conn, &account).unwrap();
    assert_eq!(accounts::get(conn, id).unwrap(), Account { id, ..account });
    id
}

fn folder(conn: &Connection, account_id: i64, path: &str, role: FolderRole) -> i64 {
    folders::insert(
        conn,
        account_id,
        &RemoteFolder {
            path: path.into(),
            name: path.into(),
            delimiter: Some("/".into()),
            role,
        },
    )
    .unwrap()
}

fn message(uid: u32, id: &str, refs: &[&str]) -> ParsedMessage {
    ParsedMessage {
        uid,
        message_id: Some(id.into()),
        references: refs.iter().map(ToString::to_string).collect(),
        subject: format!("Betreff {id}"),
        from: Address {
            name: "Jürgen Groß".into(),
            email: "juergen@example.org".into(),
        },
        to: vec![Address {
            name: String::new(),
            email: "eva@example.org".into(),
        }],
        date: i64::from(uid) * 100,
        text: format!("Inhalt der Nachricht {id}\n> Zitat"),
        ..Default::default()
    }
}

fn in_folder(conn: &Connection, id: i64, folder_id: i64) -> Vec<EmailSummary> {
    let thread = ThreadRef {
        id,
        folder_id,
        everywhere: false,
    };
    messages::in_thread(conn, thread, false).unwrap()
}

#[test]
fn threads_merge_when_missing_link_arrives() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap();
    messages::store(&conn, acc, inbox, &message(3, "c", &["b"])).unwrap();
    messages::store(&conn, acc, inbox, &message(4, "x", &[])).unwrap();
    assert_eq!(messages::threads(&conn, inbox, 50).unwrap().len(), 3);

    messages::store(&conn, acc, inbox, &message(2, "b", &["a"])).unwrap();
    let threads = messages::threads(&conn, inbox, 50).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1].count, 3);
    assert_eq!(threads[1].subject, "Betreff c", "neueste Nachricht zählt");
    let details = messages::details(&conn, threads[1].id, inbox).unwrap();
    let ids: Vec<_> = details
        .iter()
        .filter_map(|d| d.message_id.as_deref())
        .collect();
    assert_eq!(ids, ["a", "b", "c"]);
}

#[test]
fn search_matches_prefix_diacritics_and_survives_syntax() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap();
    let hits = |query: &str| {
        messages::search(&conn, acc, inbox, query, 50)
            .unwrap()
            .len()
    };
    assert_eq!(hits("jurg"), 1);
    assert_eq!(hits("inhalt nachr"), 1);
    assert_eq!(hits("eva@example.org"), 1);
    assert_eq!(hits("fehlt"), 0);
    for odd in ["\"", "a\"b", "AND (", "subject:", "* -", ""] {
        hits(odd);
    }
    messages::delete_uids(&conn, inbox, &[1]).unwrap();
    assert_eq!(hits("inhalt"), 0, "Index folgt dem Löschen");
}

#[test]
fn move_keeps_row_and_adopts_new_uid() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    messages::store(&conn, acc, inbox, &message(7, "a", &[])).unwrap();
    let thread = messages::threads(&conn, inbox, 1).unwrap()[0].id;
    let id = in_folder(&conn, thread, inbox)[0].id;

    let archive = ops::ensure_folder(&conn, acc, FolderRole::Archive).unwrap();
    ops::move_messages(&conn, &[id], archive).unwrap();
    ops::set_flag(&conn, &[id], Flag::Seen, true).unwrap();

    // Reihenfolge: anlegen, Flag über die alte UID, dann verschieben.
    let pending = ops::pending(&conn, acc).unwrap();
    assert_eq!(pending[0].kind, ops::OpKind::Create);
    assert!(matches!(
        pending[1].kind,
        ops::OpKind::Flag { value: true, .. }
    ));
    assert_eq!((pending[1].folder_id, pending[1].uid), (inbox, Some(7)));
    assert!(matches!(pending[2].kind, ops::OpKind::Move { .. }));

    // Solange das Verschieben aussteht, taucht die Mail nicht wieder auf.
    assert_eq!(
        messages::store(&conn, acc, inbox, &message(7, "a", &[])).unwrap(),
        Stored::Skipped
    );
    assert_eq!(messages::drop_unconfirmed(&conn, archive).unwrap(), 0);

    let done: Vec<_> = pending.iter().map(|op| op.id).collect();
    ops::finish(&conn, &done, 1000).unwrap();
    // Auch wenn der Server sie im alten Ordner noch kurz weiter meldet.
    assert_eq!(
        messages::store(&conn, acc, inbox, &message(7, "a", &[])).unwrap(),
        Stored::Skipped
    );
    assert!(messages::departed(&conn, inbox, 1060).unwrap().contains(&7));
    assert!(messages::departed(&conn, inbox, 9000).unwrap().is_empty());
    assert_eq!(
        messages::store(&conn, acc, archive, &message(1, "a", &[])).unwrap(),
        Stored::Adopted
    );
    let moved = in_folder(&conn, thread, archive);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].id, id);
    assert!(messages::uids(&conn, archive).unwrap().contains(&1));
}

#[test]
fn server_flags_do_not_override_pending_changes() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap();
    let thread = messages::threads(&conn, inbox, 1).unwrap()[0].id;
    let id = in_folder(&conn, thread, inbox)[0].id;
    ops::set_flag(&conn, &[id], Flag::Seen, true).unwrap();

    let remote = Flags {
        flagged: true,
        ..Default::default()
    };
    assert!(messages::update_flags(&conn, inbox, 1, remote).unwrap());
    let flags = in_folder(&conn, thread, inbox)[0].flags;
    assert!(flags.seen && flags.flagged);
}

#[test]
fn rejected_move_is_refetched() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    let trash = folder(&conn, acc, "Trash", FolderRole::Trash);
    messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap();
    let thread = messages::threads(&conn, inbox, 1).unwrap()[0].id;
    let id = in_folder(&conn, thread, inbox)[0].id;
    ops::move_messages(&conn, &[id], trash).unwrap();
    let op = ops::pending(&conn, acc).unwrap()[0].id;
    ops::reject(&conn, &[op]).unwrap();
    assert!(messages::threads(&conn, trash, 9).unwrap().is_empty());
    assert!(matches!(
        messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap(),
        Stored::Added { .. }
    ));
}

#[test]
fn removing_folder_and_account_leaves_nothing_behind() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    let old = folder(&conn, acc, "Alt", FolderRole::Custom);
    messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap();
    messages::store(&conn, acc, old, &message(1, "b", &[])).unwrap();
    let remote = [RemoteFolder {
        path: "INBOX".into(),
        name: "INBOX".into(),
        delimiter: Some("/".into()),
        role: FolderRole::Inbox,
    }];
    assert!(folders::reconcile(&conn, acc, &remote).unwrap());
    assert!(!folders::reconcile(&conn, acc, &remote).unwrap());
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!((count("messages"), count("threads")), (1, 1));
    accounts::delete(&conn, acc).unwrap();
    for table in ["messages", "bodies", "threads", "thread_refs", "folders"] {
        assert_eq!(count(table), 0, "{table}");
    }
}

#[test]
fn old_database_is_upgraded() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(MIGRATIONS[0]).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    migrate(&mut conn).unwrap();
    // Früher standen in der Anhangsliste nur Dateinamen.
    let old: Vec<Attachment> = serde_json::from_str(r#"["a.pdf"]"#).unwrap();
    assert_eq!((old[0].name.as_str(), old[0].size), ("a.pdf", 0));
    let settings = settings::load(&conn).unwrap();
    assert!(settings.notifications && !settings.background);
}

#[test]
fn deleted_search_hit_disappears() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    let work = folder(&conn, acc, "Arbeit", FolderRole::Custom);
    let sent = folder(&conn, acc, "Gesendet", FolderRole::Sent);
    let trash = folder(&conn, acc, "Papierkorb", FolderRole::Trash);
    messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap();
    messages::store(&conn, acc, work, &message(2, "b", &["a"])).unwrap();
    messages::store(&conn, acc, sent, &message(3, "c", &["b"])).unwrap();

    let search = |folder| messages::search(&conn, acc, folder, "inhalt", 9).unwrap();
    let hit = search(inbox).remove(0);
    assert!(hit.everywhere);
    let ids = |received| -> Vec<i64> {
        let found = messages::in_thread(&conn, hit.reference(), received).unwrap();
        found.iter().map(|m| m.id).collect()
    };
    assert_eq!(ids(true).len(), 2, "Archivieren lässt Gesendetes liegen");
    assert_eq!(ids(false).len(), 3);
    assert_eq!(ops::move_messages(&conn, &ids(false), trash).unwrap(), 0);
    assert!(search(inbox).is_empty());
    let hit = search(trash).remove(0);
    assert!(!hit.everywhere, "im Papierkorb nur dessen Inhalt");
}

#[test]
fn waiting_moves_can_be_redirected() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    let trash = folder(&conn, acc, "Papierkorb", FolderRole::Trash);
    let work = folder(&conn, acc, "Arbeit", FolderRole::Custom);
    let Stored::Added { message_id: id, .. } =
        messages::store(&conn, acc, inbox, &message(1, "a", &[])).unwrap()
    else {
        panic!("nicht gespeichert");
    };
    ops::move_messages(&conn, &[id], trash).unwrap();
    assert_eq!(ops::move_messages(&conn, &[id], work).unwrap(), 0);
    let pending = ops::pending(&conn, acc).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(matches!(&pending[0].kind, ops::OpKind::Move { target_id, .. } if *target_id == work));

    // Zurück an den Ursprung: nichts mehr zu tun.
    ops::move_messages(&conn, &[id], inbox).unwrap();
    assert!(!ops::has_pending(&conn, acc).unwrap());
    assert!(messages::uids(&conn, inbox).unwrap().contains(&1));

    // Während der Übertragung bleibt alles, wie es ist.
    ops::move_messages(&conn, &[id], trash).unwrap();
    assert_eq!(ops::begin(&conn, acc).unwrap().len(), 1);
    assert_eq!(ops::move_messages(&conn, &[id], work).unwrap(), 1);
    assert_eq!(ops::expunge(&conn, acc, &[id]).unwrap(), 1);
}

#[test]
fn completed_message_replaces_partial_content() {
    let conn = db();
    let acc = account(&conn);
    let inbox = folder(&conn, acc, "INBOX", FolderRole::Inbox);
    let mut partial = message(1, "a", &[]);
    partial.truncated = true;
    let Stored::Added {
        message_id,
        thread_id,
    } = messages::store(&conn, acc, inbox, &partial).unwrap()
    else {
        panic!("nicht gespeichert");
    };
    let mut full = message(1, "a", &[]);
    full.text = "Endlich alles".into();
    full.attachments = vec![Attachment {
        name: "a.pdf".into(),
        mime: "application/pdf".into(),
        size: 5,
    }];
    messages::complete(&conn, message_id, &full).unwrap();
    settings::trust(&conn, "JUERGEN@example.org").unwrap();
    let detail = messages::details(&conn, thread_id, inbox)
        .unwrap()
        .remove(0);
    assert!(!detail.truncated && detail.trusted);
    assert_eq!(detail.attachments, full.attachments);
    let hits = |query| messages::search(&conn, acc, inbox, query, 9).unwrap().len();
    assert_eq!((hits("endlich"), hits("zitat")), (1, 0));
}
