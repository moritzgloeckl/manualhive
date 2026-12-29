//! The PDF folder against the real router, a real SQLite file, a real
//! folder and a real WebDAV server on a socket: what `/dav` serves and to
//! whom, and that the copies follow the library without ever touching
//! anybody else's files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, Uri, header};
use base64::Engine;
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, locations, outbound, users};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::pdffolder::TargetKind::{self, Folder, Webdav};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const LIST: &str = ".manualhive-sync.json";

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    api: String,
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().join("data"),
        ..Config::default()
    };
    std::fs::create_dir_all(&config.data_dir).unwrap();
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let mut app = App {
        router: router(state.clone()),
        state,
        db,
        dir,
        api: String::new(),
    };
    app.api = app.token("boss", Role::Admin, Scope::Api);
    app
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl App {
    fn conn(&self) -> manualhive_db::rusqlite::Connection {
        self.db.connect().unwrap()
    }

    fn token(&self, name: &str, role: Role, scope: Scope) -> String {
        let conn = self.conn();
        let user = match users::by_username(&conn, name).unwrap() {
            Some(u) => u,
            None => users::create(&conn, name, None, "x", role).unwrap(),
        };
        let (token, prefix) = new_api_token();
        let hash = hash_token(&token);
        api_tokens::create_scoped(&conn, user.id, "t", &hash, &prefix, None, scope).unwrap();
        token
    }

    fn device(&self, name: &str, room: &str) -> i64 {
        let conn = self.conn();
        let room = locations::all(&conn)
            .unwrap()
            .into_iter()
            .find(|l| l.name == room)
            .map_or_else(
                || {
                    locations::create(&conn, DEFAULT_SPACE_ID, None, room)
                        .unwrap()
                        .id
                },
                |l| l.id,
            );
        devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: name.into(),
                location_id: Some(room),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    fn doc(&self, title: &str, kind: DocType, device: Option<i64>) -> i64 {
        let bytes = format!("%PDF-1.4\n{title}\n%%EOF\n").into_bytes();
        let sha256 = sha(&bytes);
        let store = self.state.config.store_dir();
        let path = manualhive_core::store::path_for(&store, &sha256).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let conn = self.conn();
        let id = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256,
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: format!("{title}.pdf"),
                title: Some(title.into()),
                doc_type: kind,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        if let Some(d) = device {
            documents::link(&conn, d, id).unwrap();
        }
        id
    }

    fn sql(&self, sql: &str) {
        self.conn().execute_batch(sql).unwrap();
    }

    async fn api(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "hive.example")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.api))
            .header(CSRF_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn set(&self, body: Value) -> Value {
        let (status, v) = self
            .api(Method::PUT, "/api/settings/pdf-folder", body)
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v
    }

    /// Runs the upkeep once, as if asked by an admin.
    async fn sync(&self, kind: TargetKind) -> manualhive_server::pdffolder::Status {
        self.state.pdf_folder.request(kind, false);
        self.state.pdf_folder.tick(kind).await;
        self.state.pdf_folder.status(kind)
    }

    async fn confirm(&self, kind: TargetKind) -> manualhive_server::pdffolder::Status {
        self.state.pdf_folder.request(kind, true);
        self.state.pdf_folder.tick(kind).await;
        self.state.pdf_folder.status(kind)
    }
}

// ------------------------------------------------------------- /dav --

fn dav(method: &str, path: &str, token: Option<&str>) -> axum::http::request::Builder {
    let mut r = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        let pair = base64::engine::general_purpose::STANDARD.encode(format!("anyone:{t}"));
        r = r.header(header::AUTHORIZATION, format!("Basic {pair}"));
    }
    r
}

async fn send(app: &App, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let res = app.router.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn hrefs(app: &App, path: &str, token: &str) -> Vec<String> {
    let req = dav("PROPFIND", path, Some(token))
        .header("depth", "1")
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(app, req).await;
    assert_eq!(status, StatusCode::MULTI_STATUS, "{path}: {body}");
    let doc = roxmltree::Document::parse(&body).unwrap();
    doc.descendants()
        .filter(|n| n.has_tag_name(("DAV:", "href")))
        .map(|n| n.text().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn dav_is_off_and_then_for_webdav_tokens_only() {
    let app = app();
    app.doc("Oven", DocType::Manual, None);
    let ok = app.token("boss", Role::Admin, Scope::Webdav);
    let status = |method: &'static str, token: Option<String>| {
        let app = &app;
        async move {
            let req = dav(method, "/dav/", token.as_deref())
                .header("depth", "0")
                .body(Body::empty())
                .unwrap();
            send(app, req).await
        }
    };
    for m in ["GET", "PROPFIND", "OPTIONS", "PUT"] {
        assert_eq!(status(m, Some(ok.clone())).await.0, StatusCode::NOT_FOUND);
    }
    let v = app.set(json!({"dav_enabled": true})).await;
    assert_eq!(v["dav_url"], "http://hive.example/dav/");
    assert_eq!(
        status("PROPFIND", Some(ok.clone())).await.0,
        StatusCode::MULTI_STATUS
    );
    let mut refused = vec![None, Some("wrong".to_owned())];
    for scope in [
        Scope::Api,
        Scope::Mcp,
        Scope::McpWrite,
        Scope::HomeAssistant,
    ] {
        refused.push(Some(app.token("boss", Role::Admin, scope)));
    }
    for t in refused {
        // Methods that write are refused before anyone signs in.
        assert_eq!(
            status("PUT", t.clone()).await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
        for m in ["GET", "HEAD", "PROPFIND", "OPTIONS"] {
            let (s, h, _) = status(m, t.clone()).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {t:?}");
            assert!(
                h[header::WWW_AUTHENTICATE]
                    .to_str()
                    .unwrap()
                    .starts_with("Basic")
            );
        }
    }
    // Read-only, and useless anywhere else.
    for m in [
        "PUT",
        "DELETE",
        "MKCOL",
        "MOVE",
        "COPY",
        "LOCK",
        "PROPPATCH",
        "POST",
    ] {
        let (s, h, _) = status(m, Some(ok.clone())).await;
        assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED, "{m}");
        assert!(h[header::ALLOW].to_str().unwrap().contains("PROPFIND"));
    }
    let (s, h, _) = status("OPTIONS", Some(ok.clone())).await;
    assert_eq!((s, h["dav"].to_str().unwrap()), (StatusCode::OK, "1"));
    let (s, ..) = send(
        &app,
        Request::get("/api/documents")
            .header(header::AUTHORIZATION, format!("Bearer {ok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Revoked: over at once.
    app.sql("UPDATE api_tokens SET revoked_at = 1 WHERE scope = 'webdav'");
    assert_eq!(
        status("PROPFIND", Some(ok)).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn dav_serves_the_folder() {
    let app = app();
    app.set(json!({"dav_enabled": true})).await;
    let token = app.token("boss", Role::Admin, Scope::Webdav);
    let oven = app.device("Ofen & Co", "Küche");
    app.doc("Anleitung #1", DocType::Manual, Some(oven));
    app.doc("Rechnung", DocType::Receipt, Some(oven));
    app.doc("Loose", DocType::Manual, None);

    assert_eq!(
        hrefs(&app, "/dav", &token).await,
        ["/dav/", "/dav/Inbox/", "/dav/K%C3%BCche/"]
    );
    // Decomposed, as macOS sends it.
    assert_eq!(
        hrefs(&app, "/dav/Ku%CC%88che", &token).await,
        ["/dav/K%C3%BCche/", "/dav/K%C3%BCche/Ofen%20%26%20Co/"]
    );
    let file = "/dav/K%C3%BCche/Ofen%20%26%20Co/Anleitung%20%231.pdf";
    assert_eq!(
        hrefs(&app, "/dav/K%C3%BCche/Ofen%20%26%20Co/", &token).await,
        ["/dav/K%C3%BCche/Ofen%20%26%20Co/", file]
    );
    let body = b"%PDF-1.4\nAnleitung #1\n%%EOF\n";
    let (s, h, got) = send(
        &app,
        dav("GET", file, Some(&token)).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!((s, got.as_bytes()), (StatusCode::OK, &body[..]));
    let etag = h[header::ETAG].to_str().unwrap().to_owned();
    let (s, _, got) = send(
        &app,
        dav("GET", file, Some(&token))
            .header("range", "bytes=0-3")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!((s, got.as_str()), (StatusCode::PARTIAL_CONTENT, "%PDF"));
    let (s, h, got) = send(
        &app,
        dav("HEAD", file, Some(&token)).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!((s, got.as_str()), (StatusCode::OK, ""));
    assert_eq!(h[header::CONTENT_LENGTH], body.len().to_string().as_str());

    // Named properties; unknown ones are reported as such.
    let ask = r#"<?xml version="1.0"?><propfind xmlns="DAV:" xmlns:x="urn:x&quot;"><prop>
        <getcontentlength/><getetag/><x:color/></prop></propfind>"#;
    let (s, _, got) = send(
        &app,
        dav("PROPFIND", file, Some(&token))
            .header("depth", "0")
            .body(Body::from(ask))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::MULTI_STATUS);
    let doc = roxmltree::Document::parse(&got).unwrap();
    let find = |n: &str| {
        doc.descendants()
            .find(|e| e.tag_name().name() == n)
            .unwrap()
    };
    assert_eq!(find("getcontentlength").text(), Some("28"));
    assert_eq!(find("getetag").text(), Some(etag.as_str()));
    assert_eq!(find("color").tag_name().namespace(), Some("urn:x\""));
    let statuses: Vec<_> = doc
        .descendants()
        .filter(|e| e.has_tag_name(("DAV:", "status")))
        .map(|e| e.text().unwrap())
        .collect();
    assert_eq!(statuses, ["HTTP/1.1 200 OK", "HTTP/1.1 404 Not Found"]);

    for bad in [
        "/dav/../data/manualhive.db",
        "/dav/%2e%2e/%2e%2e/etc/passwd",
        "/dav/K%C3%BCche%2FOfen",
        "/dav/K%C3%BCche/Ofen%20%26%20Co/Rechnung.pdf",
        "/dav/nope",
        "/dav/%ff",
    ] {
        let (s, ..) = send(
            &app,
            dav("GET", bad, Some(&token)).body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }
    for (depth, xml, want) in [
        (Some("infinity"), "", StatusCode::FORBIDDEN),
        (None, "", StatusCode::FORBIDDEN),
        (Some("0"), "<nope/>", StatusCode::BAD_REQUEST),
        (
            Some("0"),
            "<!DOCTYPE a [<!ENTITY b 'c'>]><propfind xmlns='DAV:'><allprop/></propfind>",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let mut r = dav("PROPFIND", "/dav/", Some(&token));
        if let Some(d) = depth {
            r = r.header("depth", d);
        }
        let (s, ..) = send(&app, r.body(Body::from(xml)).unwrap()).await;
        assert_eq!(s, want, "{depth:?} {xml}");
    }
    app.set(json!({"include_receipts": true})).await;
    assert_eq!(
        hrefs(&app, "/dav/K%C3%BCche/Ofen%20%26%20Co", &token)
            .await
            .len(),
        3
    );
}

#[tokio::test]
async fn dav_shows_the_owners_spaces_only() {
    let app = app();
    app.set(json!({"dav_enabled": true})).await;
    app.doc("Mine", DocType::Manual, None);
    let guest = app.token("guest", Role::Reader, Scope::Webdav);
    app.sql(
        "DELETE FROM space_members WHERE user_id = (SELECT id FROM users WHERE username = 'guest')",
    );
    assert_eq!(hrefs(&app, "/dav/", &guest).await, ["/dav/"]);
    let (s, ..) = send(
        &app,
        dav("GET", "/dav/Inbox/Mine.pdf", Some(&guest))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

// ----------------------------------------------------- local folder --

/// Every file below `root` (without the list) with its content.
fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else if !p.ends_with(LIST) {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, std::fs::read_to_string(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn names(root: &Path) -> Vec<String> {
    tree(root).into_keys().collect()
}

impl App {
    fn share(&self) -> PathBuf {
        let p = self.dir.path().join("share");
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}

#[tokio::test]
async fn the_local_folder_follows_the_library() {
    let app = app();
    let share = app.share();
    std::fs::create_dir_all(share.join("Kitchen")).unwrap();
    std::fs::write(share.join("Kitchen/shopping.txt"), "milk").unwrap();
    let oven = app.device("Oven", "Kitchen");
    let guide = app.doc("Guide", DocType::Manual, Some(oven));
    app.doc("Receipt", DocType::Receipt, Some(oven));
    app.doc("Loose", DocType::Manual, None);
    app.set(json!({"folder": share})).await;

    let s = app.sync(Folder).await;
    assert_eq!(s.error, None);
    assert_eq!(s.report.unwrap().written, 2);
    assert_eq!(
        names(&share),
        [
            "Inbox/Loose.pdf",
            "Kitchen/Oven/Guide.pdf",
            "Kitchen/shopping.txt"
        ]
    );
    // A copy, not a link into the store.
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        std::fs::metadata(share.join("Inbox/Loose.pdf"))
            .unwrap()
            .nlink(),
        1
    );

    // Nothing to do the second time.
    let r = app.sync(Folder).await.report.unwrap();
    assert_eq!((r.files, r.written, r.removed), (2, 0, 0));

    // Renamed (only in case, too), moved, deleted by hand, removed.
    app.sql(&format!(
        "UPDATE documents SET title = 'guide' WHERE id = {guide}"
    ));
    app.sql("UPDATE locations SET name = 'Cellar'");
    std::fs::remove_file(share.join("Inbox/Loose.pdf")).unwrap();
    assert_eq!(app.sync(Folder).await.error, None);
    assert_eq!(
        names(&share),
        [
            "Cellar/Oven/guide.pdf",
            "Inbox/Loose.pdf",
            "Kitchen/shopping.txt"
        ]
    );
    app.sql(&format!("DELETE FROM documents WHERE id = {guide}"));
    app.sync(Folder).await;
    assert_eq!(names(&share), ["Inbox/Loose.pdf", "Kitchen/shopping.txt"]);
    assert!(!share.join("Cellar").exists(), "empty folders go");
}

#[tokio::test]
async fn other_peoples_files_are_left_alone() {
    let app = app();
    let share = app.share();
    std::fs::create_dir_all(share.join("Inbox")).unwrap();
    std::fs::write(share.join("Inbox/A.pdf"), "somebody's own").unwrap();
    // The same file, put there by hand: taken over.
    std::fs::write(share.join("Inbox/B.pdf"), "%PDF-1.4\nB\n%%EOF\n").unwrap();
    // Links lead nowhere.
    let outside = app.dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, share.join("Kitchen")).unwrap();
    app.doc("A", DocType::Manual, None);
    let b = app.doc("B", DocType::Manual, None);
    let oven = app.device("Oven", "Kitchen");
    app.doc("Guide", DocType::Manual, Some(oven));
    app.set(json!({"folder": share})).await;

    let r = app.sync(Folder).await.report.unwrap();
    assert_eq!((r.files, r.written, r.conflicts), (1, 0, 2), "{r:?}");
    assert!(r.problems.iter().any(|p| p.starts_with("Inbox/A.pdf")));
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    app.sql(&format!("DELETE FROM documents WHERE id = {b}"));
    app.sync(Folder).await;
    assert_eq!(
        std::fs::read_to_string(share.join("Inbox/A.pdf")).unwrap(),
        "somebody's own"
    );
    assert!(!share.join("Inbox/B.pdf").exists());

    // A forged list cannot reach outside the folder or at hidden files.
    let victim = app.dir.path().join("victim.pdf");
    std::fs::write(&victim, "x").unwrap();
    let list = share.join(LIST);
    let mut l: Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    let written = json!({"sha256": sha(b"x"), "size": 1, "done": true});
    l["files"]["../victim.pdf"] = written.clone();
    l["files"][victim.to_str().unwrap()] = written;
    std::fs::write(&list, l.to_string()).unwrap();
    assert_eq!(app.sync(Folder).await.error, None);
    assert!(victim.exists());
}

#[tokio::test]
async fn a_run_stops_and_asks_when_the_folder_looks_wrong() {
    use manualhive_server::pdffolder::sync::Pause;
    let app = app();
    let share = app.share();
    for i in 0..12 {
        app.doc(&format!("M{i}"), DocType::Manual, None);
    }
    app.set(json!({"folder": share})).await;
    app.sync(Folder).await;
    assert_eq!(names(&share).len(), 12);

    // The share is not mounted: an empty folder in its place.
    let away = app.dir.path().join("away");
    std::fs::rename(&share, &away).unwrap();
    std::fs::create_dir(&share).unwrap();
    let s = app.sync(Folder).await;
    assert_eq!(s.needs_confirmation, Some(Pause::ListMissing));
    assert_eq!(std::fs::read_dir(&share).unwrap().count(), 0);
    std::fs::remove_dir(&share).unwrap();
    std::fs::rename(&away, &share).unwrap();
    assert_eq!(app.sync(Folder).await.needs_confirmation, None);

    // An old database: most files would go.
    app.sql("DELETE FROM documents WHERE title <> 'M1'");
    let s = app.sync(Folder).await;
    assert_eq!(s.needs_confirmation, Some(Pause::MassRemoval));
    assert_eq!(names(&share).len(), 12);
    let s = app.confirm(Folder).await;
    assert_eq!((s.needs_confirmation, s.error), (None, None));
    assert_eq!(names(&share), ["Inbox/M1.pdf"]);

    // Another Manual Hive keeps this folder.
    app.sql("UPDATE settings SET value = '\"other\"' WHERE key = 'instance_id'");
    let s = app.sync(Folder).await;
    assert_eq!(s.needs_confirmation, Some(Pause::OtherLibrary));
    let r = app.confirm(Folder).await.report.unwrap();
    assert_eq!((r.files, r.conflicts), (1, 0), "taken over");
}

/// The folder is swapped for a link into the data folder after it was set.
#[tokio::test]
async fn a_folder_that_leads_elsewhere_later_is_refused() {
    let app = app();
    let share = app.share();
    app.doc("Guide", DocType::Manual, None);
    app.set(json!({"folder": share})).await;
    let library = app.state.config.data_dir.join("elsewhere");
    std::fs::create_dir(&library).unwrap();
    std::fs::remove_dir_all(&share).unwrap();
    std::os::unix::fs::symlink(&library, &share).unwrap();
    let s = app.sync(Folder).await;
    let error = s.error.expect("refused");
    assert!(
        error.contains("outside Manual Hive's data folder"),
        "{error}"
    );
    assert_eq!(std::fs::read_dir(&library).unwrap().count(), 0);
}

#[tokio::test]
async fn settings_are_checked() {
    let app = app();
    let put = |v: Value| {
        let app = &app;
        async move { app.api(Method::PUT, "/api/settings/pdf-folder", v).await.0 }
    };
    let bad = StatusCode::BAD_REQUEST;
    assert_eq!(put(json!({"folder": "relative"})).await, bad);
    assert_eq!(put(json!({"folder": app.state.config.data_dir})).await, bad);
    assert_eq!(put(json!({"remote_url": "ftp://nas/"})).await, bad);
    assert_eq!(put(json!({"remote_url": "http://u:p@nas/"})).await, bad);
    assert_eq!(
        put(json!({"nope": 1})).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let v = app
        .set(json!({"remote_url": "https://a.example/dav", "remote_username": "me", "remote_password": "s3cret"}))
        .await;
    assert_eq!(v["remote_password_set"], true);
    assert!(!v.to_string().contains("s3cret"));
    // The password never goes to another server by itself.
    assert_eq!(
        put(json!({"remote_url": "https://b.example/dav"})).await,
        bad
    );
    let v = app
        .set(json!({"remote_url": "https://a.example/other"}))
        .await;
    assert_eq!(v["remote_password_set"], true);
    let v = app.set(json!({"remote_url": ""})).await;
    assert_eq!(v["remote_password_set"], false);

    // The watch folder and the PDF folder stay apart, either way round.
    let share = app.share();
    app.set(json!({"folder": share})).await;
    let (s, v) = app
        .api(
            Method::PUT,
            "/api/import/sources/watch",
            json!({"enabled": true, "config": {"dir": share}}),
        )
        .await;
    assert_eq!(s, bad, "{v}");
    let (s, _) = app
        .api(
            Method::POST,
            "/api/pdf-folder/sync",
            json!({"target": "webdav"}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = app
        .api(
            Method::POST,
            "/api/pdf-folder/sync",
            json!({"target": "folder"}),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED);
}

// ---------------------------------------------------- WebDAV server --

#[derive(Default)]
struct Nas {
    /// Path → content; `None` is a folder.
    files: BTreeMap<String, Option<Vec<u8>>>,
    log: Vec<String>,
    redirect: bool,
    full: bool,
}

type Shared = Arc<Mutex<Nas>>;

fn reply(status: u16, body: String) -> Response<Body> {
    Response::builder()
        .status(status)
        .body(Body::from(body))
        .unwrap()
}

/// A small strict WebDAV server (MKCOL without a parent is 409, PUT into
/// a missing folder 409, everything needs the password).
async fn nas(
    State(nas): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response<Body> {
    let mut nas = nas.lock().unwrap();
    let path = uri.path().trim_end_matches('/').to_owned();
    nas.log.push(format!("{method} {path}"));
    let want = base64::engine::general_purpose::STANDARD.encode("me:s3cret");
    if headers
        .get(header::AUTHORIZATION)
        .is_none_or(|a| a != format!("Basic {want}").as_str())
    {
        return reply(401, String::new());
    }
    if nas.redirect {
        return Response::builder()
            .status(301)
            .header(header::LOCATION, "http://127.0.0.1:9/")
            .body(Body::empty())
            .unwrap();
    }
    let parent = path.rsplit_once('/').unwrap().0.to_owned();
    let has_parent = parent.is_empty() || nas.files.get(&parent) == Some(&None);
    match method.as_str() {
        "PROPFIND" => {
            assert_eq!(headers["depth"], "1");
            let Some(own) = nas.files.get(&path) else {
                return reply(404, String::new());
            };
            assert!(own.is_none());
            let mut out = String::from("<d:multistatus xmlns:d=\"DAV:\">");
            for (p, c) in &nas.files {
                if *p != path && p.rsplit_once('/').unwrap().0 != path {
                    continue;
                }
                let (kind, slash) = match c {
                    None => (
                        "<d:resourcetype><d:collection/></d:resourcetype>".into(),
                        "/",
                    ),
                    Some(b) => (
                        format!(
                            "<d:resourcetype/><d:getcontentlength>{}</d:getcontentlength>",
                            b.len()
                        ),
                        "",
                    ),
                };
                out += &format!(
                    "<d:response><d:href>{p}{slash}</d:href><d:propstat><d:prop>{kind}</d:prop>\
                     <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                );
            }
            reply(207, out + "</d:multistatus>")
        }
        "MKCOL" if nas.files.contains_key(&path) => reply(405, String::new()),
        "MKCOL" | "PUT" if !has_parent => reply(409, String::new()),
        "MKCOL" => {
            nas.files.insert(path, None);
            reply(201, String::new())
        }
        "PUT" if nas.full && path.ends_with(".pdf") => reply(507, String::new()),
        "PUT" => {
            nas.files.insert(path, Some(body.to_vec()));
            reply(201, String::new())
        }
        "GET" => match nas.files.get(&path) {
            Some(Some(b)) => reply(200, String::from_utf8_lossy(b).into_owned()),
            _ => reply(404, String::new()),
        },
        "DELETE" => {
            let below = format!("{path}/");
            nas.files
                .retain(|p, _| *p != path && !p.starts_with(&below));
            reply(204, String::new())
        }
        _ => reply(405, String::new()),
    }
}

async fn start_nas() -> (Shared, String) {
    let shared: Shared = Arc::default();
    shared.lock().unwrap().files.insert("/dav".into(), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(nas).with_state(shared.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (shared, format!("http://{addr}/dav/manuals"))
}

fn pdfs(nas: &Shared) -> Vec<String> {
    let nas = nas.lock().unwrap();
    nas.files
        .iter()
        .filter(|(p, c)| c.is_some() && !p.ends_with(LIST))
        .map(|(p, _)| p.clone())
        .collect()
}

#[tokio::test]
async fn the_webdav_server_follows_the_library() {
    let app = app();
    let (nas, url) = start_nas().await;
    let oven = app.device("Ofen #1", "Küche");
    let guide = app.doc("Guide", DocType::Manual, Some(oven));
    app.doc("Loose", DocType::Manual, None);
    app.set(json!({"remote_url": url, "remote_username": "me", "remote_password": "s3cret"}))
        .await;
    let s = app.sync(Webdav).await;
    assert_eq!(s.error, None);
    assert_eq!(s.report.unwrap().written, 2);
    assert_eq!(
        pdfs(&nas),
        [
            "/dav/manuals/Inbox/Loose.pdf",
            "/dav/manuals/K%C3%BCche/Ofen%20%231/Guide.pdf"
        ]
    );
    assert_eq!(
        nas.lock().unwrap().files["/dav/manuals/Inbox/Loose.pdf"].as_deref(),
        Some(&b"%PDF-1.4\nLoose\n%%EOF\n"[..])
    );

    // Unchanged: nothing is sent.
    nas.lock().unwrap().log.clear();
    let r = app.sync(Webdav).await.report.unwrap();
    assert_eq!((r.files, r.written), (2, 0));
    assert!(!nas.lock().unwrap().log.iter().any(|l| l.starts_with("PUT")));

    // Somebody else's file beside ours, and a file that lost its content.
    {
        let mut nas = nas.lock().unwrap();
        nas.files.insert(
            "/dav/manuals/K%C3%BCche/own.txt".into(),
            Some(b"mine".to_vec()),
        );
        nas.files
            .insert("/dav/manuals/Inbox/Loose.pdf".into(), Some(vec![]));
    }
    app.sql(&format!("DELETE FROM documents WHERE id = {guide}"));
    assert_eq!(app.sync(Webdav).await.error, None);
    assert_eq!(
        pdfs(&nas),
        [
            "/dav/manuals/Inbox/Loose.pdf",
            "/dav/manuals/K%C3%BCche/own.txt"
        ]
    );
    assert_eq!(
        nas.lock().unwrap().files["/dav/manuals/Inbox/Loose.pdf"]
            .as_ref()
            .unwrap()
            .len(),
        21
    );
    assert!(
        !nas.lock()
            .unwrap()
            .files
            .contains_key("/dav/manuals/K%C3%BCche/Ofen%20%231")
    );

    // Every request is in the ledger, without the password.
    let entries = outbound::list(&app.conn(), 500, None, None).unwrap();
    let text = serde_json::to_string(&entries).unwrap();
    assert!(text.contains("webdav_sync") && text.contains("MKCOL"));
    assert!(!text.contains("s3cret"));
}

#[tokio::test]
async fn a_webdav_server_that_refuses_is_reported() {
    let app = app();
    let (nas, url) = start_nas().await;
    app.doc("A", DocType::Manual, None);
    app.set(json!({"remote_url": url, "remote_username": "me", "remote_password": "wrong"}))
        .await;
    let s = app.sync(Webdav).await;
    assert!(s.error.unwrap().contains("401"));
    app.set(json!({"remote_password": "s3cret"})).await;
    nas.lock().unwrap().redirect = true;
    let s = app.sync(Webdav).await;
    assert!(s.error.unwrap().contains("redirect"));
    {
        let mut nas = nas.lock().unwrap();
        nas.redirect = false;
        nas.full = true;
    }
    let s = app.sync(Webdav).await;
    assert!(s.error.unwrap().contains("no space"));
    nas.lock().unwrap().full = false;
    assert_eq!(app.sync(Webdav).await.error, None);
    assert_eq!(pdfs(&nas), ["/dav/manuals/Inbox/A.pdf"]);

    // Switched off: nothing leaves.
    outbound::set_features(&app.conn(), &[("webdav_sync".into(), false)]).unwrap();
    nas.lock().unwrap().log.clear();
    let s = app.sync(Webdav).await;
    assert!(s.error.unwrap().contains("switched off"));
    assert!(nas.lock().unwrap().log.is_empty());

    // A password over plain http stays at home.
    outbound::set_features(&app.conn(), &[("webdav_sync".into(), true)]).unwrap();
    app.set(json!({"remote_url": "http://93.184.215.14/dav", "remote_password": "s3cret"}))
        .await;
    let s = app.sync(Webdav).await;
    assert!(s.error.unwrap().contains("https://"));
}
