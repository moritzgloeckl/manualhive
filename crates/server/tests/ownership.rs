//! Ownership: the readable mirror, backup/restore and the static
//! export, against the real router, SQLite file, store, Tantivy index and
//! (for the round trip) the real ingest pipeline and the `manualhive`
//! binary.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::{fixtures, pdf};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::ownership::{backup, export, mirror};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh)");
    false
}

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    admin: String,
}

fn token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn app_in(dir: tempfile::TempDir, admin: &str) -> App {
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    App {
        router: router(state.clone()),
        admin: token(&db, admin, Role::Admin),
        state,
        db,
        dir,
    }
}

fn app() -> App {
    app_in(tempfile::tempdir().unwrap(), "admin")
}

impl App {
    fn data(&self) -> &Path {
        self.dir.path()
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.admin));
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
        };
        (status, json)
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, json) = self.call(method.clone(), path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {json}");
        json
    }

    async fn upload(&self, name: &str, bytes: &[u8]) -> i64 {
        let boundary = "----manualhive-ownership-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/documents")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.admin))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        assert!(res.status().is_success(), "upload {name}: {}", res.status());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["documents"][0]["id"].as_i64().unwrap()
    }

    async fn set_title(&self, doc: i64, title: &str) {
        self.ok(
            Method::PUT,
            &format!("/api/documents/{doc}"),
            Some(json!({"title": title, "doc_type": "manual"})),
        )
        .await;
    }

    async fn location(&self, name: &str, parent: Option<i64>) -> i64 {
        self.ok(
            Method::POST,
            "/api/locations",
            Some(json!({"name": name, "parent_id": parent})),
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn device(&self, body: Value) -> i64 {
        self.ok(Method::POST, "/api/devices", Some(body)).await["id"]
            .as_i64()
            .unwrap()
    }

    async fn link(&self, device: i64, doc: i64) {
        self.ok(
            Method::PUT,
            &format!("/api/devices/{device}/documents/{doc}"),
            None,
        )
        .await;
    }

    fn mirror(&self) -> Option<mirror::Report> {
        self.state.ownership.mirror_if_changed().unwrap()
    }

    /// Adds a receipt or warranty card; returns its JSON.
    async fn attach(&self, device: i64, kind: &str, name: &str, bytes: &[u8]) -> Value {
        let boundary = "----manualhive-attachment-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/devices/{device}/attachments"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.admin))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::CREATED, "attach {name}");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }
}

/// Every file under `root` as a relative path with `/` separators
/// (symlinks included, not followed).
fn tree(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let ft = e.file_type().unwrap();
            if ft.is_dir() {
                walk(root, &e.path(), out);
            } else {
                let rel = e.path().strip_prefix(root).unwrap().to_owned();
                out.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

fn store_path(db: &Database, data: &Path, doc: i64) -> PathBuf {
    let conn = db.connect().unwrap();
    let d = manualhive_db::documents::get(&conn, doc).unwrap();
    manualhive_core::store::path_for(&data.join("store"), &d.sha256).unwrap()
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (std::fs::metadata(a).unwrap(), std::fs::metadata(b).unwrap());
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[tokio::test]
async fn mirror_paths_are_sanitized_and_follow_changes() {
    let app = app();
    let lib = app.data().join("library");

    // Hostile and colliding names everywhere.
    let kitchen = app.location("Kitchen", None).await;
    let evil_loc = app.location("../../etc", None).await;
    let dish = app
        .device(json!({"name": "Dishwasher", "brand": "Bosch", "model": "SMV4HCX48E", "location_id": kitchen}))
        .await;
    let evil = app
        .device(json!({"name": "x", "brand": "../Evil", "model": "\u{0}a/b\\c:CON", "location_id": evil_loc}))
        .await;
    let twin = app
        .device(json!({"name": "Second dishwasher", "brand": "BOSCH", "model": "smv4hcx48e", "location_id": kitchen}))
        .await;
    let loose = app.device(json!({"name": "CON"})).await;

    let manual = app.upload("manual.pdf", &fixtures::numbered_pdf(1)).await;
    app.set_title(manual, "Instructions for use").await;
    let manual2 = app.upload("other.pdf", &fixtures::numbered_pdf(2)).await;
    app.set_title(manual2, "instructions FOR use.pdf").await;
    let hostile = app.upload("h.pdf", &fixtures::numbered_pdf(3)).await;
    app.set_title(hostile, "../../../tmp/pwned\u{202e}fdp.exe")
        .await;
    let inbox = app.upload(".hidden.pdf", &fixtures::numbered_pdf(4)).await;
    app.link(dish, manual).await;
    app.link(dish, manual2).await;
    app.link(twin, manual).await;
    app.link(evil, hostile).await;

    let r = app.mirror().expect("first sync runs");
    assert_eq!(r.missing, 0);
    let files = tree(&lib);
    let expected: BTreeSet<String> = [
        ".manualhive-mirror.json",
        "README.txt",
        "Kitchen/Bosch SMV4HCX48E/device.json",
        "Kitchen/Bosch SMV4HCX48E/Instructions for use.pdf",
        "Kitchen/Bosch SMV4HCX48E/instructions FOR use (2).pdf",
        "Kitchen/Bosch smv4hcx48e (2)/device.json",
        "Kitchen/Bosch smv4hcx48e (2)/Instructions for use.pdf",
        "_.._etc/_Evil a_b_c_CON/device.json",
        "_.._etc/_Evil a_b_c_CON/_.._.._tmp_pwnedfdp.exe.pdf",
        "No location/_CON/device.json",
        "Inbox/hidden.pdf",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(files, expected);
    assert_eq!(r.files, expected.len() - 1, "manifest not counted");
    // Nothing escaped the mirror.
    for f in &files {
        assert!(
            !f.split('/').any(|s| s == ".." || s == "." || s.is_empty()),
            "{f}"
        );
    }
    assert!(!app.data().join("etc").exists());
    assert!(!app.data().join("tmp/pwned").exists());

    // Hard links to the stored originals, and a readable device.json.
    let in_mirror = lib.join("Kitchen/Bosch SMV4HCX48E/Instructions for use.pdf");
    let original = store_path(&app.db, app.data(), manual);
    assert_eq!(
        std::fs::read(&in_mirror).unwrap(),
        std::fs::read(&original).unwrap()
    );
    #[cfg(unix)]
    assert!(same_inode(&in_mirror, &original));
    let dj: Value = serde_json::from_slice(
        &std::fs::read(lib.join("Kitchen/Bosch SMV4HCX48E/device.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(dj["name"], "Dishwasher");
    assert_eq!(dj["brand"], "Bosch");
    assert_eq!(dj["location"], "Kitchen");
    assert_eq!(dj["documents"][0]["file"], "Instructions for use.pdf");
    assert_eq!(dj["documents"][1]["file"], "instructions FOR use (2).pdf");
    let _ = loose;

    // Unchanged library: no work at all.
    assert_eq!(app.mirror(), None);

    // Renames (location, device, document), an unlink, and strays.
    let sub = app.location("Under sink", Some(kitchen)).await;
    app.ok(
        Method::PUT,
        &format!("/api/locations/{kitchen}"),
        Some(json!({"name": "Küche"})),
    )
    .await;
    app.ok(
        Method::PUT,
        &format!("/api/devices/{dish}"),
        Some(json!({"name": "Dishwasher", "brand": "Bosch", "model": "SMV6", "location_id": sub})),
    )
    .await;
    app.set_title(manual2, "Quick guide").await;
    app.ok(
        Method::DELETE,
        &format!("/api/devices/{evil}/documents/{hostile}"),
        None,
    )
    .await;
    std::fs::write(lib.join("Kitchen/stray.txt"), b"x").unwrap();
    std::fs::create_dir_all(lib.join("Old/Deep")).unwrap();
    std::fs::write(lib.join("Old/Deep/file.pdf"), b"x").unwrap();
    let victim = app.data().join("victim.txt");
    std::fs::write(&victim, b"keep me").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(app.data(), lib.join("Inbox/link-to-data")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&victim, lib.join("README.txt.lnk")).unwrap();

    let r = app.mirror().expect("changes are synced");
    assert!(r.removed >= 4, "{r:?}");
    let files = tree(&lib);
    let expected: BTreeSet<String> = [
        ".manualhive-mirror.json",
        "README.txt",
        "Küche/Bosch smv4hcx48e/device.json",
        "Küche/Bosch smv4hcx48e/Instructions for use.pdf",
        "Küche - Under sink/Bosch SMV6/device.json",
        "Küche - Under sink/Bosch SMV6/Instructions for use.pdf",
        "Küche - Under sink/Bosch SMV6/Quick guide.pdf",
        "_.._etc/_Evil a_b_c_CON/device.json",
        "No location/_CON/device.json",
        "Inbox/hidden.pdf",
        "Inbox/_.._.._tmp_pwnedfdp.exe.pdf",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(files, expected);
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep me");
    assert!(app.data().join("store").is_dir());
    let _ = inbox;

    // A document deleted from the library leaves the mirror.
    app.ok(Method::DELETE, &format!("/api/documents/{inbox}"), None)
        .await;
    app.mirror().expect("delete is synced");
    assert!(!lib.join("Inbox/hidden.pdf").exists());
}

#[tokio::test]
async fn export_api_runs_in_the_background_and_writes_a_static_site() {
    let app = app();
    let kitchen = app.location("Kitchen <script>", None).await;
    let dev = app
        .device(json!({"name": "Dish<b>washer</b> & \"co\"", "brand": "Bosch", "model": "SMV4", "location_id": kitchen}))
        .await;
    let doc = app.upload("manual.pdf", &fixtures::numbered_pdf(2)).await;
    app.set_title(doc, "Manual <img src=x onerror=alert(1)> #1?")
        .await;
    app.link(dev, doc).await;
    let loose = app.upload("loose.pdf", &fixtures::numbered_pdf(3)).await;
    {
        let conn = app.db.connect().unwrap();
        manualhive_search::fixtures::add_page(
            &conn,
            doc,
            1,
            "Error E24: drain blocked. </script><script>alert(1)</script>",
            "en",
            false,
        );
    }

    // Readers may not export.
    let reader = token(&app.db, "rd", Role::Reader);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/export")
        .header(header::AUTHORIZATION, format!("Bearer {reader}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let (status, body) = app.call(Method::POST, "/api/export", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["started"], true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        let s = app.ok(Method::GET, "/api/export", None).await;
        if s["running"] == false && s["last_finished_at"].is_i64() {
            break s;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "export did not finish: {s}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(status["last_error"], Value::Null, "{status}");
    assert!(status["last_success_at"].is_i64());
    // Private annotations stay out unless an admin ticks the box.
    assert_eq!(status["include_private_annotations"], false);
    assert_eq!(status["last_report"]["private_annotations"], false);
    assert_eq!(status["last_report"]["documents"], 2);
    assert_eq!(status["last_report"]["pages"], 1);

    let root = app.data().join("export");
    let files = tree(&root);
    assert!(files.contains("index.html"), "{files:?}");
    assert!(files.contains("assets/index.js"));
    assert!(files.contains("assets/search.js"));
    assert!(files.contains(&format!("devices/device-{dev}.html")));
    // Every stored file is in the export, byte for byte.
    for id in [doc, loose] {
        let original = std::fs::read(store_path(&app.db, app.data(), id)).unwrap();
        let found = files
            .iter()
            .filter(|f| f.starts_with(&format!("files/{id}-")))
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{files:?}");
        assert_eq!(std::fs::read(root.join(found[0])).unwrap(), original);
    }
    assert!(files.contains(&format!(
        "files/{doc}-Manual _img src=x onerror=alert(1)_ #1_.pdf"
    )));

    // The choice is saved with the next export; bad options are refused.
    let (status, body) = app
        .call(
            Method::POST,
            "/api/export",
            Some(json!({"include_private_annotations": "yes"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = app
        .call(
            Method::POST,
            "/api/export",
            Some(json!({"include_private_annotations": true})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["include_private_annotations"], true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let s = app.ok(Method::GET, "/api/export", None).await;
        if s["running"] == false && s["last_report"]["private_annotations"] == true {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{s}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // User text is escaped; links are relative.
    let index = std::fs::read_to_string(root.join("index.html")).unwrap();
    let device = std::fs::read_to_string(root.join(format!("devices/device-{dev}.html"))).unwrap();
    for html in [&index, &device] {
        assert!(!html.contains("<b>washer"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(!html.contains("Kitchen <script>"), "{html}");
        for attr in ["href=\"", "src=\""] {
            for part in html.split(attr).skip(1) {
                let url = &part[..part.find('"').unwrap()];
                assert!(
                    !url.starts_with('/')
                        && !url.contains("://")
                        && !url.starts_with("javascript:"),
                    "absolute or unsafe link {url:?}"
                );
            }
        }
    }
    assert!(index.contains("Dish&lt;b&gt;washer&lt;/b&gt; &amp; &quot;co&quot;"));
    assert!(device.contains(&format!(
        "href=\"../files/{doc}-Manual%20_img%20src%3Dx%20onerror%3Dalert%281%29_%20%231_.pdf\""
    )));
    // The search index is a plain script that only assigns data.
    let js = std::fs::read_to_string(root.join("assets/index.js")).unwrap();
    let json = js
        .strip_prefix("window.MH_INDEX = ")
        .and_then(|s| s.strip_suffix(";\n"))
        .unwrap();
    let index: Value = serde_json::from_str(json).unwrap();
    assert_eq!(index["pages"][0][1], 1);
    assert!(index["pages"][0][3].as_str().unwrap().contains("E24"));
    assert_eq!(
        index["devices"][0]["u"],
        format!("devices/device-{dev}.html")
    );

    // A second export replaces the first; nothing is left behind.
    app.ok(Method::DELETE, &format!("/api/documents/{loose}"), None)
        .await;
    let r = export::run(app.data(), &app.db).unwrap();
    assert_eq!(r.documents, 1);
    assert!(
        !tree(&root)
            .iter()
            .any(|f| f.starts_with(&format!("files/{loose}-")))
    );
    assert!(!app.data().join("export.tmp").exists());
    assert!(!app.data().join("export.old").exists());
}

fn bin(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .args(args)
        .env_remove("MANUALHIVE_DATA")
        .output()
        .unwrap()
}

/// Summary of a library to compare across a backup round trip.
fn summary(db: &Database) -> Value {
    let conn = db.connect().unwrap();
    let devices: Vec<Value> = manualhive_db::devices::all(&conn)
        .unwrap()
        .into_iter()
        .map(|d| json!([d.id, d.name, d.model, d.location_id, d.brand_id, d.serial]))
        .collect();
    let docs: Vec<Value> = manualhive_db::documents::all(&conn)
        .unwrap()
        .into_iter()
        .map(|d| json!([d.id, d.sha256, d.title, d.status.as_str(), d.page_count]))
        .collect();
    let mut labels: Vec<Value> = manualhive_db::labels::list(&conn)
        .unwrap()
        .into_iter()
        .map(|l| json!([l.id, l.target, l.device_id, l.pin_id, l.page_no, l.caption]))
        .collect();
    labels.sort_by_key(|v| v.to_string());
    let vectors: (i64, String) = conn
        .query_row(
            "SELECT count(*), coalesce(group_concat(chunk_id || ':' || model || ':' || hex(vec)), '')
             FROM (SELECT * FROM ai_vectors ORDER BY chunk_id)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    json!({
        "devices": devices,
        "documents": docs,
        "links": manualhive_db::documents::all_links(&conn).unwrap(),
        "labels": labels,
        "vectors": [vectors.0, vectors.1],
    })
}

async fn hits(app: &App, q: &str) -> Vec<(i64, i64)> {
    let v = app
        .ok(Method::GET, &format!("/api/search?q={q}"), None)
        .await;
    v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["document"]["id"].as_i64().unwrap(),
                h["page"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn backup_then_restore_reproduces_the_library_and_search() {
    if !pdfium_or_skip("backup_then_restore_reproduces_the_library_and_search") {
        return;
    }
    let app = app();
    let loc = app.location("Laundry", None).await;
    let dev = app
        .device(json!({"name": "Washer", "brand": "Miele", "model": "WM-1000", "serial": "S/N 1", "location_id": loc}))
        .await;
    let doc = app.upload("manual.pdf", &fixtures::manual_pdf()).await;
    app.link(dev, doc).await;
    let image = app
        .upload(
            "receipt.png",
            &fixtures::sample_image_bytes(40, 30, image::ImageFormat::Png),
        )
        .await;
    let _ = image;
    let state = app.state.clone();
    tokio::task::spawn_blocking(move || {
        state.ingest.run_until_idle().unwrap();
        state.search.sync().unwrap();
    })
    .await
    .unwrap();
    // Stickers: one on the device, one on a pinned page.
    let pin = app
        .ok(
            Method::POST,
            &format!("/api/devices/{dev}/pins"),
            Some(json!({"document_id": doc, "page_no": 2, "title": "Error codes"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    app.ok(
        Method::POST,
        "/api/labels",
        Some(json!({"id": "ABCD", "device_id": dev})),
    )
    .await;
    app.ok(
        Method::POST,
        "/api/labels",
        Some(json!({"id": "WXYZ", "pin_id": pin, "caption": "Codes"})),
    )
    .await;
    let queries = ["Fehlercodes", "E24", "instructions", "appareil"];
    let mut before = Vec::new();
    for q in queries {
        let h = hits(&app, q).await;
        assert!(!h.is_empty(), "{q} finds something before the backup");
        before.push(h);
    }
    // Hybrid search's chunks and vectors are in the database: the
    // backup keeps them (decided over re-embedding on restore).
    {
        let mut conn = app.db.connect().unwrap();
        assert!(manualhive_db::embeddings::chunk_pending_pages(&mut conn, 1000).unwrap() > 0);
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM ai_chunks")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let vectors: Vec<manualhive_db::embeddings::NewVector> = ids
            .iter()
            .map(|id| manualhive_db::embeddings::NewVector {
                chunk_id: *id,
                scale: 0.01,
                bytes: vec![(*id % 100) as u8; 8],
            })
            .collect();
        manualhive_db::embeddings::store_vectors(&mut conn, "1/m", &vectors).unwrap();
    }
    manualhive_db::sessions::create(&app.db.connect().unwrap(), "old-session", 1, i64::MAX, None)
        .unwrap();
    let expected = summary(&app.db);

    // Backup while the "server" (this app, holding the index) is live.
    let tmp = tempfile::tempdir().unwrap();
    let zip = tmp.path().join("backup.zip");
    let out = bin(&[
        "backup",
        "--data",
        app.data().to_str().unwrap(),
        "--out",
        zip.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 devices, 2 documents, 2 files"));
    // Never overwrites an existing file.
    let out = bin(&[
        "backup",
        "--data",
        app.data().to_str().unwrap(),
        "--out",
        zip.to_str().unwrap(),
    ]);
    assert!(!out.status.success());

    // The archive: manifest, metadata, database, store; nothing derived.
    {
        let mut a = zip::ZipArchive::new(std::fs::File::open(&zip).unwrap()).unwrap();
        let names: BTreeSet<String> = (0..a.len())
            .map(|i| a.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        assert!(names.contains("manifest.json") && names.contains("manualhive.db"));
        assert!(names.contains("metadata.json"));
        assert_eq!(names.iter().filter(|n| n.starts_with("store/")).count(), 2);
        assert!(
            !names
                .iter()
                .any(|n| n.starts_with("index/") || n.starts_with("cache/"))
        );
        let mut m = String::new();
        std::io::Read::read_to_string(&mut a.by_name("manifest.json").unwrap(), &mut m).unwrap();
        let m: Value = serde_json::from_str(&m).unwrap();
        assert_eq!(m["format"], "manualhive-backup");
        assert_eq!(m["format_version"], 1);
        assert_eq!(m["documents"], 2);
    }

    // Restore refuses a non-empty directory (the live one included).
    let out = bin(&[
        "restore",
        zip.to_str().unwrap(),
        "--data",
        app.data().to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not empty"));
    let busy = tmp.path().join("busy");
    std::fs::create_dir(&busy).unwrap();
    std::fs::write(busy.join(".keep"), b"").unwrap();
    let out = bin(&[
        "restore",
        zip.to_str().unwrap(),
        "--data",
        busy.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert_eq!(std::fs::read_dir(&busy).unwrap().count(), 1);

    // Restore into an empty directory.
    let target = tempfile::tempdir().unwrap();
    let out = bin(&[
        "restore",
        zip.to_str().unwrap(),
        "--data",
        target.path().to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Every share link of the backup is revoked; with none in the
    // backup, the CLI does not mention them.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("Revoked"), "{stdout}");
    // A backup can predate a sign-out or revocation: nobody stays signed
    // in, and the tokens that work again are named.
    assert!(
        stdout.contains("These API tokens work again") && stdout.contains(": t"),
        "{stdout}"
    );
    let restored = app_in(target, "admin2");
    let sessions: i64 = restored
        .db
        .connect()
        .unwrap()
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 0);
    assert_eq!(summary(&restored.db), expected);
    assert!(
        !restored.state.search.is_rebuilding(),
        "the index was rebuilt by restore"
    );
    for (q, want) in queries.iter().zip(&before) {
        assert_eq!(&hits(&restored, q).await, want, "{q}");
    }
    // Restored files are byte-identical.
    for id in [doc, image] {
        assert_eq!(
            std::fs::read(store_path(&restored.db, restored.data(), id)).unwrap(),
            std::fs::read(store_path(&app.db, app.data(), id)).unwrap()
        );
    }
}

/// Writes a ZIP with the given `(name, bytes)` entries.
fn zip_with(path: &Path, entries: &[(&str, &[u8])]) {
    let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (name, bytes) in entries {
        w.start_file(*name, opts).unwrap();
        std::io::Write::write_all(&mut w, bytes).unwrap();
    }
    w.finish().unwrap();
}

#[test]
fn restore_rejects_hostile_or_broken_archives() {
    // A real (empty) backup to take valid parts from.
    let src = tempfile::tempdir().unwrap();
    Database::open_in_dir(src.path()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let good = tmp.path().join("good.zip");
    backup::create(src.path(), &good).unwrap();
    let mut a = zip::ZipArchive::new(std::fs::File::open(&good).unwrap()).unwrap();
    let read = |a: &mut zip::ZipArchive<std::fs::File>, n: &str| {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut a.by_name(n).unwrap(), &mut v).unwrap();
        v
    };
    let manifest = read(&mut a, "manifest.json");
    let db = read(&mut a, "manualhive.db");
    let content = b"%PDF-1.4 not really";
    let sha: String = <sha2::Sha256 as sha2::Digest>::digest(content)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let wrong_sha = format!("{}{}", &sha[..2], "0".repeat(62));
    let newer = String::from_utf8(manifest.clone())
        .unwrap()
        .replace("\"format_version\": 1", "\"format_version\": 99");

    type Entries = Vec<(String, Vec<u8>)>;
    let cases: Vec<(&str, Entries, &str)> = vec![
        (
            "traversal",
            vec![
                ("manifest.json".into(), manifest.clone()),
                ("manualhive.db".into(), db.clone()),
                ("../evil.txt".into(), b"x".to_vec()),
            ],
            "unexpected entry",
        ),
        (
            "absolute",
            vec![
                ("manifest.json".into(), manifest.clone()),
                ("manualhive.db".into(), db.clone()),
                ("/tmp/evil.txt".into(), b"x".to_vec()),
            ],
            "unexpected entry",
        ),
        (
            "hash mismatch",
            vec![
                ("manifest.json".into(), manifest.clone()),
                ("manualhive.db".into(), db.clone()),
                (
                    format!("store/sha256/{}/{wrong_sha}", &sha[..2]),
                    content.to_vec(),
                ),
            ],
            "does not match its hash",
        ),
        (
            "no manifest",
            vec![("manualhive.db".into(), db.clone())],
            "manifest.json is missing",
        ),
        (
            "newer format",
            vec![
                ("manifest.json".into(), newer.into_bytes()),
                ("manualhive.db".into(), db.clone()),
            ],
            "newer than this build",
        ),
        (
            "not a database",
            vec![
                ("manifest.json".into(), manifest.clone()),
                ("manualhive.db".into(), b"garbage garbage garbage".to_vec()),
            ],
            "manualhive.db",
        ),
    ];
    for (what, entries, msg) in cases {
        let path = tmp.path().join(format!("{what}.zip"));
        let refs: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        zip_with(&path, &refs);
        let target = tmp
            .path()
            .join(format!("target-{}", what.replace(' ', "-")));
        let err = backup::restore(&path, &target).unwrap_err().to_string();
        assert!(err.contains(msg), "{what}: {err}");
        assert!(
            !target.exists(),
            "{what}: a failed restore leaves nothing behind"
        );
        assert!(!tmp.path().join("evil.txt").exists());
    }

    // An existing empty target is kept (emptied again) on failure.
    let target = tmp.path().join("empty");
    std::fs::create_dir(&target).unwrap();
    let path = tmp.path().join("traversal.zip");
    assert!(backup::restore(&path, &target).is_err());
    assert!(target.is_dir());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);

    // The good one restores.
    let target = tmp.path().join("ok");
    let r = backup::restore(&good, &target).unwrap();
    assert_eq!(r.documents, 0);
    assert!(target.join("manualhive.db").is_file());
}

#[test]
fn backup_refuses_a_directory_without_a_database() {
    let tmp = tempfile::tempdir().unwrap();
    let err = backup::create(tmp.path(), &tmp.path().join("b.zip")).unwrap_err();
    assert!(err.to_string().contains("no database"), "{err}");
}

#[test]
fn the_server_keeps_the_mirror_in_the_background() {
    use std::io::BufRead;
    let data = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .env("MANUALHIVE_PORT", "0")
        .env("MANUALHIVE_BIND", "127.0.0.1")
        .env("MANUALHIVE_DATA", data.path())
        .env("RUST_LOG", "warn")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.starts_with("manualhive listening on"), "{line:?}");
    let readme = data.path().join("library/README.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !readme.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(readme.is_file(), "the mirror task ran at start");
}

#[tokio::test]
async fn a_missing_export_is_due_even_after_a_recent_success() {
    let app = app();
    let conn = app.db.connect().unwrap();
    // A restored data directory: the last success is recent, but there is
    // no export on disk.
    manualhive_db::settings::set(
        &conn,
        manualhive_server::ownership::LAST_EXPORT_KEY,
        &manualhive_db::now_ms(),
    )
    .unwrap();
    assert!(app.state.ownership.export_due());
    let index = app.dir.path().join(export::EXPORT_DIR).join("index.html");
    std::fs::create_dir_all(index.parent().unwrap()).unwrap();
    std::fs::write(&index, "<!doctype html>").unwrap();
    assert!(!app.state.ownership.export_due());
}

/// Receipts and warranty cards are in the readable mirror (next to
/// the device's documents, listed in device.json) and in the static export
/// (files/ plus a list on the device page).
#[tokio::test]
async fn receipts_and_warranty_cards_are_in_the_mirror_and_the_export() {
    let app = app();
    let kitchen = app.location("Kitchen", None).await;
    let dev = app
        .device(json!({"name": "Dishwasher", "brand": "Bosch", "model": "SMV4", "location_id": kitchen}))
        .await;
    let doc = app.upload("manual.pdf", &fixtures::numbered_pdf(1)).await;
    app.set_title(doc, "Manual").await;
    app.link(dev, doc).await;
    let receipt = app
        .attach(dev, "receipt", "Kassenbon.pdf", &fixtures::numbered_pdf(5))
        .await;
    let card = app
        .attach(
            dev,
            "warranty_card",
            "../card.pdf",
            &fixtures::numbered_pdf(6),
        )
        .await;
    let store = |sha: &Value| {
        manualhive_core::store::path_for(&app.data().join("store"), sha.as_str().unwrap()).unwrap()
    };

    // The mirror.
    let report = app.mirror().expect("first sync runs");
    assert_eq!(report.missing, 0);
    let lib = app.data().join("library");
    let base = "Kitchen/Bosch SMV4";
    let files = tree(&lib);
    assert!(files.contains(&format!("{base}/Manual.pdf")), "{files:?}");
    let receipt_file = format!("{base}/Receipt - Kassenbon.pdf");
    assert!(files.contains(&receipt_file), "{files:?}");
    let card_file = files
        .iter()
        .find(|f| f.starts_with(&format!("{base}/Warranty card - ")))
        .unwrap_or_else(|| panic!("{files:?}"))
        .clone();
    assert!(!card_file[base.len() + 1..].contains('/'), "{card_file}");
    assert!(same_inode(
        &lib.join(&receipt_file),
        &store(&receipt["sha256"])
    ));
    assert!(same_inode(&lib.join(&card_file), &store(&card["sha256"])));
    let json: Value =
        serde_json::from_slice(&std::fs::read(lib.join(format!("{base}/device.json"))).unwrap())
            .unwrap();
    let atts = json["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 2);
    assert_eq!(atts[0]["kind"], "receipt");
    assert_eq!(atts[0]["file"], "Receipt - Kassenbon.pdf");
    assert_eq!(atts[0]["original_filename"], "Kassenbon.pdf");
    assert_eq!(atts[1]["kind"], "warranty_card");

    // The export.
    let r = export::run(app.data(), &app.db).unwrap();
    assert_eq!((r.documents, r.attachments, r.missing), (1, 2, 0));
    let root = app.data().join("export");
    let files = tree(&root);
    let receipt_id = receipt["id"].as_i64().unwrap();
    let exported = format!("files/a{receipt_id}-Kassenbon.pdf");
    assert!(files.contains(&exported), "{files:?}");
    assert_eq!(
        std::fs::read(root.join(&exported)).unwrap(),
        fixtures::numbered_pdf(5)
    );
    let page = std::fs::read_to_string(root.join(format!("devices/device-{dev}.html"))).unwrap();
    assert!(page.contains("Receipts and warranty cards"), "{page}");
    assert!(page.contains(&format!("href=\"../files/a{receipt_id}-Kassenbon.pdf\"")));
    assert!(page.contains("Warranty card"));

    // Deleting the receipt takes it out of both.
    app.ok(
        Method::DELETE,
        &format!("/api/attachments/{receipt_id}"),
        None,
    )
    .await;
    app.mirror().expect("the plan changed");
    assert!(!tree(&lib).contains(&receipt_file));
    let r = export::run(app.data(), &app.db).unwrap();
    assert_eq!(r.attachments, 1);
    assert!(!tree(&root).contains(&exported));
}
