//! Annotations against the real router and a real SQLite file: two
//! spaces ("Home" and "Holiday flat"), editors, a reader and an admin.
//! Household annotations are read by every member of the space and
//! changed only by its editors (403 `space_read_only` for readers);
//! private ones exist only for their author (404 for everyone else,
//! admins included); people outside the space get 404. Annotations follow
//! their text when a page is re-processed, move and go with their
//! document, and are in backups and the export.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::api_tokens::Scope;
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::pages::{self, PageInput, WordBox};
use manualhive_db::spaces::{self, DEFAULT_SPACE_ID as HOME, Membership};
use manualhive_db::{Database, devices};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const LINES: [&str; 2] = [
    "Error E24 means the drain is blocked.",
    "Clean the filter monthly.",
];

struct App {
    router: Router,
    db: Database,
    dir: tempfile::TempDir,
    flat: i64,
    admin: String,
    /// Editor, member of Home.
    hanna: String,
    /// Editor, member of Home and the flat.
    mo: String,
    /// Reader, member of Home.
    rita: String,
    /// Editor globally, read-only member of Home.
    rob: String,
    /// Editor of the flat only.
    fritz: String,
    home_dev: i64,
    home_doc: i64,
    flat_dev: i64,
    flat_doc: i64,
}

struct Reply {
    status: StatusCode,
    body: Value,
    text: String,
}

fn user(db: &Database, name: &str, role: Role, member: &[(i64, Role)]) -> String {
    let conn = db.connect().unwrap();
    let u = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let m: Vec<Membership> = member
        .iter()
        .map(|(space_id, role)| Membership {
            space_id: *space_id,
            role: *role,
        })
        .collect();
    spaces::set_memberships(&conn, u.id, &m).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create_scoped(
        &conn,
        u.id,
        "t",
        &hash_token(&token),
        &prefix,
        None,
        Scope::Api,
    )
    .unwrap();
    token
}

fn words(lines: &[&str]) -> Vec<WordBox> {
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let mut x = 0.08;
        for t in l.split(' ') {
            let w = 0.013 * t.chars().count() as f32;
            out.push(WordBox {
                text: t.into(),
                x,
                y: 0.1 + 0.05 * i as f32,
                w,
                h: 0.025,
            });
            x += w + 0.012;
        }
    }
    out
}

/// Writes page 1 of `doc` (as extraction or OCR would).
fn set_page(db: &Database, doc: i64, lines: &[&str]) {
    let conn = db.connect().unwrap();
    pages::upsert(
        &conn,
        doc,
        &PageInput {
            page_no: 1,
            text: lines.join("\n"),
            words: words(lines),
            ..Default::default()
        },
    )
    .unwrap();
}

/// The (fake) stored file of document `n`.
fn content(n: u32) -> Vec<u8> {
    format!("%PDF-1.4\n% document {n}\n").into_bytes()
}

fn sha_of(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn doc(db: &Database, space: i64, n: u32, title: &str) -> i64 {
    let conn = db.connect().unwrap();
    let sha = sha_of(&content(n));
    let id = documents::insert_or_get(
        &conn,
        &NewDocument {
            space_id: space,
            sha256: sha,
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: format!("{title}.pdf"),
            title: Some(title.into()),
            doc_type: DocType::Manual,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id;
    documents::set_pdf_info(&conn, id, 2, None).unwrap();
    id
}

fn device(db: &Database, space: i64, name: &str, doc: i64) -> i64 {
    let conn = db.connect().unwrap();
    let id = devices::create(
        &conn,
        space,
        &devices::DeviceInput {
            name: name.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    documents::link(&conn, id, doc).unwrap();
    id
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let flat = spaces::create(&db.connect().unwrap(), "Holiday flat")
        .unwrap()
        .id;
    let home_doc = doc(&db, HOME, 1, "Dishwasher manual");
    set_page(&db, home_doc, &LINES);
    let home_dev = device(&db, HOME, "Dishwasher", home_doc);
    let flat_doc = doc(&db, flat, 2, "Boiler manual");
    set_page(&db, flat_doc, &["Boiler pressure low: refill the system."]);
    let flat_dev = device(&db, flat, "Boiler", flat_doc);
    App {
        router: router(state),
        admin: user(&db, "boss", Role::Admin, &[]),
        hanna: user(&db, "hanna", Role::Editor, &[(HOME, Role::Editor)]),
        mo: user(
            &db,
            "mo",
            Role::Editor,
            &[(HOME, Role::Editor), (flat, Role::Editor)],
        ),
        rita: user(&db, "rita", Role::Reader, &[(HOME, Role::Reader)]),
        rob: user(&db, "rob", Role::Editor, &[(HOME, Role::Reader)]),
        fritz: user(&db, "fritz", Role::Editor, &[(flat, Role::Editor)]),
        db,
        dir,
        flat,
        home_dev,
        home_doc,
        flat_dev,
        flat_doc,
    }
}

impl App {
    async fn send(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "manualhive.local:8080")
            .header(CSRF_HEADER, "1")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn create(&self, token: &str, doc: i64, body: Value) -> Reply {
        self.send(
            Method::POST,
            &format!("/api/documents/{doc}/annotations"),
            token,
            Some(body),
        )
        .await
    }

    async fn created(&self, token: &str, doc: i64, body: Value) -> Value {
        let r = self.create(token, doc, body).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        r.body
    }

    /// The annotations `token` sees on page 1 of `doc` (and `can_create`).
    async fn list(&self, token: &str, doc: i64) -> Reply {
        self.send(
            Method::GET,
            &format!("/api/documents/{doc}/annotations?page=1"),
            token,
            None,
        )
        .await
    }

    async fn ids(&self, token: &str, doc: i64) -> Vec<i64> {
        let r = self.list(token, doc).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.body["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["id"].as_i64().unwrap())
            .collect()
    }

    async fn patch(&self, token: &str, id: i64, body: Value) -> Reply {
        self.send(
            Method::PATCH,
            &format!("/api/annotations/{id}"),
            token,
            Some(body),
        )
        .await
    }

    async fn delete(&self, token: &str, id: i64) -> Reply {
        self.send(
            Method::DELETE,
            &format!("/api/annotations/{id}"),
            token,
            None,
        )
        .await
    }
}

fn highlight(from: usize, to: usize) -> Value {
    json!({"kind": "highlight", "page_no": 1, "from": from, "to": to})
}

#[tokio::test]
async fn household_annotations_are_read_by_members_and_changed_by_editors() {
    let app = app();
    // Words 7..10 are "Clean the filter monthly." minus the last word.
    let h = app
        .created(
            &app.hanna,
            app.home_doc,
            json!({"kind": "highlight", "page_no": 1, "from": 7, "to": 10,
                   "quote": "Clean the filter", "body": "every 4 weeks"}),
        )
        .await;
    assert_eq!(h["quote"], "Clean the filter");
    assert_eq!(h["body"], "every 4 weeks");
    assert_eq!(h["author"], "hanna");
    assert_eq!(h["mine"], true);
    assert_eq!(h["can_edit"], true);
    assert_eq!(h["approximate"], false);
    assert_eq!(h["rects"].as_array().unwrap().len(), 1);
    let h = h["id"].as_i64().unwrap();
    let n = app
        .created(
            &app.hanna,
            app.home_doc,
            json!({"kind": "note", "page_no": 1, "x": 0.5, "y": 0.4,
                   "body": "<b>Tablets</b> in the left drawer"}),
        )
        .await;
    assert_eq!(
        n["body"], "<b>Tablets</b> in the left drawer",
        "stored as written"
    );
    let n = n["id"].as_i64().unwrap();

    // Every member of Home sees both; readers may not add or change.
    for who in [&app.rita, &app.rob, &app.mo, &app.admin] {
        assert_eq!(app.ids(who, app.home_doc).await, [h, n]);
    }
    for (who, can) in [
        (&app.rita, false),
        (&app.rob, false),
        (&app.mo, true),
        (&app.admin, true),
    ] {
        let r = app.list(who, app.home_doc).await;
        assert_eq!(r.body["can_create"], can);
        assert_eq!(r.body["annotations"][0]["can_edit"], can);
        assert_eq!(r.body["annotations"][0]["mine"], false);
    }
    for reader in [&app.rita, &app.rob] {
        let r = app.create(reader, app.home_doc, highlight(0, 2)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
        if r.body["error"] != "forbidden" {
            assert_eq!(r.body["error"], "space_read_only");
        }
        let r = app.patch(reader, h, json!({"body": "x"})).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert_eq!(app.delete(reader, n).await.status, StatusCode::FORBIDDEN);
    }
    // The global editor who only reads Home gets the space's refusal.
    let r = app.create(&app.rob, app.home_doc, highlight(0, 2)).await;
    assert_eq!(r.body["error"], "space_read_only");

    // Outside the space: nothing exists.
    let r = app.list(&app.fritz, app.home_doc).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    for r in [
        app.patch(&app.fritz, h, json!({"body": "x"})).await,
        app.delete(&app.fritz, n).await,
        app.create(&app.fritz, app.home_doc, highlight(0, 2)).await,
        app.send(
            Method::GET,
            &format!("/api/devices/{}/annotations", app.home_dev),
            &app.fritz,
            None,
        )
        .await,
    ] {
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    }

    // Another editor of the space may change and delete household ones,
    // but not make them private.
    let r = app.patch(&app.mo, h, json!({"body": "monthly"})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["body"], "monthly");
    let r = app.patch(&app.mo, h, json!({"private": true})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"], "not_author");
    assert_eq!(
        app.delete(&app.admin, n).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(app.ids(&app.rita, app.home_doc).await, [h]);

    // The device page lists them with the document's title.
    let r = app
        .send(
            Method::GET,
            &format!("/api/devices/{}/annotations", app.home_dev),
            &app.rita,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body[0]["id"], h);
    assert_eq!(r.body[0]["document_title"], "Dishwasher manual");
    assert_eq!(r.body[0]["page_no"], 1);
    assert_eq!(r.body[0]["can_edit"], false);
}

#[tokio::test]
async fn private_annotations_exist_only_for_their_author() {
    let app = app();
    let p = app
        .created(
            &app.hanna,
            app.home_doc,
            json!({"kind": "note", "page_no": 1, "x": 0.2, "y": 0.2,
                   "body": "my own reminder", "private": true}),
        )
        .await;
    assert_eq!(p["private"], true);
    let p = p["id"].as_i64().unwrap();
    assert_eq!(app.ids(&app.hanna, app.home_doc).await, [p]);
    // Nobody else sees it, admins included, nor finds it by id.
    for who in [&app.mo, &app.rita, &app.rob, &app.admin, &app.fritz] {
        if who != &app.fritz {
            assert!(app.ids(who, app.home_doc).await.is_empty());
        }
        // (A reader is refused any change by role, whatever the id.)
        let expected = if who == &app.rita {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::NOT_FOUND
        };
        for r in [
            app.patch(who, p, json!({"body": "x"})).await,
            app.delete(who, p).await,
        ] {
            assert_eq!(r.status, expected, "{}", r.text);
            assert!(!r.text.contains("reminder"));
        }
        let r = app
            .send(
                Method::GET,
                &format!("/api/devices/{}/annotations", app.home_dev),
                who,
                None,
            )
            .await;
        assert!(!r.text.contains("reminder"), "{}", r.text);
    }
    // A read-only member cannot tell a private annotation from a missing one.
    let missing = app.patch(&app.rob, 99_999, json!({"body": "x"})).await;
    let hidden = app.patch(&app.rob, p, json!({"body": "x"})).await;
    assert_eq!(missing.status, hidden.status);
    assert_eq!(missing.text, hidden.text);
    // Its author may share it with the household, and take it back.
    let r = app.patch(&app.hanna, p, json!({"private": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(app.ids(&app.rita, app.home_doc).await, [p]);
    let r = app.patch(&app.hanna, p, json!({"private": true})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(app.ids(&app.mo, app.home_doc).await.is_empty());
    // Still the author's after losing edit rights: read-only now.
    {
        let conn = app.db.connect().unwrap();
        let hanna: i64 = conn
            .query_row("SELECT id FROM users WHERE username = 'hanna'", [], |r| {
                r.get(0)
            })
            .unwrap();
        spaces::set_memberships(
            &conn,
            hanna,
            &[Membership {
                space_id: HOME,
                role: Role::Reader,
            }],
        )
        .unwrap();
    }
    let r = app.list(&app.hanna, app.home_doc).await;
    assert_eq!(r.body["annotations"][0]["can_edit"], false);
    assert_eq!(
        app.delete(&app.hanna, p).await.status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn input_is_limited_and_checked() {
    let app = app();
    for (body, status) in [
        (highlight(3, 3), StatusCode::BAD_REQUEST),
        (highlight(0, 99), StatusCode::BAD_REQUEST),
        (
            json!({"kind": "highlight", "page_no": 1, "from": 0, "to": 2, "quote": "Other words"}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"kind": "highlight", "page_no": 9, "from": 0, "to": 2}),
            StatusCode::BAD_REQUEST,
        ),
        // Page 2 exists but has no text: no highlight there.
        (
            json!({"kind": "highlight", "page_no": 2, "from": 0, "to": 1}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"kind": "note", "page_no": 1, "x": 2.0, "y": 0.5, "body": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"kind": "note", "page_no": 1, "x": 0.5, "y": 0.5, "body": " "}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"kind": "note", "page_no": 1, "x": 0.5, "y": 0.5,
                   "body": "pay \u{202E}gnp.exe"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"kind": "note", "page_no": 1, "x": 0.5, "y": 0.5,
                   "body": "x".repeat(2001)}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"kind": "note", "page_no": 1, "x": 0.5, "y": 0.5, "body": "x",
                   "author_id": 1}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"kind": "scribble", "page_no": 1}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let r = app.create(&app.hanna, app.home_doc, body.clone()).await;
        assert_eq!(r.status, status, "{body}: {}", r.text);
    }
    // A sticky note on a page without text is fine.
    let n = app
        .created(
            &app.hanna,
            app.home_doc,
            json!({"kind": "note", "page_no": 2, "x": 0.5, "y": 0.5, "body": "scan"}),
        )
        .await;
    assert_eq!(n["quote"], "");
    // Edits are checked the same way.
    let id = n["id"].as_i64().unwrap();
    let r = app
        .patch(&app.hanna, id, json!({"body": "a\u{2066}b"}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app.patch(&app.hanna, id, json!({"body": ""})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "a note keeps a text");
}

#[tokio::test]
async fn annotations_follow_reprocessing_moves_and_deletion() {
    let app = app();
    let h = app
        .created(&app.hanna, app.home_doc, highlight(7, 10))
        .await["id"]
        .as_i64()
        .unwrap();
    let gone = app.created(&app.hanna, app.home_doc, highlight(2, 3)).await["id"]
        .as_i64()
        .unwrap();
    // Re-OCR: other words, other places.
    set_page(
        &app.db,
        app.home_doc,
        &[
            "Troubleshooting",
            "Error E 24: drain blocked.",
            "Please CLEAN THE filter monthly.",
        ],
    );
    let r = app.list(&app.rita, app.home_doc).await;
    let list = r.body["annotations"].as_array().unwrap();
    let by_id = |id: i64| list.iter().find(|a| a["id"] == id).unwrap();
    assert_eq!(by_id(h)["approximate"], false);
    assert_eq!(by_id(h)["quote"], "CLEAN THE filter");
    assert_eq!(by_id(gone)["approximate"], true, "'means' is gone");

    // Annotations belong to the document: a device moving to the flat takes
    // its document and annotations along.
    let r = app
        .send(
            Method::POST,
            &format!("/api/devices/{}/space", app.home_dev),
            &app.mo,
            Some(json!({"space_id": app.flat})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        app.list(&app.hanna, app.home_doc).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.patch(&app.hanna, h, json!({"body": "x"})).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(app.ids(&app.fritz, app.home_doc).await, [h, gone]);
    let r = app.patch(&app.fritz, h, json!({"body": "flat now"})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    // An Inbox document moved by documents::move_unlinked keeps its
    // annotations with it too.
    {
        let conn = app.db.connect().unwrap();
        documents::unlink(&conn, app.flat_dev, app.flat_doc).unwrap();
    }
    let f = app.created(&app.fritz, app.flat_doc, highlight(0, 2)).await["id"]
        .as_i64()
        .unwrap();
    {
        let conn = app.db.connect().unwrap();
        documents::move_unlinked(&conn, app.flat_doc, HOME).unwrap();
    }
    assert_eq!(app.ids(&app.rita, app.flat_doc).await, [f]);
    assert_eq!(
        app.list(&app.fritz, app.flat_doc).await.status,
        StatusCode::NOT_FOUND
    );

    // Deleting the document deletes its annotations.
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/documents/{}", app.flat_doc),
            &app.admin,
            None,
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    let left: i64 = app
        .db
        .connect()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM annotations WHERE document_id = ?1",
            [app.flat_doc],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

/// Backups hold every annotation (private ones too) and restore them;
/// the export writes the household's to `annotations.json` and the device
/// pages, private ones only when an admin chose so.
#[tokio::test]
async fn backups_and_the_export_hold_every_annotation() {
    let app = app();
    app.created(
        &app.hanna,
        app.home_doc,
        json!({"kind": "highlight", "page_no": 1, "from": 0, "to": 2,
               "body": "<script>x</script>"}),
    )
    .await;
    app.created(
        &app.hanna,
        app.home_doc,
        json!({"kind": "note", "page_no": 1, "x": 0.3, "y": 0.6,
               "body": "private reminder", "private": true}),
    )
    .await;
    let before: Vec<(i64, String, String, bool, String)> = {
        let conn = app.db.connect().unwrap();
        let mut stmt = conn
            .prepare("SELECT id, kind, body, private, rects FROM annotations ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    };
    assert_eq!(before.len(), 2);

    // The stored file (backups and the export leave out documents without one).
    let conn = app.db.connect().unwrap();
    let sha: String = conn
        .query_row(
            "SELECT sha256 FROM documents WHERE id = ?1",
            [app.home_doc],
            |r| r.get(0),
        )
        .unwrap();
    let store = Config {
        data_dir: app.dir.path().to_owned(),
        ..Config::default()
    }
    .store_dir();
    let path = manualhive_core::store::path_for(&store, &sha).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content(1)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let zip = tmp.path().join("backup.zip");
    manualhive_server::ownership::backup::create(app.dir.path(), &zip).unwrap();
    let target = tmp.path().join("restored");
    manualhive_server::ownership::backup::restore(&zip, &target).unwrap();
    let restored = Database::open_in_dir(&target).unwrap();
    let conn = restored.connect().unwrap();
    let mut stmt = conn
        .prepare("SELECT id, kind, body, private, rects FROM annotations ORDER BY id")
        .unwrap();
    let after: Vec<(i64, String, String, bool, String)> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(after, before);

    // The export leaves private annotations out unless an admin chose to
    // include them; backups (above) always hold them.
    let report = manualhive_server::ownership::export::run(app.dir.path(), &app.db).unwrap();
    assert_eq!(report.annotations, 1);
    assert!(!report.private_annotations);
    let export = app.dir.path().join("export");
    let json: Value =
        serde_json::from_slice(&std::fs::read(export.join("annotations.json")).unwrap()).unwrap();
    assert_eq!(json["annotations"].as_array().unwrap().len(), 1);
    let page = std::fs::read_to_string(
        export
            .join("devices")
            .join(format!("device-{}.html", app.home_dev)),
    )
    .unwrap();
    assert!(!page.contains("private reminder"), "{page}");
    manualhive_db::settings::set(
        &app.db.connect().unwrap(),
        manualhive_server::ownership::export::INCLUDE_PRIVATE_KEY,
        &true,
    )
    .unwrap();
    let report = manualhive_server::ownership::export::run(app.dir.path(), &app.db).unwrap();
    assert_eq!(report.annotations, 2);
    assert!(report.private_annotations);
    let export = app.dir.path().join("export");
    let json: Value =
        serde_json::from_slice(&std::fs::read(export.join("annotations.json")).unwrap()).unwrap();
    assert_eq!(json["v"], 1);
    let list = json["annotations"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["kind"], "highlight");
    assert_eq!(list[0]["text"], "Error E24");
    assert_eq!(list[0]["document"], "Dishwasher manual");
    assert_eq!(list[0]["page"], 1);
    assert!(list[0]["file"].as_str().unwrap().starts_with("files/"));
    assert_eq!(list[1]["private"], true);
    let page = std::fs::read_to_string(
        export
            .join("devices")
            .join(format!("device-{}.html", app.home_dev)),
    )
    .unwrap();
    assert!(page.contains("Highlights and notes"), "{page}");
    assert!(page.contains("&lt;script&gt;x&lt;/script&gt;"));
    assert!(!page.contains("<script>x"));
    assert!(page.contains("private reminder"));
    assert!(page.contains("#page=1"));
}
