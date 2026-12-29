//! Schema tests against a real SQLite file: migrations, pragmas, cascades.

use manualhive_core::DocType;
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::pages::{self, Code, PageInput};
use manualhive_db::rusqlite::Connection;
use manualhive_db::spaces::DEFAULT_SPACE_ID as HOME;
use manualhive_db::{Database, DbError, migrate};

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn device(conn: &Connection, name: &str) -> i64 {
    devices::create(
        conn,
        HOME,
        &DeviceInput {
            name: name.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

fn document(conn: &Connection, c: char) -> i64 {
    documents::insert_or_get(
        conn,
        &NewDocument {
            space_id: HOME,
            sha256: c.to_string().repeat(64),
            size: 1,
            mime: "application/pdf".into(),
            original_filename: format!("{c}.pdf"),
            title: None,
            doc_type: DocType::Manual,
            provenance: Provenance::default(),
        },
    )
    .unwrap()
    .0
    .id
}

#[test]
fn migrations_apply_on_empty_db_and_are_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("manualhive.db");

    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert_eq!(
        migrate::current_version(&conn).unwrap(),
        migrate::latest_version()
    );
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, migrate::latest_version());
    let expected = [
        "ai_answers",
        "ai_cheat_functions",
        "ai_chunks",
        "ai_document_texts",
        "ai_extractions",
        "ai_figure_scans",
        "ai_figures",
        "ai_import_suggestions",
        "ai_jobs",
        "ai_page_skips",
        "ai_page_texts",
        "ai_providers",
        "ai_usage",
        "ai_usage_carry",
        "ai_vectors",
        "annotations",
        "api_tokens",
        "brand_aliases",
        "brands",
        "cheat_sheet_edits",
        "code_cards",
        "codes",
        "consumables",
        "device_attachments",
        "device_documents",
        "device_log",
        "devices",
        "document_links",
        "document_paperless",
        "documents",
        "favorites",
        "house_essentials",
        "import_sources",
        "jobs",
        "labels",
        "locations",
        "maintenance_decisions",
        "maintenance_tasks",
        "nameplate_drafts",
        "notes",
        "notify_channels",
        "notify_deliveries",
        "notify_subscriptions",
        "oidc_identities",
        "outbound_requests",
        "pages",
        "pages_cleaning",
        "passkeys",
        "pinned_pages",
        "recall_matches",
        "recall_reports",
        "recalls",
        "recents",
        "schema_migrations",
        "search_queue",
        "sessions",
        "settings",
        "share_link_views",
        "share_links",
        "source_checks",
        "space_members",
        "spaces",
        "sqlite_sequence",
        "synonym_groups",
        "toc_entries",
        "users",
    ];
    assert_eq!(tables(&conn), expected);
    assert_eq!(count(&conn, "SELECT count(*) FROM spaces"), 1);
    let dev = device(&conn, "Kettle");
    drop(conn);

    // Re-open: nothing applied again, data and the single default space kept.
    let db = Database::open(&path).unwrap();
    let mut conn = db.connect().unwrap();
    assert!(migrate::run(&mut conn).unwrap().is_empty());
    assert_eq!(
        count(&conn, "SELECT count(*) FROM schema_migrations"),
        migrate::latest_version()
    );
    assert_eq!(count(&conn, "SELECT count(*) FROM spaces"), 1);
    assert_eq!(devices::get(&conn, dev).unwrap().name, "Kettle");
    assert_eq!(tables(&conn), expected);

    // No integrity or FK problems in the fresh schema.
    let ok: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    assert_eq!(
        count(&conn, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
}

#[test]
fn connections_use_wal_and_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    assert_eq!(db.path(), dir.path().join("manualhive.db"));
    let conn = db.connect().unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(count(&conn, "PRAGMA foreign_keys"), 1);
    // FK enforcement: a device in a missing space is rejected by SQLite itself.
    let err = conn
        .execute("INSERT INTO devices (space_id, name) VALUES (999, 'x')", [])
        .unwrap_err();
    assert!(err.to_string().contains("FOREIGN KEY"), "{err}");
}

#[test]
fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    db.connect()
        .unwrap()
        .execute(
            "INSERT INTO schema_migrations (version, name) VALUES (9999, 'from the future')",
            [],
        )
        .unwrap();
    match Database::open_in_dir(dir.path()) {
        Err(DbError::SchemaTooNew { found, supported }) => {
            assert_eq!(found, 9999);
            assert_eq!(supported, migrate::latest_version());
        }
        other => panic!("expected SchemaTooNew, got {other:?}"),
    }
}

#[test]
fn concurrent_open_migrates_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manualhive.db");
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            std::thread::spawn(move || Database::open(path).map(|_| ()))
        })
        .collect();
    for h in handles {
        h.join().unwrap().unwrap();
    }
    let conn = manualhive_db::connect(&path).unwrap();
    assert_eq!(
        count(&conn, "SELECT count(*) FROM schema_migrations"),
        migrate::latest_version()
    );
    assert_eq!(count(&conn, "SELECT count(*) FROM spaces"), 1);
}

#[test]
fn deleting_a_device_keeps_documents_linked_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Database::open_in_dir(dir.path())
        .unwrap()
        .connect()
        .unwrap();
    let washer = device(&conn, "Washer");
    let dryer = device(&conn, "Dryer");
    let shared = document(&conn, 'a');
    let only_washer = document(&conn, 'b');
    documents::link(&conn, washer, shared).unwrap();
    documents::link(&conn, dryer, shared).unwrap();
    documents::link(&conn, washer, only_washer).unwrap();
    let page = pages::upsert(
        &conn,
        shared,
        &PageInput {
            page_no: 1,
            text: "E24".into(),
            ..Default::default()
        },
    )
    .unwrap();
    pages::set_codes(
        &conn,
        page,
        &[Code {
            raw: "E24".into(),
            normalized: "E24".into(),
        }],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO pinned_pages (device_id, document_id, page_no, title) VALUES (?1, ?2, 1, 'Error codes')",
        (washer, shared),
    )
    .unwrap();
    let pin: i64 = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO notes (device_id, body) VALUES (?1, 'Filter is under the kick plate')",
        [washer],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO labels (id, space_id, device_id) VALUES ('7K2Q', 1, ?1)",
        [washer],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO labels (id, space_id, pinned_page_id) VALUES ('7K2R', 1, ?1)",
        [pin],
    )
    .unwrap();

    devices::delete(&conn, washer).unwrap();

    // Documents survive; the shared one stays linked to the dryer, the other
    // falls back to the Inbox. Their pages and codes are untouched.
    assert_eq!(documents::get(&conn, shared).unwrap().id, shared);
    assert_eq!(documents::get(&conn, only_washer).unwrap().id, only_washer);
    let still: Vec<i64> = documents::devices_of(&conn, shared)
        .unwrap()
        .iter()
        .map(|d| d.id)
        .collect();
    assert_eq!(still, vec![dryer]);
    let inbox: Vec<i64> = documents::inbox_page(&conn, HOME, 100, None)
        .unwrap()
        .iter()
        .map(|d| d.id)
        .collect();
    assert_eq!(inbox, vec![only_washer]);
    assert_eq!(pages::count(&conn, shared).unwrap(), 1);
    assert_eq!(pages::find_code(&conn, "E24").unwrap(), vec![(shared, 1)]);

    // Device-owned rows go; stickers stay but become unassigned.
    assert_eq!(count(&conn, "SELECT count(*) FROM pinned_pages"), 0);
    assert_eq!(count(&conn, "SELECT count(*) FROM notes"), 0);
    assert_eq!(count(&conn, "SELECT count(*) FROM labels"), 2);
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM labels WHERE device_id IS NULL AND pinned_page_id IS NULL"
        ),
        2
    );
}

#[test]
fn deleting_a_document_removes_its_derived_rows() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Database::open_in_dir(dir.path())
        .unwrap()
        .connect()
        .unwrap();
    let dev = device(&conn, "Oven");
    let doc = document(&conn, 'c');
    documents::link(&conn, dev, doc).unwrap();
    let p = pages::upsert(
        &conn,
        doc,
        &PageInput {
            page_no: 1,
            ..Default::default()
        },
    )
    .unwrap();
    pages::set_codes(
        &conn,
        p,
        &[Code {
            raw: "F-03".into(),
            normalized: "F03".into(),
        }],
    )
    .unwrap();
    pages::set_toc(
        &conn,
        doc,
        &[pages::TocInput {
            level: 0,
            title: "Intro".into(),
            page_no: Some(1),
        }],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO jobs (kind, document_id) VALUES ('extract', ?1)",
        [doc],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO house_essentials (space_id, title, document_id, page_no) VALUES (1, 'Fuse box', ?1, 1)",
        [doc],
    )
    .unwrap();

    documents::delete(&conn, doc).unwrap();

    for table in ["pages", "codes", "toc_entries", "device_documents", "jobs"] {
        assert_eq!(
            count(&conn, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
    assert!(devices::get(&conn, dev).is_ok());
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM house_essentials WHERE document_id IS NULL"
        ),
        1
    );
}

#[test]
fn users_sessions_and_per_user_rows() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Database::open_in_dir(dir.path())
        .unwrap()
        .connect()
        .unwrap();
    let dev = device(&conn, "Router");
    conn.execute(
        "INSERT INTO users (username, role, password_hash) VALUES ('anna', 'admin', '$argon2id$x')",
        [],
    )
    .unwrap();
    let user = conn.last_insert_rowid();
    // Usernames are case-insensitive unique.
    assert!(
        conn.execute(
            "INSERT INTO users (username, role) VALUES ('ANNA', 'reader')",
            []
        )
        .is_err()
    );
    assert!(
        conn.execute(
            "INSERT INTO users (username, role) VALUES ('bob', 'owner')",
            []
        )
        .is_err()
    );
    conn.execute(
        "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES ('h', ?1, 0)",
        [user],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO api_tokens (user_id, name, token_hash, prefix) VALUES (?1, 'ha', 'th', 'mh_ab')",
        [user],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO favorites (user_id, device_id) VALUES (?1, ?2)",
        (user, dev),
    )
    .unwrap();
    // Duplicate favorite and favorite without a target are rejected.
    assert!(
        conn.execute(
            "INSERT INTO favorites (user_id, device_id) VALUES (?1, ?2)",
            (user, dev)
        )
        .is_err()
    );
    assert!(
        conn.execute("INSERT INTO favorites (user_id) VALUES (?1)", [user])
            .is_err()
    );
    conn.execute(
        "INSERT INTO recents (user_id, device_id) VALUES (?1, ?2)",
        (user, dev),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO notes (device_id, body, author_id) VALUES (?1, 'n', ?2)",
        (dev, user),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO outbound_requests (feature, host, user_id) VALUES ('url_import', 'example.com', ?1)",
        [user],
    )
    .unwrap();
    // Invalid label ids (ambiguous chars I, L, O, U) are rejected.
    for bad in ["7K2O", "ABC", "1234567", "7k2q", "LLLL"] {
        assert!(
            conn.execute("INSERT INTO labels (id, space_id) VALUES (?1, 1)", [bad])
                .is_err(),
            "{bad}"
        );
    }

    conn.execute("DELETE FROM users WHERE id = ?1", [user])
        .unwrap();
    for table in ["sessions", "api_tokens", "favorites", "recents"] {
        assert_eq!(
            count(&conn, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
    assert_eq!(
        count(&conn, "SELECT count(*) FROM notes WHERE author_id IS NULL"),
        1
    );
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM outbound_requests WHERE user_id IS NULL"
        ),
        1
    );
}

#[test]
fn one_active_job_per_target() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Database::open_in_dir(dir.path())
        .unwrap()
        .connect()
        .unwrap();
    let doc = document(&conn, 'd');
    let insert = |page: Option<i64>| {
        conn.execute(
            "INSERT INTO jobs (kind, document_id, page_no) VALUES ('ocr', ?1, ?2)",
            (doc, page),
        )
    };
    insert(Some(1)).unwrap();
    insert(Some(2)).unwrap();
    assert!(insert(Some(1)).is_err());
    conn.execute("UPDATE jobs SET state = 'done' WHERE page_no = 1", [])
        .unwrap();
    insert(Some(1)).unwrap();
    insert(None).unwrap();
    assert!(insert(None).is_err());
}

#[test]
fn page_text_is_stored_clean_and_old_text_is_cleaned_by_migration_4() {
    let conn = manualhive_db::open_in_memory().unwrap();
    let doc = document(&conn, 'e');
    // New writes: hyphenation markers join the word halves.
    pages::upsert(
        &conn,
        doc,
        &PageInput {
            page_no: 1,
            text: "ordnungsge\u{2}\nmäßen Kupplungshe\u{2}bel".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let text: String = conn
        .query_row("SELECT text FROM pages WHERE page_no = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(text, "ordnungsgemäßen Kupplungshebel");

    // Text stored before (written raw here) is cleaned by the migration and
    // queued for the search index.
    conn.execute(
        "INSERT INTO pages (document_id, page_no, text, words) VALUES (?1, 2, ?2, ?3)",
        (
            doc,
            "Brems\u{AD}\nflüssig\u{2}\r\nkeit",
            r#"[{"t":"ordnungsge\u0002","x":0,"y":0,"w":0,"h":0}]"#,
        ),
    )
    .unwrap();
    conn.execute("DELETE FROM search_queue", []).unwrap();
    conn.execute_batch(migrate::MIGRATIONS[3].sql).unwrap();
    let (text, words): (String, String) = conn
        .query_row("SELECT text, words FROM pages WHERE page_no = 2", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(text, "Bremsflüssigkeit");
    assert!(words.contains(r#""t":"ordnungsge""#), "{words}");
    assert_eq!(
        count(&conn, "SELECT count(*) FROM search_queue WHERE page_no = 2"),
        1
    );

    // Rules SQL cannot apply (FrameMaker slugs, other controls): the Rust
    // pass at open, once per rules version.
    let mut conn = conn;
    conn.execute(
        "INSERT INTO pages (document_id, page_no, text, words) VALUES (?1, 3, ?2, '[]')",
        (
            doc,
            "UB61G0G0.book Page 1 Tuesday, July 8, 2014 5:05 PM\nKupplungs\u{1}hebel",
        ),
    )
    .unwrap();
    conn.execute("DELETE FROM search_queue", []).unwrap();
    // Already done for this version: nothing happens.
    assert_eq!(pages::clean_stored(&mut conn).unwrap(), 0);
    conn.execute(
        "DELETE FROM settings WHERE key = ?1",
        [pages::TEXT_CLEAN_KEY],
    )
    .unwrap();
    assert_eq!(pages::clean_stored(&mut conn).unwrap(), 1);
    let text: String = conn
        .query_row("SELECT text FROM pages WHERE page_no = 3", [], |r| r.get(0))
        .unwrap();
    assert_eq!(text, "Kupplungshebel");
    assert_eq!(count(&conn, "SELECT count(*) FROM search_queue"), 1);
    assert_eq!(pages::clean_stored(&mut conn).unwrap(), 0);

    // Many pages: cleaned in batches, every one of them, the version
    // recorded once at the end.
    {
        let tx = conn.transaction().unwrap();
        for n in 10..1210 {
            tx.execute(
                "INSERT INTO pages (document_id, page_no, text, words) VALUES (?1, ?2, ?3, '[]')",
                (doc, n, "\u{F06C} Seite\u{E123}"),
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    conn.execute(
        "DELETE FROM settings WHERE key = ?1",
        [pages::TEXT_CLEAN_KEY],
    )
    .unwrap();
    assert_eq!(pages::clean_stored(&mut conn).unwrap(), 1200);
    assert_eq!(
        count(&conn, "SELECT count(*) FROM pages WHERE text = '• Seite'"),
        1200
    );
    assert_eq!(pages::clean_stored(&mut conn).unwrap(), 0);
}

/// Migration 7 rebuilds `code_cards` (row ordinal, extracted cards may lose
/// their page): existing cards keep their ids and data, the document-delete
/// trigger still detaches user cards, and the synonym seeds arrive.
#[test]
fn migration_7_keeps_code_cards() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    for m in &migrate::MIGRATIONS[..6] {
        conn.execute_batch(m.sql).unwrap();
    }
    // Plain SQL: the repository reads columns added by later migrations.
    conn.execute(
        "INSERT INTO devices (space_id, name) VALUES (?1, 'Dishwasher')",
        [HOME],
    )
    .unwrap();
    let dev = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO documents (space_id, sha256, size, mime, original_filename)
         VALUES (?1, ?2, 1, 'application/pdf', 'f.pdf')",
        (HOME, "f".repeat(64)),
    )
    .unwrap();
    let doc = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO code_cards (id, document_id, page_no, code, code_key, meaning, origin,
             source_key, status)
         VALUES (7, ?1, 2, 'E24', 'E24', 'Drain', 'extracted', 'E24', 'confirmed')",
        [doc],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO code_cards (id, device_id, document_id, page_no, code, code_key, origin,
             status, user_edited)
         VALUES (9, ?1, ?2, 1, 'Err 5', 'ERR5', 'user', 'confirmed', 1)",
        (dev, doc),
    )
    .unwrap();
    conn.execute_batch(migrate::MIGRATIONS[6].sql).unwrap();

    let row = |id: i64| -> (Option<i64>, Option<i64>, String, Option<i64>) {
        conn.query_row(
            "SELECT document_id, page_no, meaning, source_ord FROM code_cards WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    };
    assert_eq!(row(7), (Some(doc), Some(2), "Drain".into(), Some(0)));
    assert_eq!(row(9).3, None);
    // An extracted card may now be detached from its page…
    conn.execute("UPDATE code_cards SET page_no = NULL WHERE id = 7", [])
        .unwrap();
    // …and the same key may appear twice on a page with another ordinal.
    for ord in [0, 1] {
        conn.execute(
            "INSERT INTO code_cards (document_id, page_no, code, code_key, origin, source_key,
                 source_ord)
             VALUES (?1, 3, 'E2', 'E2', 'extracted', 'E2', ?2)",
            (doc, ord),
        )
        .unwrap();
    }
    assert!(
        conn.execute(
            "INSERT INTO code_cards (document_id, page_no, code, code_key, origin, source_key,
                 source_ord)
             VALUES (?1, 3, 'E2', 'E2', 'extracted', 'E2', 1)",
            [doc],
        )
        .is_err()
    );
    documents::delete(&conn, doc).unwrap();
    assert_eq!(row(9).0, None, "the user card keeps its text");
    assert_eq!(count(&conn, "SELECT count(*) FROM code_cards"), 1);
    assert!(
        count(
            &conn,
            "SELECT count(*) FROM synonym_groups WHERE builtin = 1"
        ) >= 5
    );
    assert_eq!(
        count(&conn, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
}

#[test]
fn migration_13_keeps_attachments_and_adds_nameplate_kind() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    for m in &migrate::MIGRATIONS[..12] {
        conn.execute_batch(m.sql).unwrap();
    }
    conn.execute(
        "INSERT INTO devices (space_id, name) VALUES (?1, 'Dishwasher')",
        [HOME],
    )
    .unwrap();
    let dev = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO device_attachments (id, device_id, kind, sha256, mime, filename, size)
         VALUES (5, ?1, 'receipt', ?2, 'image/jpeg', 'bon.jpg', 9)",
        (dev, "a".repeat(64)),
    )
    .unwrap();
    // Not allowed before 13.
    assert!(
        conn.execute(
            "INSERT INTO device_attachments (device_id, kind, sha256, mime, filename, size)
             VALUES (?1, 'nameplate', ?2, 'image/jpeg', 'p.jpg', 9)",
            (dev, "b".repeat(64)),
        )
        .is_err()
    );
    conn.execute_batch(migrate::MIGRATIONS[12].sql).unwrap();
    let kept: (i64, String, String) = conn
        .query_row(
            "SELECT device_id, kind, filename FROM device_attachments WHERE id = 5",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(kept, (dev, "receipt".into(), "bon.jpg".into()));
    conn.execute(
        "INSERT INTO device_attachments (device_id, kind, sha256, mime, filename, size)
         VALUES (?1, 'nameplate', ?2, 'image/jpeg', 'p.jpg', 9)",
        (dev, "b".repeat(64)),
    )
    .unwrap();
    // Cascades still work after the rebuild.
    conn.execute("DELETE FROM devices WHERE id = ?1", [dev])
        .unwrap();
    assert_eq!(count(&conn, "SELECT count(*) FROM device_attachments"), 0);
    // Several active nameplate jobs may exist (one per draft).
    for (id, c) in [(1, 'c'), (2, 'd')] {
        conn.execute(
            "INSERT INTO nameplate_drafts (id, space_id, sha256, size, filename)
             VALUES (?1, ?2, ?3, 1, 'p.jpg')",
            (id, HOME, c.to_string().repeat(64)),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO jobs (kind, nameplate_id) VALUES ('nameplate', ?1)",
            [id],
        )
        .unwrap();
    }
    assert!(
        conn.execute(
            "INSERT INTO jobs (kind, nameplate_id) VALUES ('nameplate', 1)",
            []
        )
        .is_err()
    );
}

/// Seeds a document of `doc_type`/`kind` with one page, a chunk with a
/// vector, AI page text and an Ask answer citing it (plain SQL: works at
/// any schema version from 27 on). Returns the document id.
fn ai_seeded(conn: &Connection, n: i64, doc_type: &str, kind: &str) -> i64 {
    conn.execute(
        "INSERT INTO documents (space_id, sha256, size, mime, original_filename, doc_type, kind,
             status)
         VALUES (?1, ?2, 1, 'application/pdf', 'f.pdf', ?3, ?4, 'ready')",
        (HOME, format!("{n:064x}"), doc_type, kind),
    )
    .unwrap();
    let doc = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO pages (document_id, page_no, text) VALUES (?1, 1, 'Total 129.00')",
        [doc],
    )
    .unwrap();
    let page = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO ai_chunks (page_id, document_id, page_no, seq, kind, text)
         VALUES (?1, ?2, 1, 0, 'page', 'Total 129.00')",
        (page, doc),
    )
    .unwrap();
    let chunk = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO ai_vectors (chunk_id, model, dims, scale, vec) VALUES (?1, 'm', 2, 1, x'0102')",
        [chunk],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ai_page_texts (page_id, document_id, page_no, lang, summary, model,
             prompt_version, generated_at)
         VALUES (?1, ?2, 1, 'en', 'A receipt', 'm', 1, 1)",
        (page, doc),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ai_answers (question, scope_kind, pages, verdict, sentences)
         VALUES ('q', 'everything', ?1, 'answered', '[{\"text\":\"It cost 129.00 [1]\"}]')",
        [format!("[{{\"document_id\":{doc},\"page_no\":1}}]")],
    )
    .unwrap();
    doc
}

/// `(chunks, vectors, AI page texts, answers with sentences)` of `doc`.
fn ai_rows(conn: &Connection, doc: i64) -> (i64, i64, i64, i64) {
    conn.query_row(
        "SELECT (SELECT count(*) FROM ai_chunks WHERE document_id = ?1),
                (SELECT count(*) FROM ai_vectors v JOIN ai_chunks c ON c.id = v.chunk_id
                  WHERE c.document_id = ?1),
                (SELECT count(*) FROM ai_page_texts WHERE document_id = ?1),
                (SELECT count(*) FROM ai_answers a WHERE a.sentences <> '[]'
                  AND EXISTS (SELECT 1 FROM json_each(a.pages) j
                              WHERE json_extract(j.value, '$.document_id') = ?1))",
        [doc],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .unwrap()
}

/// Migration 28 deletes the AI data of receipts, warranty papers and
/// links, and from then on a document loses it the moment it becomes one;
/// the trigger's condition is exactly `ai_text::AI_READABLE` negated.
#[test]
fn migration_28_deletes_ai_data_ai_may_never_read() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    for m in &migrate::MIGRATIONS[..27] {
        conn.execute_batch(m.sql).unwrap();
    }
    let manual = ai_seeded(&conn, 1, "manual", "file");
    let receipt = ai_seeded(&conn, 2, "receipt", "file");
    let warranty = ai_seeded(&conn, 3, "warranty", "file");
    let link = ai_seeded(&conn, 4, "web_manual", "link");
    conn.execute_batch(migrate::MIGRATIONS[27].sql).unwrap();
    assert_eq!(ai_rows(&conn, manual), (1, 1, 1, 1));
    for doc in [receipt, warranty, link] {
        assert_eq!(ai_rows(&conn, doc), (0, 0, 0, 0), "document {doc}");
    }
    // The answers stay (the daily cap counts them), without sentences.
    assert_eq!(count(&conn, "SELECT count(*) FROM ai_answers"), 4);
    // The changed AI text is queued for the search index.
    assert!(
        count(
            &conn,
            &format!("SELECT count(*) FROM search_queue WHERE document_id = {receipt}")
        ) > 0
    );

    // Retyping a manual to a receipt deletes its AI data at once.
    conn.execute(
        "UPDATE documents SET doc_type = 'receipt' WHERE id = ?1",
        [manual],
    )
    .unwrap();
    assert_eq!(ai_rows(&conn, manual), (0, 0, 0, 0));

    // For every type and kind: the trigger fires exactly when the document
    // is not AI_READABLE.
    let mut n = 100;
    for kind in ["file", "link"] {
        for t in DocType::ALL {
            n += 1;
            let doc = ai_seeded(&conn, n, "other", "file");
            conn.execute(
                "UPDATE documents SET doc_type = ?2, kind = ?3 WHERE id = ?1",
                (doc, t.as_str(), kind),
            )
            .unwrap();
            let readable = manualhive_db::ai_text::readable(&conn, doc).unwrap();
            let kept = ai_rows(&conn, doc) == (1, 1, 1, 1);
            assert_eq!(kept, readable, "{kind} {}", t.as_str());
            assert_eq!(
                readable,
                kind == "file"
                    && !manualhive_db::ai_text::NEVER_READ_DOC_TYPES.contains(&t.as_str()),
                "{kind} {}",
                t.as_str()
            );
        }
    }
}

/// Migration 29 keeps late writes out. A model answer that
/// arrives after its document became a receipt, a warranty paper or a link
/// stores nothing, whatever table it goes to; for every type and kind the
/// guard ignores the insert exactly when the document is not AI_READABLE.
#[test]
fn migration_29_ignores_ai_data_of_documents_ai_may_never_read() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    for m in migrate::MIGRATIONS {
        conn.execute_batch(m.sql).unwrap();
    }
    conn.execute(
        "INSERT INTO devices (space_id, name) VALUES (?1, 'Dishwasher')",
        [HOME],
    )
    .unwrap();
    let device = conn.last_insert_rowid();
    let mut n = 0;
    for kind in ["file", "link"] {
        for t in DocType::ALL {
            n += 1;
            conn.execute(
                "INSERT INTO documents (space_id, sha256, size, mime, original_filename, doc_type,
                     kind, status)
                 VALUES (?1, ?2, 1, 'application/pdf', 'f.pdf', ?3, ?4, 'ready')",
                (HOME, format!("{n:064x}"), t.as_str(), kind),
            )
            .unwrap();
            let doc = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO pages (document_id, page_no, text) VALUES (?1, 1, 'Total 129.00')",
                [doc],
            )
            .unwrap();
            let page = conn.last_insert_rowid();
            let inserts = [
                "INSERT INTO ai_chunks (page_id, document_id, page_no, seq, kind, text)
                 VALUES (?1, ?2, 1, 0, 'page', 'Total')",
                "INSERT INTO ai_page_texts (page_id, document_id, page_no, lang, summary, model,
                     prompt_version, generated_at)
                 VALUES (?1, ?2, 1, 'en', 'A summary', 'm', 1, 1)",
                "INSERT INTO ai_document_texts (document_id, lang, model, prompt_version,
                     generated_at)
                 SELECT ?2, 'en', 'm', 1, 1 WHERE ?1 IS NOT NULL",
                "INSERT INTO ai_page_skips (page_id, document_id, reason)
                 VALUES (?1, ?2, 'failed')",
                "INSERT INTO ai_figures (page_id, document_id, page_no, ord, kind, x0, y0, x1, y1)
                 VALUES (?1, ?2, 1, 0, 'image', 0, 0, 1, 1)",
                "INSERT INTO ai_figure_scans (page_id, document_id, figures) VALUES (?1, ?2, 1)",
                "INSERT INTO ai_import_suggestions (document_id, source_hash, model_id,
                     prompt_version, generated_at)
                 SELECT ?2, 'h', 'm', 1, 1 WHERE ?1 IS NOT NULL",
                "INSERT INTO ai_extractions (document_id, page_no, kind, key, fields, quote,
                     model_id, prompt_version, generated_at)
                 SELECT ?2, 1, 'code', 'E1', '{}', 'E1', 'm', 1, 1 WHERE ?1 IS NOT NULL",
            ];
            let readable = manualhive_db::ai_text::readable(&conn, doc).unwrap();
            for sql in inserts {
                let stored = conn.execute(sql, (page, doc)).unwrap();
                assert_eq!(stored == 1, readable, "{kind} {}: {sql}", t.as_str());
            }
            let stored = conn
                .execute(
                    "INSERT INTO ai_cheat_functions (device_id, document_id, page_no, ord, name,
                         description, quote, model_id, prompt_version, generated_at)
                     VALUES (?1, ?2, 1, 0, 'Eco', 'Saves water', 'Eco', 'm', 1, 1)",
                    (device, doc),
                )
                .unwrap();
            assert_eq!(stored == 1, readable, "{kind} {}: cheat", t.as_str());
            assert_eq!(
                readable,
                kind == "file"
                    && !manualhive_db::ai_text::NEVER_READ_DOC_TYPES.contains(&t.as_str()),
            );
        }
    }
}

/// A database from before spaces (schema 31, one space) gets per-space
/// membership: every user is a member of the space with today's role, a
/// new user joins the first space, and nothing in one space can point
/// into another.
#[test]
fn a_slice_a_database_gets_space_membership() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before-spaces.db");
    {
        let mut conn = manualhive_db::connect(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version INTEGER PRIMARY KEY, name TEXT NOT NULL,
                 applied_at INTEGER NOT NULL DEFAULT 0)",
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        for m in migrate::MIGRATIONS.iter().take_while(|m| m.version <= 31) {
            tx.execute_batch(m.sql).unwrap();
            if let Some(post) = m.post {
                post(&tx).unwrap();
            }
            tx.execute(
                "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
                (m.version, m.name),
            )
            .unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(migrate::current_version(&conn).unwrap(), 31);
        for (name, role) in [("anna", "admin"), ("ed", "editor"), ("rita", "reader")] {
            conn.execute(
                "INSERT INTO users (username, password_hash, role) VALUES (?1, 'x', ?2)",
                (name, role),
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO devices (space_id, name) VALUES (?1, 'Boiler')",
            [HOME],
        )
        .unwrap();
    }
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert_eq!(
        migrate::current_version(&conn).unwrap(),
        migrate::latest_version()
    );
    let members = |conn: &Connection| -> Vec<(i64, String, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT m.space_id, u.username, m.role FROM space_members m
                 JOIN users u ON u.id = m.user_id ORDER BY m.space_id, u.username",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        members(&conn),
        vec![
            (HOME, "anna".into(), "editor".into()),
            (HOME, "ed".into(), "editor".into()),
            // A membership follows the user's role (0033): `editor` is
            // capped by it, so rita still only reads.
            (HOME, "rita".into(), "editor".into()),
        ]
    );
    // Everyone keeps today's view: the one space, with their role.
    let user = |name: &str| -> i64 {
        conn.query_row("SELECT id FROM users WHERE username = ?1", [name], |r| {
            r.get(0)
        })
        .unwrap()
    };
    let grants = manualhive_db::spaces::grants(&conn, user("rita")).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].space_id, HOME);
    assert_eq!(grants[0].role, manualhive_core::Role::Reader);

    // A second space: nobody but admins sees it until they are members.
    let flat = manualhive_db::spaces::create(&conn, "Holiday flat").unwrap();
    assert!(
        manualhive_db::spaces::grants(&conn, user("ed"))
            .unwrap()
            .iter()
            .all(|g| g.space_id == HOME)
    );
    assert_eq!(
        manualhive_db::spaces::grants(&conn, user("anna"))
            .unwrap()
            .len(),
        2
    );
    // A new user joins the first space only, with their role.
    manualhive_db::users::create(&conn, "newbie", None, "x", manualhive_core::Role::Editor)
        .unwrap();
    let newbie = manualhive_db::spaces::memberships(&conn, user("newbie")).unwrap();
    assert_eq!(newbie.len(), 1);
    assert_eq!(newbie[0].space_id, HOME);

    // Nothing points across spaces.
    let hall = manualhive_db::locations::create(&conn, flat.id, None, "Hall").unwrap();
    assert!(
        devices::create(
            &conn,
            HOME,
            &DeviceInput {
                name: "Kettle".into(),
                location_id: Some(hall.id),
                ..Default::default()
            },
        )
        .is_err()
    );
    assert!(manualhive_db::locations::create(&conn, HOME, Some(hall.id), "Attic").is_err());
    // The database itself refuses it, whatever the write path.
    let err = conn
        .execute(
            "INSERT INTO devices (space_id, name, location_id) VALUES (?1, 'Kettle', ?2)",
            (HOME, hall.id),
        )
        .unwrap_err();
    assert!(err.to_string().contains("cross-space"), "{err}");
}

/// Builds a database at schema `version` (migrations applied by hand, as
/// an older build would have).
fn database_at(path: &std::path::Path, version: i64) -> Connection {
    let mut conn = manualhive_db::connect(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_migrations (
             version INTEGER PRIMARY KEY, name TEXT NOT NULL,
             applied_at INTEGER NOT NULL DEFAULT 0)",
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    for m in migrate::MIGRATIONS
        .iter()
        .take_while(|m| m.version <= version)
    {
        tx.execute_batch(m.sql).unwrap();
        if let Some(post) = m.post {
            post(&tx).unwrap();
        }
        tx.execute(
            "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
            (m.version, m.name),
        )
        .unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(migrate::current_version(&conn).unwrap(), version);
    conn
}

/// A database written by 0032 (memberships copied the role)
/// is upgraded so a promoted reader can write; a reader membership an
/// admin gave an editor stays; new users join as members who follow their
/// role; and the same link URL can be saved once per space.
#[test]
fn a_space_members_database_follows_roles_and_links_per_space() {
    use manualhive_core::Role;
    use manualhive_db::spaces;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p46.db");
    let (pete, ed, flat) = {
        let conn = database_at(&path, 32);
        let flat: i64 = conn
            .query_row(
                "INSERT INTO spaces (name, slug) VALUES ('Flat', 'flat') RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let id = |name: &str, role: &str| -> i64 {
            conn.query_row(
                "INSERT INTO users (username, password_hash, role) VALUES (?1, 'x', ?2)
                 RETURNING id",
                (name, role),
                |r| r.get(0),
            )
            .unwrap()
        };
        let pete = id("pete", "reader");
        let ed = id("ed", "editor");
        // 0032's trigger copied the roles into Home; the admin made ed a
        // reader of the flat.
        conn.execute(
            "INSERT INTO space_members (space_id, user_id, role) VALUES (?1, ?2, 'reader')",
            (flat, ed),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO documents (space_id, sha256, size, mime, original_filename, kind)
             VALUES (?1, ?2, 0, 'text/uri-list', 'a.url', 'link')",
            (HOME, "a".repeat(64)),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO document_links (document_id, url) VALUES (last_insert_rowid(), ?1)",
            ["https://example.com/manual"],
        )
        .unwrap();
        (pete, ed, flat)
    };
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    let role_in = |user: i64, space: i64| -> Option<Role> {
        spaces::grants(&conn, user)
            .unwrap()
            .into_iter()
            .find(|g| g.space_id == space)
            .map(|g| g.role)
    };
    let stored = |user: i64, space: i64| -> String {
        conn.query_row(
            "SELECT role FROM space_members WHERE user_id = ?1 AND space_id = ?2",
            (user, space),
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(stored(pete, HOME), "editor");
    assert_eq!(role_in(pete, HOME), Some(Role::Reader));
    assert_eq!(stored(ed, flat), "reader");
    assert_eq!(role_in(ed, flat), Some(Role::Reader));
    assert_eq!(role_in(ed, HOME), Some(Role::Editor));
    // Promoted: pete edits Home; demoted again: reads.
    let promote = |id: i64, role: Role| {
        manualhive_db::users::update(
            &conn,
            id,
            &manualhive_db::users::UserUpdate {
                role: Some(role),
                ..Default::default()
            },
        )
        .unwrap();
    };
    promote(pete, Role::Editor);
    assert_eq!(role_in(pete, HOME), Some(Role::Editor));
    promote(pete, Role::Reader);
    assert_eq!(role_in(pete, HOME), Some(Role::Reader));
    // A new reader joins the first space as a member who follows the role.
    let newbie = manualhive_db::users::create(&conn, "newbie", None, "x", Role::Reader).unwrap();
    assert_eq!(stored(newbie.id, HOME), "editor");
    assert_eq!(role_in(newbie.id, HOME), Some(Role::Reader));
    promote(newbie.id, Role::Editor);
    assert_eq!(role_in(newbie.id, HOME), Some(Role::Editor));
    // The link kept its row; the same URL can now be saved in the flat.
    let new = |space: i64| manualhive_db::links::NewLink {
        space_id: space,
        url: "https://example.com/manual".into(),
        title: None,
        notes: String::new(),
        timestamps: Vec::new(),
        doc_type: None,
    };
    let (home_link, created) = manualhive_db::links::create(&conn, &new(HOME)).unwrap();
    assert!(!created, "the Home link is found again");
    let (flat_link, created) = manualhive_db::links::create(&conn, &new(flat)).unwrap();
    assert!(created, "a separate link in the flat");
    assert_ne!(home_link.id, flat_link.id);
    assert_eq!(flat_link.space_id, flat);
}

/// A database with share links (schema 35) is upgraded; its
/// links stay share links without a note, and technician passes can be
/// stored next to them.
#[test]
fn share_links_from_0035_become_share_links_and_passes_can_be_added() {
    use manualhive_db::share_links::{self, Kind, NewShareLink, Target};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p47.db");
    let dev = {
        let conn = database_at(&path, 35);
        let dev = device(&conn, "Dishwasher");
        conn.execute(
            "INSERT INTO share_links (space_id, scope, device_id, token_hash, recipient,
                 include_files, created_at, expires_at)
             VALUES (?1, 'device', ?2, ?3, 'Anna', 1, 1000, 2000)",
            (HOME, dev, "a".repeat(64)),
        )
        .unwrap();
        dev
    };
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    let old = share_links::by_hash(&conn, &"a".repeat(64))
        .unwrap()
        .unwrap();
    assert_eq!(old.kind, Kind::Share);
    assert_eq!(old.note, None);
    assert!(old.include_files);
    let h = "b".repeat(64);
    let pass = share_links::create(
        &conn,
        &NewShareLink {
            space_id: HOME,
            target: Target::Device(dev),
            kind: Kind::Technician,
            note: Some("Fault after the power cut"),
            token_hash: &h,
            recipient: "Repair service",
            include_files: false,
            allow_download: false,
            created_by: None,
            created_at: 1000,
            expires_at: 1000 + 7 * 86_400_000,
        },
    )
    .unwrap();
    assert!(pass.is_technician());
    assert_eq!(
        share_links::list_for(&conn, Target::Device(dev))
            .unwrap()
            .len(),
        2
    );
}

/// A database from schema 36 with documents, pages and page
/// notes is upgraded: nothing changes, annotations can be added, and a
/// re-processed page re-anchors them.
#[test]
fn a_p4_8_database_gains_annotations() {
    use manualhive_db::annotations::{self, Kind, NewAnnotation};
    use manualhive_db::pages::WordBox;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p48.db");
    let words = |text: &str| -> Vec<WordBox> {
        text.split(' ')
            .enumerate()
            .map(|(i, t)| WordBox {
                text: t.into(),
                x: 0.1 * i as f32,
                y: 0.2,
                w: 0.08,
                h: 0.02,
            })
            .collect()
    };
    let doc = {
        let conn = database_at(&path, 36);
        conn.execute(
            "INSERT INTO documents (space_id, sha256, size, mime, original_filename, page_count)
             VALUES (?1, ?2, 1, 'application/pdf', 'm.pdf', 2)",
            (HOME, "e".repeat(64)),
        )
        .unwrap();
        let doc = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO pages (document_id, page_no, text, words) VALUES (?1, 1, ?2, ?3)",
            (
                doc,
                "Descale every month",
                serde_json::to_string(&words("Descale every month")).unwrap(),
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO notes (document_id, page_no, body) VALUES (?1, 1, 'old note')",
            [doc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password_hash, role) VALUES ('anna', 'x', 'editor')",
            [],
        )
        .unwrap();
        doc
    };
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert_eq!(
        migrate::current_version(&conn).unwrap(),
        migrate::latest_version()
    );
    assert_eq!(count(&conn, "SELECT count(*) FROM annotations"), 0);
    assert_eq!(count(&conn, "SELECT count(*) FROM notes"), 1);
    let anna: i64 = conn
        .query_row("SELECT id FROM users WHERE username = 'anna'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let h = annotations::create(
        &conn,
        doc,
        &NewAnnotation {
            kind: Kind::Highlight,
            page_no: 1,
            from: Some(1),
            to: Some(3),
            quote: Some("every month".into()),
            x: None,
            y: None,
            body: String::new(),
            private: false,
        },
        anna,
    )
    .unwrap();
    assert_eq!(h.quote, "every month");
    // Re-processing the page re-anchors it.
    pages::upsert(
        &conn,
        doc,
        &PageInput {
            page_no: 1,
            text: "Please descale every month".into(),
            words: words("Please descale every month"),
            ..Default::default()
        },
    )
    .unwrap();
    let h = annotations::get(&conn, h.id).unwrap();
    assert!(!h.approximate);
    assert!((h.rects[0].x - 0.2).abs() < 1e-6, "{:?}", h.rects);
    assert_eq!(
        count(&conn, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
}

/// Every row of every table of `conn` (but FTS shadow tables and
/// `sqlite_sequence`), with the listed columns, as quoted SQL values.
fn snapshot(conn: &Connection) -> Vec<(String, Vec<String>, Vec<String>)> {
    let names: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                     AND name <> 'sqlite_sequence' AND sql NOT LIKE 'CREATE VIRTUAL%'
                     AND name NOT LIKE '%fts%' ORDER BY name",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    names
        .into_iter()
        .map(|table| {
            let cols: Vec<String> = {
                let mut stmt = conn
                    .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                    .unwrap();
                stmt.query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap()
            };
            let rows = rows_of(conn, &table, &cols);
            (table, cols, rows)
        })
        .collect()
}

fn rows_of(conn: &Connection, table: &str, cols: &[String]) -> Vec<String> {
    let expr = cols
        .iter()
        .map(|c| format!("quote(\"{c}\")"))
        .collect::<Vec<_>>()
        .join(" || '|' || ");
    let mut stmt = conn
        .prepare(&format!("SELECT {expr} FROM \"{table}\" ORDER BY 1"))
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A database as schema 31 left it,
/// with data in the main tables, upgrades to the current schema: integrity
/// and foreign keys check out, and every row of every table it had is still
/// there with the same values (0032–0039 add tables, columns and rows;
/// 0034 rebuilds `document_links` and 0039 `share_links` and
/// `annotations`, copying every row).
#[test]
fn a_schema_31_database_upgrades_with_data_intact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before-spaces-data.db");
    let before = {
        let conn = database_at(&path, 31);
        conn.execute_batch(&format!(
            "INSERT INTO users (id, username, display_name, password_hash, role)
                 VALUES (1, 'anna', 'Anna Berg', 'x', 'admin'),
                        (2, 'ben', NULL, 'x', 'editor'),
                        (3, 'rita', 'Rita', 'x', 'reader');
             INSERT INTO sessions (token_hash, user_id, expires_at)
                 VALUES ('h1', 2, 9999999999999);
             INSERT INTO api_tokens (user_id, name, token_hash, prefix, scope)
                 VALUES (1, 'ha', 'th', 'mh_abc', 'ha');
             INSERT INTO settings (key, value) VALUES ('household_name', '\"Berg\"');
             INSERT INTO locations (id, space_id, name) VALUES (1, {HOME}, 'Kitchen');
             INSERT INTO devices (id, space_id, location_id, name, model, serial, seller,
                                  price_cents, currency)
                 VALUES (1, {HOME}, 1, 'Dishwasher', 'SMV 4', 'SN1', 'Shop', 49900, 'EUR');
             INSERT INTO documents (id, space_id, sha256, size, mime, original_filename,
                                    title, page_count)
                 VALUES (1, {HOME}, '{sha}', 10, 'application/pdf', 'm.pdf', 'Manual', 2);
             INSERT INTO device_documents (device_id, document_id) VALUES (1, 1);
             INSERT INTO pages (document_id, page_no, text)
                 VALUES (1, 1, 'E24 drain blocked'), (1, 2, 'Clean the filter');
             INSERT INTO notes (device_id, body, author_id) VALUES (1, 'blue filter', 2);
             INSERT INTO notes (document_id, page_no, body, author_id)
                 VALUES (1, 1, 'page note', 1);
             INSERT INTO pinned_pages (device_id, document_id, page_no, title)
                 VALUES (1, 1, 1, 'E24');
             INSERT INTO device_log (device_id, kind, date, description, cost_cents)
                 VALUES (1, 'repair', '2026-01-02', 'Pump replaced', 12000);
             INSERT INTO maintenance_tasks (device_id, title, every, unit, next_due,
                                            assignee_id)
                 VALUES (1, 'Clean filter', 1, 'month', '2027-01-01', 2);
             INSERT INTO house_essentials (space_id, title, body, location_id)
                 VALUES ({HOME}, 'Water main', 'Under the sink', 1);
             INSERT INTO favorites (user_id, device_id) VALUES (3, 1);
             INSERT INTO consumables (device_id, name) VALUES (1, 'Salt');
             INSERT INTO documents (id, space_id, sha256, size, mime, original_filename,
                                    title, kind, status, page_count)
                 VALUES (2, {HOME}, '{key}', 0, 'text/uri-list', 'help.url', 'Help video',
                         'link', 'ready', 1);
             INSERT INTO device_documents (device_id, document_id) VALUES (1, 2);
             INSERT INTO document_links (document_id, url, notes, timestamps, snapshot_text,
                                         created_at, updated_at)
                 VALUES (2, 'https://example.com/help', 'Starts at the drain part',
                         '[{{\"at\":95,\"label\":\"drain\"}}]', 'snapshot words',
                         1700000000000, 1700000000500);",
            sha = "a".repeat(64),
            key = "b".repeat(64)
        ))
        .unwrap();
        snapshot(&conn)
    };
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert_eq!(
        migrate::current_version(&conn).unwrap(),
        migrate::latest_version()
    );
    let ok: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    assert_eq!(
        count(&conn, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
    let mut checked = 0;
    for (table, cols, rows) in &before {
        if table == "schema_migrations" {
            continue;
        }
        // Opening may add rows (settings it keeps); none may change or go.
        let after = rows_of(&conn, table, cols);
        for row in rows {
            assert!(after.contains(row), "{table}: {row} changed or lost");
        }
        checked += rows.len();
    }
    assert!(checked >= 23, "{checked} rows checked");
    // 0034 rebuilt document_links: the saved link kept its notes and
    // timestamps (checked above with every column; once more by name).
    let link: (String, String, i64) = conn
        .query_row(
            "SELECT notes, timestamps, updated_at FROM document_links WHERE document_id = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        link,
        (
            "Starts at the drain part".to_owned(),
            r#"[{"at":95,"label":"drain"}]"#.to_owned(),
            1_700_000_000_500
        )
    );
    // The new features start empty and work on the old data.
    for table in ["share_links", "annotations"] {
        assert_eq!(count(&conn, &format!("SELECT count(*) FROM {table}")), 0);
    }
    let members = count(&conn, "SELECT count(*) FROM space_members");
    assert_eq!(members, 3, "every user is a member of the one space");
    assert_eq!(devices::get(&conn, 1).unwrap().name, "Dishwasher");
}

/// 0039 rebuilds `share_links` (with its view log) and
/// `annotations` with AUTOINCREMENT ids. A database (schema 38) with
/// links, views and annotations keeps every row, index and trigger, and a
/// deleted id is never handed out again.
#[test]
fn share_link_and_annotation_ids_are_never_reused_after_0039() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p410.db");
    let link = |conn: &Connection, n: char, kind: &str, note: Option<&str>| -> i64 {
        conn.query_row(
            "INSERT INTO share_links (space_id, scope, device_id, token_hash, recipient,
                 include_files, created_by, created_at, expires_at, kind, note)
             VALUES (?1, 'device', 1, ?2, 'Guest', 1, 1, 1000, 2000, ?3, ?4) RETURNING id",
            (HOME, n.to_string().repeat(64), kind, note),
            |r| r.get(0),
        )
        .unwrap()
    };
    let annotation = |conn: &Connection, body: &str, private: bool| -> i64 {
        conn.query_row(
            "INSERT INTO annotations (document_id, page_no, kind, body, private, author_id,
                 x, y, editor_id)
             VALUES (1, 1, 'note', ?1, ?2, 2, 0.5, 0.5, 1) RETURNING id",
            (body, private),
            |r| r.get(0),
        )
        .unwrap()
    };
    let tables = ["share_links", "share_link_views", "annotations"];
    let before = {
        let conn = database_at(&path, 38);
        conn.execute_batch(&format!(
            "INSERT INTO users (id, username, password_hash, role)
                 VALUES (1, 'anna', 'x', 'admin'), (2, 'ben', 'x', 'editor');
             INSERT INTO devices (id, space_id, name) VALUES (1, {HOME}, 'Dishwasher');
             INSERT INTO documents (id, space_id, sha256, size, mime, original_filename,
                                    page_count)
                 VALUES (1, {HOME}, '{sha}', 1, 'application/pdf', 'm.pdf', 1);",
            sha = "f".repeat(64)
        ))
        .unwrap();
        assert_eq!(link(&conn, 'a', "share", None), 1);
        assert_eq!(
            link(&conn, 'b', "technician", Some("after the power cut")),
            2
        );
        assert_eq!(link(&conn, 'c', "share", None), 3);
        conn.execute_batch(
            "UPDATE share_links SET revoked_at = 1500, view_count = 2, last_view_at = 1400
                 WHERE id = 1;
             INSERT INTO share_link_views (link_id, at, what, browser, os)
                 VALUES (1, 1300, 'overview', 'Firefox', 'Linux'),
                        (1, 1400, 'manual', 'Safari', 'iOS'),
                        (2, 1450, 'overview', 'Chrome', 'Android');",
        )
        .unwrap();
        assert_eq!(annotation(&conn, "household", false), 1);
        assert_eq!(annotation(&conn, "only mine", true), 2);
        assert_eq!(annotation(&conn, "gone", false), 3);
        // Deleted before the upgrade: the highest id left is 2.
        conn.execute_batch(
            "DELETE FROM share_links WHERE id = 3; DELETE FROM annotations WHERE id = 3;",
        )
        .unwrap();
        snapshot(&conn)
            .into_iter()
            .filter(|(t, _, _)| tables.contains(&t.as_str()))
            .collect::<Vec<_>>()
    };
    assert_eq!(before.len(), 3);

    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert_eq!(
        migrate::current_version(&conn).unwrap(),
        migrate::latest_version()
    );
    let ok: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    assert_eq!(
        count(&conn, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
    for (table, cols, rows) in &before {
        assert_eq!(&rows_of(&conn, table, cols), rows, "{table} changed");
        let after: Vec<String> = {
            let mut stmt = conn
                .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(&after, cols, "{table} columns");
    }
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM sqlite_master WHERE name LIKE '%_old' OR name LIKE '%_new'"
        ),
        0
    );
    let named = |kind: &str, names: &[&str]| {
        for name in names {
            assert_eq!(
                count(
                    &conn,
                    &format!(
                        "SELECT count(*) FROM sqlite_master WHERE type = '{kind}' AND name = '{name}'"
                    )
                ),
                1,
                "{kind} {name}"
            );
        }
    };
    named(
        "index",
        &[
            "share_links_space",
            "share_links_device",
            "share_links_location",
            "share_link_views_link",
            "annotations_page",
            "annotations_author",
        ],
    );
    named(
        "trigger",
        &[
            "share_links_same_space",
            "share_links_device_moved",
            "share_links_technician_insert",
            "share_links_technician_update",
            "annotations_private_author_delete",
        ],
    );

    // Ids are never handed out twice (3 was deleted before the upgrade
    // and may come back once; after that, never again).
    let l3 = link(&conn, 'd', "share", None);
    conn.execute("DELETE FROM share_links WHERE id = ?1", [l3])
        .unwrap();
    let l4 = link(&conn, 'e', "share", None);
    assert!(l4 > l3, "{l4} reused");
    let a3 = annotation(&conn, "new", false);
    conn.execute("DELETE FROM annotations WHERE id = ?1", [a3])
        .unwrap();
    let a4 = annotation(&conn, "newer", false);
    assert!(a4 > a3, "{a4} reused");
    // The highest id deleted is not reused either.
    conn.execute("DELETE FROM share_links WHERE id = ?1", [l4])
        .unwrap();
    assert!(link(&conn, 'f', "share", None) > l4);

    // The triggers and cascades still work on the rebuilt tables.
    assert!(
        conn.execute(
            "INSERT INTO share_links (space_id, scope, token_hash, recipient, created_at,
                 expires_at, kind) VALUES (?1, 'space', ?2, 'x', 1, 2, 'technician')",
            (HOME, "9".repeat(64)),
        )
        .is_err(),
        "a technician pass for a whole space is refused"
    );
    conn.execute("DELETE FROM share_links WHERE id = 1", [])
        .unwrap();
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM share_link_views WHERE link_id = 1"
        ),
        0,
        "the view log goes with its link"
    );
    assert_eq!(count(&conn, "SELECT count(*) FROM share_link_views"), 1);
    conn.execute_batch(
        "INSERT INTO spaces (id, name, slug) VALUES (9, 'Flat', 'flat');
         UPDATE devices SET space_id = 9 WHERE id = 1;",
    )
    .unwrap();
    assert_eq!(
        count(&conn, "SELECT count(*) FROM share_links"),
        0,
        "a moved device takes no link along"
    );
    conn.execute("DELETE FROM users WHERE id = 2", []).unwrap();
    assert_eq!(
        count(&conn, "SELECT count(*) FROM annotations WHERE private = 1"),
        0,
        "a private annotation leaves with its author"
    );
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM annotations WHERE author_id IS NULL"
        ),
        2,
        "household ones stay"
    );
}

/// A 0039 database with data is upgraded to 0040: the reserved
/// switch `recall_check` is dropped (the recall check starts off) while
/// other switches stay, channels that carry link-rot findings carry recall
/// suggestions too (others do not), and existing devices can be matched.
#[test]
fn a_0039_database_upgrades_to_recalls() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p412.db");
    {
        let conn = database_at(&path, 39);
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('outbound_features', ?1)",
            [r#"{"recall_check": true, "link_check": true, "url_import": false}"#],
        )
        .unwrap();
        for (name, events) in [
            ("watch", r#"["link_rot", "maintenance"]"#),
            ("chores", r#"["maintenance"]"#),
            ("both", r#"["link_rot", "recall"]"#),
        ] {
            conn.execute(
                "INSERT INTO notify_channels (name, kind, config, events)
                 VALUES (?1, 'webhook', '{\"url\": \"http://127.0.0.1:9/h\"}', ?2)",
                (name, events),
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO devices (space_id, name, model) VALUES (?1, 'Heater', 'HX2000')",
            [HOME],
        )
        .unwrap();
    }
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert!(migrate::current_version(&conn).unwrap() >= 40);
    let features: String = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'outbound_features'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let features: serde_json::Value = serde_json::from_str(&features).unwrap();
    assert!(features.get("recall_check").is_none(), "{features}");
    assert_eq!(features["link_check"], true);
    assert_eq!(features["url_import"], false);
    assert!(
        !manualhive_db::outbound::feature_enabled(&conn, manualhive_db::outbound::RECALL).unwrap()
    );
    let events = |name: &str| -> Vec<String> {
        let v: String = conn
            .query_row(
                "SELECT events FROM notify_channels WHERE name = ?1",
                [name],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&v).unwrap()
    };
    assert_eq!(events("watch"), ["link_rot", "maintenance", "recall"]);
    assert_eq!(events("chores"), ["maintenance"]);
    assert_eq!(events("both"), ["link_rot", "recall"]);
    // The new tables work with the old devices.
    use manualhive_db::recalls::{self, Found, NewRecall, Source};
    let recall = recalls::upsert(
        &conn,
        Source::Cpsc,
        &NewRecall {
            source_id: "1".into(),
            title: "Heaters recalled".into(),
            ..NewRecall::default()
        },
    )
    .unwrap();
    let device: i64 = conn
        .query_row("SELECT id FROM devices WHERE name = 'Heater'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let new = recalls::record_matches(
        &conn,
        &[Found {
            device_id: device,
            recall_id: recall,
            found: manualhive_core::recall::RecallMatch {
                confidence: manualhive_core::recall::Confidence::Likely,
                basis: manualhive_core::recall::Basis::Model,
                matched: vec!["HX2000".into()],
                lowered_by_purchase_date: false,
            },
        }],
    )
    .unwrap();
    assert_eq!(new.len(), 1);
}

/// Migration 41 keeps the text an extracted card was found as
/// (`source_code`) for cards nobody edited and for cards whose
/// meaning or remedy was edited but whose code is unchanged; cards whose
/// code was changed before it and cards accepted from the AI have none.
#[test]
fn a_0040_database_upgrades_to_found_as_codes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p416.db");
    {
        let conn = database_at(&path, 40);
        conn.execute(
            "INSERT INTO documents (space_id, sha256, size, mime, original_filename)
             VALUES (?1, ?2, 1, 'application/pdf', 'f.pdf')",
            (HOME, "e".repeat(64)),
        )
        .unwrap();
        let doc = conn.last_insert_rowid();
        for (id, code, key, origin, source, edited) in [
            (1, "F05 E01", "F5E1", "extracted", Some("F5E1"), 0),
            (2, "E987", "E987", "extracted", Some("A1"), 1),
            (3, "E24", "E24", "extracted", Some("ai:4"), 0),
            // Meaning/remedy edited, code still the one it was found as.
            (4, "E-12", "E12", "extracted", Some("E12"), 1),
        ] {
            conn.execute(
                "INSERT INTO code_cards (id, document_id, page_no, code, code_key, origin,
                     source_key, user_edited, source_ord)
                 VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7,
                         CASE WHEN ?5 = 'extracted' THEN 0 END)",
                (id, doc, code, key, origin, source, edited),
            )
            .unwrap();
        }
    }
    let db = Database::open(&path).unwrap();
    let conn = db.connect().unwrap();
    assert!(migrate::current_version(&conn).unwrap() >= 41);
    let found = |id: i64| -> Option<String> {
        conn.query_row(
            "SELECT source_code FROM code_cards WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(found(1).as_deref(), Some("F05 E01"));
    assert_eq!(found(2), None);
    assert_eq!(found(3), None);
    assert_eq!(found(4).as_deref(), Some("E-12"));
}
