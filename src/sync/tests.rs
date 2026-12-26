//! End-to-End-Test gegen echte Server, daher standardmäßig übersprungen.
//! `tests/e2e/run.sh` startet die Server und führt ihn aus.

use std::time::Duration;

use super::*;
use crate::models::{Security, ServerConfig, SyncPeriod};

fn account() -> Account {
    let server = |port, security| ServerConfig {
        host: "localhost".into(),
        port,
        security,
        username: "eva".into(),
    };
    Account {
        id: 0,
        secret_key: String::new(),
        goa_id: None,
        sender_name: "Eva Müller".into(),
        email: "eva@example.org".into(),
        imap: server(1993, Security::Tls),
        smtp: server(1587, Security::StartTls),
        sync_period: SyncPeriod::Month,
        prune_old: true,
    }
}

async fn synced(events: &async_channel::Receiver<Event>) {
    let wait = async {
        loop {
            match events.recv().await.unwrap() {
                Event::SyncFinished { .. } => return,
                Event::SyncFailed { message, .. } | Event::Notice(message) => panic!("{message}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap();
}

async fn pushed(engine: &Engine, account_id: i64) {
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (pending, moved): (i64, i64) = engine
            .0
            .storage
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT count(*) FROM pending_ops WHERE account_id = ?1),
                            (SELECT count(*) FROM messages WHERE uid IS NULL)",
                    [account_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        if (pending, moved) == (0, 0) {
            return;
        }
    }
    panic!("Aktionen wurden nicht übertragen");
}

async fn list(engine: &Engine, folder: i64) -> Vec<Thread> {
    let source = ListSource::Folder(folder);
    engine.clone().threads(source, 100).await.unwrap()
}

fn by_subject(list: &[Thread], subject: &str) -> Thread {
    list.iter()
        .find(|t| t.subject.contains(subject))
        .unwrap_or_else(|| panic!("{subject} fehlt in {list:#?}"))
        .clone()
}

async fn folder(engine: &Engine, name: &str) -> Folder {
    let folders = engine.clone().folders().await.unwrap();
    folders
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("{name} fehlt in {folders:#?}"))
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "benötigt laufende Testserver"]
async fn full_roundtrip() {
    let dir = std::env::temp_dir().join(format!("mailclient-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let storage = Storage::open(&dir.join("mail.db")).unwrap();
    let (engine, events) = Engine::new(storage, tokio::runtime::Handle::current());

    // Einrichtung: falsches Passwort wird erkannt und nichts gespeichert.
    let wrong = engine
        .clone()
        .save_account(account(), "falsch".into(), String::new())
        .await;
    assert!(matches!(wrong, Err(Error::Auth(_))), "{wrong:?}");
    assert!(engine.accounts().await.unwrap().is_empty());
    engine
        .clone()
        .save_account(account(), "geheim".into(), String::new())
        .await
        .unwrap();
    synced(&events).await;
    let saved = engine.accounts().await.unwrap().remove(0);

    // Erster Abgleich
    assert_eq!(folder(&engine, "Entwürfe").await.role, FolderRole::Drafts);
    let inbox = folder(&engine, "INBOX").await;
    let threads = list(&engine, inbox.id).await;
    assert_eq!(by_subject(&threads, "Wanderung").count, 3);
    assert!(threads.iter().all(|t| t.subject != "Alt"), "Sync-Zeitraum");
    let big = by_subject(&threads, "Fotos");
    let details = engine
        .clone()
        .thread_details(big.id, inbox.id)
        .await
        .unwrap();
    assert!(details[0].truncated && details[0].text.contains("Bilder im Anhang"));
    assert_eq!(details[0].attachments[0].name, "berge.bin");
    let photos_id = details[0].summary.id;
    engine.clone().load_full(photos_id, false).await.unwrap();
    let details = engine
        .clone()
        .thread_details(big.id, inbox.id)
        .await
        .unwrap();
    let size = details[0].attachments[0].size as usize;
    assert!(!details[0].truncated && size > 512 * 1024);
    let file = engine
        .clone()
        .attachment(photos_id, 0, "berge.bin".into())
        .await
        .unwrap();
    assert_eq!(file.data.len(), size);
    let hits = engine
        .clone()
        .threads(
            ListSource::Search {
                account_id: saved.id,
                folder_id: inbox.id,
                query: "rucks".into(),
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);

    // Lesen, markieren, archivieren (legt den Ordner auf dem Server an)
    let news = by_subject(&threads, "Newsletter");
    for (flag, value) in [(Flag::Seen, true), (Flag::Flagged, true)] {
        let task = engine.clone().set_flag(vec![news.reference()], flag, value);
        task.await.unwrap();
    }
    engine
        .clone()
        .move_threads(vec![news.reference()], MoveTarget::Archive)
        .await
        .unwrap();
    pushed(&engine, saved.id).await;
    let mut server = ImapClient::connect(&saved.imap, &Credential::Password("geheim".into()))
        .await
        .unwrap();
    assert_eq!(server.select("Archiv").await.unwrap().exists, 1);
    let uids: Vec<u32> = server.search(None).await.unwrap().into_iter().collect();
    let (_, flags) = server.fetch_flags(&uids, None).await.unwrap()[0];
    assert!(flags.seen && flags.flagged, "{flags:?}");

    // Antworten: Kopie unter „Gesendet“, Original als beantwortet markiert
    let trip = by_subject(&threads, "Wanderung");
    let details = engine
        .clone()
        .thread_details(trip.id, inbox.id)
        .await
        .unwrap();
    let last = details.last().unwrap();
    let packing_list = OutgoingAttachment {
        name: "Packliste für alle.txt".into(),
        mime: "text/plain".into(),
        data: "Rucksack\nWasser\n".into(),
    };
    let mut references = last.references.clone();
    references.extend(last.message_id.clone());
    engine
        .clone()
        .send(
            saved.id,
            OutgoingMessage {
                to: "max@example.org".into(),
                subject: "Re: Wanderung".into(),
                body: "Bin dabei – schöne Grüße".into(),
                in_reply_to: last.message_id.clone(),
                references,
                answers: Some(last.summary.id),
                attachments: vec![packing_list.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    pushed(&engine, saved.id).await;
    let sent = folder(&engine, "Gesendet").await;
    let copy = by_subject(&list(&engine, sent.id).await, "Wanderung");
    assert_eq!(copy.id, trip.id, "Antwort gehört zur Konversation");
    assert_eq!(copy.participants, "An: max@example.org");
    let details = engine
        .clone()
        .thread_details(trip.id, inbox.id)
        .await
        .unwrap();
    assert_eq!(details.len(), 4);
    assert!(details[2].summary.flags.answered);
    let sent_id = details.last().unwrap().summary.id;
    assert_eq!(
        engine.clone().attachments(sent_id).await.unwrap(),
        std::slice::from_ref(&packing_list)
    );

    // Entwurf ablegen, weiterschreiben, erneut ablegen: es bleibt bei einem
    let drafts = folder(&engine, "Entwürfe").await;
    let mail = OutgoingMessage {
        subject: "Halbfertig".into(),
        body: "Hallo".into(),
        bcc: "tom@example.org".into(),
        attachments: vec![packing_list],
        ..Default::default()
    };
    engine
        .clone()
        .save_draft(saved.id, mail.clone())
        .await
        .unwrap();
    for body in ["Hallo", "Hallo Tom"] {
        pushed(&engine, saved.id).await;
        let stored = list(&engine, drafts.id).await;
        assert_eq!(stored.len(), 1, "{stored:#?}");
        let detail = engine
            .clone()
            .thread_details(stored[0].id, drafts.id)
            .await
            .unwrap()
            .remove(0);
        let mut draft = engine.clone().draft(detail.summary.id).await.unwrap();
        assert_eq!(draft.body.trim_end(), body);
        assert_eq!(draft.bcc, mail.bcc);
        assert_eq!(draft.attachments, mail.attachments);
        draft.body = "Hallo Tom".into();
        engine.clone().save_draft(saved.id, draft).await.unwrap();
    }
    pushed(&engine, saved.id).await;

    // Neue Mail: der Server meldet sie von selbst (IDLE), ohne Abgleich
    while events.try_recv().is_ok() {}
    let raw = b"From: Tom <tom@example.org>\r\nTo: eva@example.org\r\nSubject: Eilig\r\n\
        Message-ID: <eilig@example.org>\r\n\r\nBitte melden\r\n";
    server.append("Archiv", raw, false).await.unwrap();
    server.select("Archiv").await.unwrap();
    let newest = server
        .search(None)
        .await
        .unwrap()
        .into_iter()
        .max()
        .unwrap();
    server
        .store_flag(&[newest], Flag::Seen, false)
        .await
        .unwrap();
    server.move_to(&[newest], "INBOX").await.unwrap();
    let arrival = async {
        loop {
            if let Event::NewMail(mails) = events.recv().await.unwrap() {
                return mails;
            }
        }
    };
    let mails = tokio::time::timeout(Duration::from_secs(5), arrival)
        .await
        .expect("keine Benachrichtigung per IDLE");
    assert_eq!(mails.len(), 1);
    assert_eq!(
        (mails[0].from.as_str(), mails[0].subject.as_str()),
        ("Tom", "Eilig")
    );

    // Änderungen eines anderen Clients kommen an
    server.select("INBOX").await.unwrap();
    let before = list(&engine, inbox.id).await;
    let uid = |subject: &'static str| {
        let engine = engine.clone();
        async move {
            let task = engine.0.storage.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT uid FROM messages WHERE subject = ?1",
                    [subject],
                    |r| r.get::<_, u32>(0),
                )?)
            });
            task.await.unwrap()
        }
    };
    let (photos, invoice) = (uid("Fotos").await, uid("Rechnung").await);
    server
        .store_flag(&[photos], Flag::Flagged, true)
        .await
        .unwrap();
    server.expunge(&[invoice]).await.unwrap();
    engine.sync_all();
    synced(&events).await;
    let after = list(&engine, inbox.id).await;
    assert!(by_subject(&after, "Fotos").flagged);
    assert_eq!(after.len(), before.len() - 1);

    // Sync-Zeitraum erweitern und wieder verkürzen
    for (sync_period, prune_old, expected) in [
        (SyncPeriod::All, true, true),
        (SyncPeriod::Week, false, true),
        (SyncPeriod::Week, true, false),
    ] {
        engine
            .clone()
            .update_account(Account {
                sync_period,
                prune_old,
                ..saved.clone()
            })
            .await
            .unwrap();
        synced(&events).await;
        let found = list(&engine, inbox.id)
            .await
            .iter()
            .any(|t| t.subject == "Alt");
        assert_eq!(found, expected, "{sync_period:?}, {prune_old}");
    }

    // Papierkorb, dann endgültig löschen
    let photos = by_subject(&list(&engine, inbox.id).await, "Fotos");
    engine
        .clone()
        .move_threads(vec![photos.reference()], MoveTarget::Trash)
        .await
        .unwrap();
    pushed(&engine, saved.id).await;
    let trash = folder(&engine, "Papierkorb").await;
    let trashed = list(&engine, trash.id).await.remove(0);
    assert_eq!(trashed.id, photos.id);
    engine
        .clone()
        .delete_permanently(vec![trashed.reference()])
        .await
        .unwrap();
    pushed(&engine, saved.id).await;
    assert_eq!(server.select("Papierkorb").await.unwrap().exists, 0);

    // Löschen eines Suchtreffers wirkt in allen Ordnern
    let search = ListSource::Search {
        account_id: saved.id,
        folder_id: inbox.id,
        query: "eilig".into(),
    };
    let hits = engine.clone().threads(search.clone(), 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    engine
        .clone()
        .move_threads(vec![hits[0].reference()], MoveTarget::Trash)
        .await
        .unwrap();
    assert!(engine.clone().threads(search, 10).await.unwrap().is_empty());
    pushed(&engine, saved.id).await;
    assert_eq!(server.select("Papierkorb").await.unwrap().exists, 1);

    // Konto entfernen räumt Datenbank und Schlüsselbund auf
    let key = saved.secret_key.clone();
    engine.clone().remove_account(saved).await.unwrap();
    assert!(engine.clone().folders().await.unwrap().is_empty());
    let secret = engine.0.secrets.find(&key, Service::Imap).await.unwrap();
    assert_eq!(secret, None);
    std::fs::remove_dir_all(&dir).unwrap();
}
