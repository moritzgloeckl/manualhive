//! Nameplate photos → devices against the real router, a real SQLite
//! file, a real content store, the real ingest pipeline (tesseract) and
//! generated nameplate photos: upload many, drafts read in the background,
//! accept / merge / discard, drafts surviving a restart, metadata stripped
//! from stored photos, roles and CSRF.

use std::io::{Cursor, Read};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::{fixtures, ocr, pdf};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    reader: String,
    editor: String,
}

fn token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn state_for(dir: &std::path::Path) -> (AppState, Database) {
    let config = Config {
        data_dir: dir.to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    (AppState::new(config, db.clone()).unwrap(), db)
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let (state, db) = state_for(dir.path());
    App {
        router: router(state.clone()),
        state,
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        db,
        dir,
    }
}

fn tools_or_skip(test: &str) -> bool {
    if pdf::available() && ocr::tesseract().is_some() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1")
        || std::env::var("MANUALHIVE_REQUIRE_TESSERACT").as_deref() == Ok("1")
    {
        panic!("{test}: PDFium and tesseract are required but not found");
    }
    eprintln!("SKIPPED {test}: PDFium or tesseract not found");
    false
}

struct Reply {
    status: StatusCode,
    content_type: String,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        if self.bytes.is_empty() {
            return Value::Null;
        }
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&self.bytes)))
    }
}

enum As<'a> {
    Anonymous,
    Bearer(&'a str),
    Cookie(&'a str, bool),
}

enum Payload {
    None,
    Json(Value),
    Multipart(String, Vec<u8>),
}

fn multipart(files: &[(&str, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "----manualhive-p2-9-boundary";
    let mut body = Vec::new();
    for (name, bytes) in files {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
                 filename=\"{name}\"\r\nContent-Type: image/jpeg\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

impl App {
    async fn send(&self, method: Method, path: &str, who: As<'_>, body: Payload) -> Reply {
        send(&self.router, method, path, who, body).await
    }

    async fn read(&self, path: &str) -> Reply {
        self.send(Method::GET, path, As::Bearer(&self.reader), Payload::None)
            .await
    }

    async fn edit(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let body = body.map_or(Payload::None, Payload::Json);
        self.send(method, path, As::Bearer(&self.editor), body)
            .await
    }

    async fn upload(&self, files: &[(&str, &[u8])]) -> Reply {
        let (ct, body) = multipart(files);
        self.send(
            Method::POST,
            "/api/nameplates",
            As::Bearer(&self.editor),
            Payload::Multipart(ct, body),
        )
        .await
    }

    fn store_has(&self, sha: &str) -> bool {
        manualhive_core::store::path_for(&self.dir.path().join("store"), sha)
            .is_some_and(|p| p.is_file())
    }

    /// Runs the queued nameplate jobs (the binary's workers do this).
    fn run_jobs(&self) {
        let ingest = self.state.ingest.clone();
        std::thread::spawn(move || ingest.run_until_idle().unwrap())
            .join()
            .unwrap();
    }

    fn editor_session(&self) -> String {
        let conn = self.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, "cookie-ed", None, "x", Role::Editor).unwrap();
        let secret = "an-editor-session-secret-for-p2-9";
        manualhive_db::sessions::create(
            &conn,
            &hash_token(secret),
            u.id,
            manualhive_db::now_ms() + 3_600_000,
            None,
        )
        .unwrap();
        format!("mh_session={secret}")
    }
}

async fn send(router: &Router, method: Method, path: &str, who: As<'_>, body: Payload) -> Reply {
    let mut req = Request::builder().method(method).uri(path);
    req = match who {
        As::Anonymous => req.header(CSRF_HEADER, "1"),
        As::Bearer(t) => req.header(header::AUTHORIZATION, format!("Bearer {t}")),
        As::Cookie(c, csrf) => {
            let r = req.header(header::COOKIE, c);
            if csrf { r.header(CSRF_HEADER, "1") } else { r }
        }
    };
    let body = match body {
        Payload::None => Body::empty(),
        Payload::Json(v) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        Payload::Multipart(ct, bytes) => {
            req = req.header(header::CONTENT_TYPE, ct);
            Body::from(bytes)
        }
    };
    let res = router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        status,
        content_type,
        bytes,
    }
}

/// A JPEG carrying an EXIF segment with a GPS position.
fn jpeg_with_gps() -> Vec<u8> {
    let img = image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([(x * 4) as u8, (y * 5) as u8, 128])
    });
    let mut plain = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut plain, image::ImageFormat::Jpeg)
        .unwrap();
    let plain = plain.into_inner();
    let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
    tiff.extend_from_slice(&[0, 1]);
    tiff.extend_from_slice(&[0x88, 0x25, 0, 4, 0, 0, 0, 1, 0, 0, 0, 26]);
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    tiff.extend_from_slice(&[0, 1]);
    tiff.extend_from_slice(&[0x00, 0x01, 0, 2, 0, 0, 0, 2, b'N', 0, 0, 0]);
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    let mut app1 = b"Exif\x00\x00".to_vec();
    app1.extend_from_slice(&tiff);
    let len = u16::try_from(app1.len() + 2).unwrap();
    let mut out = plain[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&plain[2..]);
    out
}

fn unzip_names(bytes: &[u8]) -> Vec<String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut f = zip.by_index(i).unwrap();
            let mut sink = Vec::new();
            f.read_to_end(&mut sink).unwrap();
            f.name().unwrap().to_string()
        })
        .collect()
}

fn draft_by_name<'a>(list: &'a Value, file: &str) -> &'a Value {
    list["drafts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["filename"] == file)
        .unwrap_or_else(|| panic!("no draft for {file}: {list}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn gallery_import_accept_merge_and_discard() {
    if !tools_or_skip("gallery_import_accept_merge_and_discard") {
        return;
    }
    let app = app();
    let plates = fixtures::nameplates().unwrap();
    let (bosch, miele, siemens) = (&plates[0], &plates[1], &plates[3]);

    // An existing Bosch dishwasher, saved with another model spelling.
    let r = app
        .edit(
            Method::POST,
            "/api/devices",
            Some(json!({"name": "Dishwasher", "brand": "BOSCH", "model": "smv4hcx48e"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let existing = r.json()["id"].as_i64().unwrap();
    let loc = app
        .edit(
            Method::POST,
            "/api/locations",
            Some(json!({"name": "Laundry"})),
        )
        .await
        .json()["id"]
        .as_i64()
        .unwrap();

    // Three photos and one file that is not a photo, in one request.
    let r = app
        .upload(&[
            (bosch.name, &bosch.jpeg),
            (miele.name, &miele.jpeg),
            ("notes.txt", b"not a photo at all"),
            (siemens.name, &siemens.jpeg),
        ])
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let up = r.json();
    assert_eq!(up["drafts"].as_array().unwrap().len(), 3);
    assert_eq!(up["rejected"][0]["filename"], "notes.txt");
    assert_eq!(up["drafts"][0]["status"], "pending");
    // The same photo again is the same draft (200).
    let r = app.upload(&[(bosch.name, &bosch.jpeg)]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["drafts"][0]["id"], up["drafts"][0]["id"]);

    app.run_jobs();
    let list = app.read("/api/nameplates").await.json();
    assert_eq!(list["ocr_available"], true);
    let b = draft_by_name(&list, bosch.name);
    assert_eq!(b["status"], "ready", "{b}");
    assert_eq!(b["brand"], "Bosch");
    assert_eq!(b["model"], "SMV4HCX48E/01");
    assert_eq!(b["serial"], "450123987");
    assert_eq!(b["production_date"], "2019-12");
    // Matches the existing device via normalize_model.
    assert_eq!(b["matches"][0]["id"], existing);
    assert_eq!(b["matches"][0]["brand"], "BOSCH");
    let s = draft_by_name(&list, siemens.name);
    assert!(matches!(s["rotation"].as_i64(), Some(90 | 270)), "{s}");
    assert_eq!(s["model"], "WM14N2G1/24");
    let m = draft_by_name(&list, miele.name);
    assert_eq!(m["matches"].as_array().unwrap().len(), 0);

    // The stored photo is a JPEG.
    let r = app
        .read(&format!("/api/nameplates/{}/photo", b["id"]))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.content_type, "image/jpeg");

    // Merge the Bosch photo into the existing device: missing serial filled,
    // existing model kept, photo attached.
    let r = app
        .edit(
            Method::POST,
            &format!("/api/nameplates/{}/merge", b["id"]),
            Some(json!({"device_id": existing})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let filed = r.json();
    assert_eq!(filed["created"], false);
    assert_eq!(filed["device"]["serial"], "450123987");
    assert_eq!(filed["device"]["model"], "smv4hcx48e");
    assert_eq!(
        filed["device"]["custom_fields"]["Production date"],
        "2019-12"
    );
    assert_eq!(filed["attachment"]["kind"], "nameplate");
    let photo_sha = filed["attachment"]["sha256"].as_str().unwrap().to_owned();
    assert_eq!(photo_sha, b["sha256"].as_str().unwrap());
    assert!(app.store_has(&photo_sha));

    // Accept Miele with an edited name and a location.
    let r = app
        .edit(
            Method::POST,
            &format!("/api/nameplates/{}/accept", m["id"]),
            Some(json!({"fields": {
                "name": "Washing machine", "brand": m["brand"], "model": m["model"],
                "serial": m["serial"], "production_date": m["production_date"]
            }, "location_id": loc})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let miele_dev = r.json()["device"].clone();
    assert_eq!(miele_dev["name"], "Washing machine");
    assert_eq!(miele_dev["model"], "WWD320");
    assert_eq!(miele_dev["serial"], "107654321");
    assert_eq!(miele_dev["location_id"], loc);

    // Accept Siemens as read.
    let r = app
        .edit(
            Method::POST,
            &format!("/api/nameplates/{}/accept", s["id"]),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let siemens_dev = r.json()["device"].clone();
    assert_eq!(siemens_dev["name"], "Siemens WM14N2G1");
    assert_eq!(siemens_dev["serial"], "987654321");

    // The review list is empty; the devices list has three devices, each
    // with its nameplate photo.
    assert_eq!(
        app.read("/api/nameplates").await.json()["drafts"],
        json!([])
    );
    let devices = app.read("/api/devices").await.json();
    assert_eq!(devices.as_array().unwrap().len(), 3);
    for id in [
        existing,
        miele_dev["id"].as_i64().unwrap(),
        siemens_dev["id"].as_i64().unwrap(),
    ] {
        let atts = app
            .read(&format!("/api/devices/{id}/attachments"))
            .await
            .json();
        assert_eq!(atts[0]["kind"], "nameplate", "{atts}");
        let r = app
            .read(&format!("/api/attachments/{}", atts[0]["id"]))
            .await;
        assert_eq!(r.status, StatusCode::OK);
    }
    // The claim pack carries the nameplate photo.
    let r = app
        .read(&format!("/api/devices/{existing}/claim-pack"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let names = unzip_names(&r.bytes);
    assert!(
        names.iter().any(|n| n == "nameplate-photo.jpg"),
        "{names:?}"
    );

    // Discard: the draft and its photo go.
    let r = app.upload(&[(plates[4].name, &plates[4].jpeg)]).await;
    let d = r.json()["drafts"][0].clone();
    let sha = d["sha256"].as_str().unwrap().to_owned();
    assert!(app.store_has(&sha));
    let r = app
        .edit(
            Method::DELETE,
            &format!("/api/nameplates/{}", d["id"]),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!app.store_has(&sha));
    let r = app.read(&format!("/api/nameplates/{}", d["id"])).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Merging into a device that does not exist is refused.
    let r = app.upload(&[(plates[2].name, &plates[2].jpeg)]).await;
    let d = r.json()["drafts"][0].clone();
    let r = app
        .edit(
            Method::POST,
            &format!("/api/nameplates/{}/merge", d["id"]),
            Some(json!({"device_id": 9999})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn drafts_survive_a_restart_and_photos_lose_their_metadata() {
    let app = app();
    let raw = jpeg_with_gps();
    assert!(raw.windows(4).any(|w| w == b"Exif"));
    let r = app.upload(&[("IMG_0001.JPG", &raw)]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let d = r.json()["drafts"][0].clone();
    let id = d["id"].as_i64().unwrap();
    let r = app.read(&format!("/api/nameplates/{id}/photo")).await;
    assert!(image::load_from_memory(&r.bytes).is_ok());
    assert!(!r.bytes.windows(4).any(|w| w == b"Exif"), "EXIF kept");

    // Edit, then "restart": a new server on the same data directory.
    let r = app
        .edit(
            Method::PUT,
            &format!("/api/nameplates/{id}"),
            Some(json!({"name": "Fridge", "brand": "Liebherr", "model": "KGN 39"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json()["edited"], true);
    let App {
        router: old_router,
        state: old_state,
        db: old_db,
        dir,
        reader,
        editor,
    } = app;
    drop((old_router, old_state, old_db));
    let (state, _) = state_for(dir.path());
    let restarted = router(state.clone());
    state.ingest.recover().unwrap();
    let r = send(
        &restarted,
        Method::GET,
        "/api/nameplates",
        As::Bearer(&reader),
        Payload::None,
    )
    .await;
    let list = r.json();
    assert_eq!(list["drafts"][0]["id"], id);
    assert_eq!(list["drafts"][0]["name"], "Fridge");
    assert_eq!(list["drafts"][0]["status"], "pending");
    // Accepting uses the edited fields; the brand is created.
    let r = send(
        &restarted,
        Method::POST,
        &format!("/api/nameplates/{id}/accept"),
        As::Bearer(&editor),
        Payload::Json(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    assert_eq!(r.json()["device"]["model"], "KGN 39");
    assert_eq!(r.json()["device"]["name"], "Fridge");
    assert_eq!(r.json()["attachment"]["filename"], "IMG_0001.JPG");

    // Unreadable photos are rejected; an empty request is an error.
    for (files, status) in [
        (
            vec![("x.jpg", &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2][..])],
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (vec![], StatusCode::BAD_REQUEST),
    ] {
        let (ct, body) = multipart(&files);
        let r = send(
            &restarted,
            Method::POST,
            "/api/nameplates",
            As::Bearer(&editor),
            Payload::Multipart(ct, body),
        )
        .await;
        assert_eq!(r.status, status, "{}", r.json());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_and_csrf() {
    let app = app();
    let r = app.upload(&[("a.jpg", &jpeg_with_gps())]).await;
    let id = r.json()["drafts"][0]["id"].as_i64().unwrap();
    let device = app
        .edit(Method::POST, "/api/devices", Some(json!({"name": "Oven"})))
        .await
        .json()["id"]
        .as_i64()
        .unwrap();

    // Readers read.
    for path in [
        "/api/nameplates".to_owned(),
        format!("/api/nameplates/{id}"),
        format!("/api/nameplates/{id}/photo"),
    ] {
        assert_eq!(app.read(&path).await.status, StatusCode::OK, "{path}");
        let r = app
            .send(Method::GET, &path, As::Anonymous, Payload::None)
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let changes = || {
        vec![
            (
                Method::PUT,
                format!("/api/nameplates/{id}"),
                Some(json!({"name": "x"})),
            ),
            (Method::POST, format!("/api/nameplates/{id}/retry"), None),
            (
                Method::POST,
                format!("/api/nameplates/{id}/merge"),
                Some(json!({"device_id": device})),
            ),
            (
                Method::POST,
                format!("/api/nameplates/{id}/accept"),
                Some(json!({})),
            ),
            (Method::DELETE, format!("/api/nameplates/{id}"), None),
        ]
    };
    let cookie = app.editor_session();
    for (method, path, body) in changes() {
        let payload = || body.clone().map_or(Payload::None, Payload::Json);
        let r = app
            .send(method.clone(), &path, As::Bearer(&app.reader), payload())
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "reader {method} {path}");
        let r = app
            .send(method.clone(), &path, As::Anonymous, payload())
            .await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "anonymous {method} {path}"
        );
        let r = app
            .send(method.clone(), &path, As::Cookie(&cookie, false), payload())
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "no CSRF {method} {path}");
    }
    let (ct, body) = multipart(&[("b.jpg", &jpeg_with_gps())]);
    let r = app
        .send(
            Method::POST,
            "/api/nameplates",
            As::Bearer(&app.reader),
            Payload::Multipart(ct.clone(), body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .send(
            Method::POST,
            "/api/nameplates",
            As::Cookie(&cookie, false),
            Payload::Multipart(ct, body),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // With the CSRF header the editor's cookie session may change things.
    for (method, path, body) in changes().into_iter().take(2) {
        let r = app
            .send(
                method.clone(),
                &path,
                As::Cookie(&cookie, true),
                body.map_or(Payload::None, Payload::Json),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{method} {path}: {}", r.json());
    }
    // Every new route is in the OpenAPI document.
    let doc = app.read("/api/openapi.json").await.json();
    for p in [
        "/api/nameplates",
        "/api/nameplates/{id}",
        "/api/nameplates/{id}/photo",
        "/api/nameplates/{id}/accept",
        "/api/nameplates/{id}/merge",
        "/api/nameplates/{id}/retry",
    ] {
        assert!(
            doc["paths"][p].is_object(),
            "{p} not in the OpenAPI document"
        );
    }
}
