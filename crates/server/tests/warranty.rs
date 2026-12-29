//! Warranty tracking, claim pack, fault & repair log, consumables and the
//! shopping list against the real router, a real SQLite file and a
//! real content store: uploads of real PDFs and JPEGs, the claim-pack ZIP
//! opened and its summary PDF read with PDFium, roles (readers read, never
//! change), CSRF on cookie sessions, and store cleanup.

use std::io::{Cursor, Read};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::Database;
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_ingest::pdf;
use manualhive_ingest::pdfwrite::{Document, Page};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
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

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    App {
        router: router(state),
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        db,
        dir,
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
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
    fn header(&self, name: header::HeaderName) -> &str {
        self.headers
            .get(name)
            .map(|v| v.to_str().unwrap())
            .unwrap_or("")
    }
}

enum As<'a> {
    Anonymous,
    Bearer(&'a str),
    /// A session cookie; `true` adds the CSRF header the SPA sends.
    Cookie(&'a str, bool),
}

enum Payload {
    None,
    Json(Value),
    Multipart(String, Vec<u8>),
}

impl App {
    async fn send(&self, method: Method, path: &str, who: As<'_>, body: Payload) -> Reply {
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
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            headers,
            bytes,
        }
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

    async fn upload(&self, device: i64, kind: &str, name: &str, bytes: &[u8]) -> Reply {
        let (ct, body) = multipart(Some(kind), Some((name, bytes)));
        self.send(
            Method::POST,
            &format!("/api/devices/{device}/attachments"),
            As::Bearer(&self.editor),
            Payload::Multipart(ct, body),
        )
        .await
    }

    async fn device(&self, facts: Value) -> i64 {
        let r = self.edit(Method::POST, "/api/devices", Some(facts)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
        r.json()["id"].as_i64().unwrap()
    }

    fn store_has(&self, sha: &str) -> bool {
        manualhive_core::store::path_for(&self.dir.path().join("store"), sha)
            .is_some_and(|p| p.is_file())
    }

    fn editor_session(&self) -> String {
        let conn = self.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, "cookie-ed", None, "x", Role::Editor).unwrap();
        let secret = "an-editor-session-secret-for-p2-3";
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

fn multipart(kind: Option<&str>, file: Option<(&str, &[u8])>) -> (String, Vec<u8>) {
    let boundary = "----manualhive-p2-3-boundary";
    let mut body = Vec::new();
    if let Some(kind) = kind {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((name, bytes)) = file {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
                 filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// A real one-page PDF with `lines` of text.
fn text_pdf(lines: &[&str]) -> Vec<u8> {
    let mut page = Page::a4();
    for (i, line) in lines.iter().enumerate() {
        page = page.text(72.0, 760.0 - 20.0 * i as f32, 12.0, line);
    }
    Document {
        pages: vec![page],
        ..Default::default()
    }
    .to_bytes()
}

/// A real JPEG photo.
fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 7 % 255) as u8, (y * 5 % 255) as u8, 120])
    });
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

/// The entries of a ZIP: name → bytes.
fn unzip(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut f = zip.by_index(i).unwrap();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            (f.name().unwrap().to_string(), data)
        })
        .collect()
}

/// The text of a PDF (all pages), or `None` without PDFium.
fn pdf_text(bytes: &[u8]) -> Option<String> {
    if !pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
        }
        eprintln!("SKIPPED PDF text checks: PDFium not found");
        return None;
    }
    let doc = pdf::engine().unwrap().open_bytes(bytes.to_vec()).unwrap();
    Some(
        (0..doc.page_count())
            .map(|i| doc.extract_page(i).unwrap().text)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

#[tokio::test]
async fn claim_pack_holds_summary_receipt_card_and_photo() {
    let app = app();
    let dev = app
        .device(json!({
            "name": "Washing machine",
            "brand": "Miele",
            "model": "WWD 120",
            "serial": "FD-9912-0042",
            "purchase_date": "2024-03-01",
            "price_cents": 89900,
            "currency": "EUR",
            "seller": "Kitchen World",
            "warranty_start": "2024-03-05",
            "warranty_end": "2029-03-05",
            "warranty_notes": "Extended by 3 years, policy EW-17",
        }))
        .await;
    let receipt = text_pdf(&["Kitchen World", "Receipt 4711", "Miele WWD 120"]);
    let r = app.upload(dev, "receipt", "Kassenbon.pdf", &receipt).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let att = r.json();
    assert_eq!(att["kind"], "receipt");
    assert_eq!(att["mime"], "application/pdf");
    assert_eq!(att["filename"], "Kassenbon.pdf");
    let card = jpeg(120, 80);
    let r = app.upload(dev, "warranty_card", "card.jpg", &card).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let card_id = r.json()["id"].as_i64().unwrap();
    // The device (nameplate) photo.
    let (ct, body) = multipart(None, Some(("plate.jpg", &jpeg(300, 200))));
    let r = app
        .send(
            Method::PUT,
            &format!("/api/devices/{dev}/photo"),
            As::Bearer(&app.editor),
            Payload::Multipart(ct, body),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // Fault log and repair history.
    for entry in [
        json!({"kind": "fault", "date": "2025-01-10", "description": "E18 drain pump blocked"}),
        json!({"kind": "repair", "date": "2025-01-20", "description": "Drain pump replaced",
               "who": "Service Meyer", "cost_cents": 12900, "currency": "EUR"}),
    ] {
        let r = app
            .edit(
                Method::POST,
                &format!("/api/devices/{dev}/log"),
                Some(entry),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    }

    // The attachment downloads as it was uploaded.
    let r = app.read(&format!("/api/attachments/{card_id}")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header(header::CONTENT_TYPE), "image/jpeg");
    assert!(
        r.header(header::CONTENT_DISPOSITION)
            .starts_with("attachment;")
    );
    assert_eq!(r.bytes, card);
    let list = app
        .read(&format!("/api/devices/{dev}/attachments"))
        .await
        .json();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["kind"], "receipt");

    // A reader downloads the pack.
    let r = app.read(&format!("/api/devices/{dev}/claim-pack")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header(header::CONTENT_TYPE), "application/zip");
    assert!(
        r.header(header::CONTENT_DISPOSITION)
            .contains("Warranty claim - Washing machine.zip"),
        "{}",
        r.header(header::CONTENT_DISPOSITION)
    );
    let entries = unzip(&r.bytes);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "Warranty claim summary.pdf",
            "nameplate-photo.jpg",
            "receipt/Kassenbon.pdf",
            "warranty-card/card.jpg",
        ]
    );
    assert_eq!(entries[2].1, receipt);
    assert_eq!(entries[3].1, card);
    if let Some(text) = pdf_text(&entries[0].1) {
        for needle in [
            "Warranty claim: Washing machine",
            "FD-9912-0042",
            "2024-03-01",
            "Kitchen World",
            "Miele",
            "WWD 120",
            "899.00 EUR",
            "2029-03-05 (active)",
            "policy EW-17",
            "receipt/Kassenbon.pdf",
            "warranty-card/card.jpg",
            "nameplate-photo.jpg",
            "E18 drain pump blocked",
            "Drain pump replaced",
            "Service Meyer",
            "129.00 EUR",
        ] {
            assert!(text.contains(needle), "{needle:?} missing in:\n{text}");
        }
        assert!(!text.contains("no receipt on file"));
    }

    // Price redaction: no price or repair cost in the summary; the receipt
    // file is still there (a claim needs it).
    let r = app
        .read(&format!("/api/devices/{dev}/claim-pack?redact_prices=true"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let entries = unzip(&r.bytes);
    assert!(entries.iter().any(|(n, _)| n == "receipt/Kassenbon.pdf"));
    if let Some(text) = pdf_text(&entries[0].1) {
        assert!(text.contains("FD-9912-0042"), "{text}");
        assert!(text.contains("Drain pump replaced"), "{text}");
        for price in ["899", "129.00", "Price paid", "cost"] {
            assert!(
                !text.contains(price),
                "{price:?} in redacted summary:\n{text}"
            );
        }
    }
    let r = app
        .read(&format!("/api/devices/{dev}/claim-pack?redact=1"))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app.read("/api/devices/999/claim-pack").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn claim_pack_without_receipt_says_so_and_uses_linked_documents() {
    let app = app();
    let dev = app
        .device(json!({"name": "Kettle", "serial": "KX-9", "purchase_date": "2023-05-02"}))
        .await;
    let r = app.read(&format!("/api/devices/{dev}/claim-pack")).await;
    assert_eq!(r.status, StatusCode::OK);
    let entries = unzip(&r.bytes);
    assert_eq!(entries.len(), 1, "only the summary");
    if let Some(text) = pdf_text(&entries[0].1) {
        for needle in [
            "KX-9",
            "2023-05-02",
            "no receipt on file",
            "no warranty card on file",
            "no photo on file",
            "No faults recorded.",
            "No repairs recorded.",
            "No maintenance recorded.",
        ] {
            assert!(text.contains(needle), "{needle:?} missing in:\n{text}");
        }
    }

    // A linked document typed as a receipt counts as the receipt.
    let bytes = text_pdf(&["Receipt", "Kettle KX-9"]);
    let sha = {
        use sha2::Digest;
        let d = sha2::Sha256::digest(&bytes);
        d.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let path = manualhive_core::store::path_for(&app.dir.path().join("store"), &sha).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    {
        let conn = app.db.connect().unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: sha.clone(),
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: "scan.pdf".into(),
                title: Some("Kettle receipt".into()),
                doc_type: DocType::Receipt,
                provenance: Default::default(),
            },
        )
        .unwrap();
        documents::link(&conn, dev, doc.id).unwrap();
    }
    let r = app.read(&format!("/api/devices/{dev}/claim-pack")).await;
    let entries = unzip(&r.bytes);
    assert_eq!(entries[1].0, "receipt/Kettle receipt.pdf");
    assert_eq!(entries[1].1, bytes);
    if let Some(text) = pdf_text(&entries[0].1) {
        assert!(!text.contains("no receipt on file"), "{text}");
        assert!(text.contains("receipt/Kettle receipt.pdf"), "{text}");
    }
}

#[tokio::test]
async fn attachments_validate_and_clean_up_the_store() {
    let app = app();
    let dev = app.device(json!({"name": "Fridge"})).await;
    // Not a PDF or image.
    let r = app
        .upload(dev, "receipt", "receipt.txt", b"just text, no file")
        .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.json());
    // Kind missing or wrong; no file.
    let (ct, body) = multipart(None, Some(("r.pdf", &text_pdf(&["x"]))));
    let r = app
        .send(
            Method::POST,
            &format!("/api/devices/{dev}/attachments"),
            As::Bearer(&app.editor),
            Payload::Multipart(ct, body),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app.upload(dev, "invoice", "r.pdf", &text_pdf(&["x"])).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let (ct, body) = multipart(Some("receipt"), None);
    let r = app
        .send(
            Method::POST,
            &format!("/api/devices/{dev}/attachments"),
            As::Bearer(&app.editor),
            Payload::Multipart(ct, body),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app.upload(999, "receipt", "r.pdf", &text_pdf(&["x"])).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Deleting an attachment removes its file; deleting the device removes
    // the files of its attachments.
    let a = app
        .upload(dev, "receipt", "a.pdf", &text_pdf(&["A"]))
        .await
        .json();
    let b = app
        .upload(dev, "warranty_card", "b.jpg", &jpeg(10, 10))
        .await
        .json();
    let (sha_a, sha_b) = (
        a["sha256"].as_str().unwrap().to_owned(),
        b["sha256"].as_str().unwrap().to_owned(),
    );
    assert!(app.store_has(&sha_a) && app.store_has(&sha_b));

    // A backup holds the attachment files.
    let out = app.dir.path().join("backup.zip");
    manualhive_server::ownership::backup::create(app.dir.path(), &out).unwrap();
    let names: Vec<String> = unzip(&std::fs::read(&out).unwrap())
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    for sha in [&sha_a, &sha_b] {
        assert!(
            names.contains(&format!("store/sha256/{}/{sha}", &sha[..2])),
            "{names:?}"
        );
    }

    let r = app
        .edit(
            Method::DELETE,
            &format!("/api/attachments/{}", a["id"]),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!app.store_has(&sha_a));
    let r = app.read(&format!("/api/attachments/{}", a["id"])).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .edit(Method::DELETE, &format!("/api/devices/{dev}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!app.store_has(&sha_b));
}

#[tokio::test]
async fn warranties_ending_within_days() {
    let app = app();
    let today = {
        let conn = app.db.connect().unwrap();
        manualhive_db::warranty::today(&conn).unwrap()
    };
    let day = |offset: i64| -> String {
        let conn = app.db.connect().unwrap();
        conn.query_row(
            "SELECT date(?1, ?2 || ' days')",
            (today.as_str(), format!("{offset:+}")),
            |r| r.get(0),
        )
        .unwrap()
    };
    app.device(json!({"name": "Ended", "warranty_end": day(-1)}))
        .await;
    let soon = app
        .device(json!({"name": "Soon", "warranty_end": day(30)}))
        .await;
    let edge = app
        .device(json!({"name": "Edge", "warranty_end": day(60)}))
        .await;
    app.device(json!({"name": "Later", "warranty_end": day(61)}))
        .await;
    app.device(json!({"name": "Unknown"})).await;

    let r = app.read("/api/warranties?within_days=60").await;
    assert_eq!(r.status, StatusCode::OK);
    let list = r.json();
    let got: Vec<(i64, i64)> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["device_id"].as_i64().unwrap(),
                e["days_left"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(got, [(soon, 30), (edge, 60)]);
    assert_eq!(list[0]["name"], "Soon");
    // 60 days is the default.
    assert_eq!(app.read("/api/warranties").await.json(), list);
    assert_eq!(
        app.read("/api/warranties?within_days=30")
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for bad in ["-1", "3651", "soon"] {
        let r = app
            .read(&format!("/api/warranties?within_days={bad}"))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn consumables_and_the_shopping_list() {
    let app = &app();
    let coffee = app.device(json!({"name": "Coffee machine"})).await;
    let washer = app.device(json!({"name": "Washer"})).await;
    let add = |dev: i64, body: Value| {
        let path = format!("/api/devices/{dev}/consumables");
        async move { app.edit(Method::POST, &path, Some(body)).await }
    };
    let r = add(
        coffee,
        json!({"name": "Water filter", "part_number": "CMF 12", "quantity": 2,
               "shop_url": "https://shop.example/cmf12", "last_replaced": "2026-01-15",
               "interval_days": 60}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let filter = r.json();
    assert_eq!(filter["shopping"], Value::Null);
    assert_eq!(filter["interval_days"], 60);
    let descaler = add(coffee, json!({"name": "Descaler"})).await.json();
    let tabs = add(washer, json!({"name": "Cleaning tabs"})).await.json();
    for bad in [
        json!({"name": ""}),
        json!({"name": "x", "shop_url": "javascript:alert(1)"}),
        json!({"name": "x", "quantity": 0}),
        json!({"name": "x", "colour": "red"}),
    ] {
        assert!(add(coffee, bad).await.status.is_client_error());
    }
    let list = app
        .read(&format!("/api/devices/{coffee}/consumables"))
        .await
        .json();
    assert_eq!(list.as_array().unwrap().len(), 2);

    let shop = |id: &Value, state: Value| {
        let path = format!("/api/consumables/{id}/shopping");
        async move {
            app.edit(Method::PUT, &path, Some(json!({ "state": state })))
                .await
        }
    };
    for item in [&filter["id"], &descaler["id"], &tabs["id"]] {
        let r = shop(item, json!("needed")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.json());
        assert_eq!(r.json()["shopping"], "needed");
    }
    assert_eq!(
        shop(&json!(999), json!("needed")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        shop(&filter["id"], json!("maybe")).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Checked off.
    assert_eq!(
        shop(&descaler["id"], json!("bought")).await.json()["shopping"],
        "bought"
    );

    let r = app.read("/api/shopping-list").await;
    assert_eq!(r.status, StatusCode::OK);
    let groups = r.json()["groups"].clone();
    type Shape = Vec<(String, Vec<(String, String)>)>;
    let shape: Shape = groups
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["device_name"].as_str().unwrap().to_owned(),
                g["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| {
                        (
                            i["name"].as_str().unwrap().to_owned(),
                            i["shopping"].as_str().unwrap().to_owned(),
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (
                "Coffee machine".to_owned(),
                vec![
                    ("Descaler".to_owned(), "bought".to_owned()),
                    ("Water filter".to_owned(), "needed".to_owned())
                ]
            ),
            (
                "Washer".to_owned(),
                vec![("Cleaning tabs".to_owned(), "needed".to_owned())]
            ),
        ]
    );
    assert_eq!(groups[0]["items"][1]["part_number"], "CMF 12");

    // Clearing takes the bought items off; editing keeps the state.
    let r = app
        .edit(Method::POST, "/api/shopping-list/clear", None)
        .await;
    assert_eq!(r.json()["cleared"], 1);
    let r = app
        .edit(
            Method::PUT,
            &format!("/api/consumables/{}", filter["id"]),
            Some(json!({"name": "Water filter", "last_replaced": "2026-03-15"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["shopping"], "needed");
    assert_eq!(r.json()["part_number"], Value::Null);
    assert_eq!(
        shop(&tabs["id"], Value::Null).await.json()["shopping"],
        Value::Null
    );
    let groups = app.read("/api/shopping-list").await.json()["groups"].clone();
    assert_eq!(groups.as_array().unwrap().len(), 1);
    assert_eq!(groups[0]["items"].as_array().unwrap().len(), 1);
    let r = app
        .edit(
            Method::DELETE,
            &format!("/api/consumables/{}", filter["id"]),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let groups = app.read("/api/shopping-list").await.json()["groups"].clone();
    assert!(groups.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn log_entries_round_trip() {
    let app = app();
    let dev = app.device(json!({"name": "Dryer"})).await;
    let r = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/log"),
            Some(json!({"kind": "fault", "date": "2025-02-01", "description": "Noisy drum"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let id = r.json()["id"].as_i64().unwrap();
    for bad in [
        json!({"kind": "fault", "date": "2025-02-30", "description": "x"}),
        json!({"kind": "fault", "date": "2025-02-01", "description": " "}),
        json!({"kind": "broken", "date": "2025-02-01", "description": "x"}),
        json!({"kind": "repair", "date": "2025-02-01", "description": "x", "cost_cents": -5}),
    ] {
        let r = app
            .edit(Method::POST, &format!("/api/devices/{dev}/log"), Some(bad))
            .await;
        assert!(r.status.is_client_error(), "{}", r.json());
    }
    let r = app
        .edit(
            Method::PUT,
            &format!("/api/log/{id}"),
            Some(
                json!({"kind": "repair", "date": "2025-02-03", "description": "Bearing",
                        "cost_cents": 4500, "currency": "eur", "who": "Me"}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json()["currency"], "EUR");
    let log = app.read(&format!("/api/devices/{dev}/log")).await.json();
    assert_eq!(log[0]["kind"], "repair");
    assert_eq!(log[0]["who"], "Me");
    let r = app
        .edit(Method::DELETE, &format!("/api/log/{id}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = app
        .edit(Method::DELETE, &format!("/api/log/{id}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// Readers read every new endpoint and change nothing; anonymous callers
/// get 401; a cookie session needs the CSRF header to change anything.
#[tokio::test]
async fn roles_and_csrf_on_every_new_endpoint() {
    let app = app();
    let dev = app
        .device(json!({"name": "Oven", "warranty_end": "2099-01-01"}))
        .await;
    let att = app
        .upload(dev, "receipt", "r.pdf", &text_pdf(&["Receipt"]))
        .await
        .json()["id"]
        .as_i64()
        .unwrap();
    let log = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/log"),
            Some(json!({"kind": "fault", "date": "2025-01-01", "description": "x"})),
        )
        .await
        .json()["id"]
        .as_i64()
        .unwrap();
    let item = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/consumables"),
            Some(json!({"name": "Filter"})),
        )
        .await
        .json()["id"]
        .as_i64()
        .unwrap();

    let reads = [
        format!("/api/devices/{dev}/attachments"),
        format!("/api/attachments/{att}"),
        format!("/api/devices/{dev}/log"),
        format!("/api/devices/{dev}/claim-pack"),
        "/api/warranties?within_days=60".to_owned(),
        format!("/api/devices/{dev}/consumables"),
        "/api/shopping-list".to_owned(),
    ];
    for path in &reads {
        let r = app.read(path).await;
        assert_eq!(r.status, StatusCode::OK, "reader GET {path}");
        let r = app
            .send(Method::GET, path, As::Anonymous, Payload::None)
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "anonymous GET {path}");
    }

    let log_body = json!({"kind": "fault", "date": "2025-01-02", "description": "y"});
    let item_body = json!({"name": "Filter 2"});
    let writes: Vec<(Method, String, Payload)> = vec![
        (Method::POST, format!("/api/devices/{dev}/attachments"), {
            let (ct, b) = multipart(Some("receipt"), Some(("x.pdf", &text_pdf(&["x"]))));
            Payload::Multipart(ct, b)
        }),
        (
            Method::DELETE,
            format!("/api/attachments/{att}"),
            Payload::None,
        ),
        (
            Method::POST,
            format!("/api/devices/{dev}/log"),
            Payload::Json(log_body.clone()),
        ),
        (
            Method::PUT,
            format!("/api/log/{log}"),
            Payload::Json(log_body),
        ),
        (Method::DELETE, format!("/api/log/{log}"), Payload::None),
        (
            Method::POST,
            format!("/api/devices/{dev}/consumables"),
            Payload::Json(item_body.clone()),
        ),
        (
            Method::PUT,
            format!("/api/consumables/{item}"),
            Payload::Json(item_body),
        ),
        (
            Method::PUT,
            format!("/api/consumables/{item}/shopping"),
            Payload::Json(json!({"state": "needed"})),
        ),
        (
            Method::DELETE,
            format!("/api/consumables/{item}"),
            Payload::None,
        ),
        (
            Method::POST,
            "/api/shopping-list/clear".to_owned(),
            Payload::None,
        ),
    ];
    let cookie = app.editor_session();
    for (method, path, body) in &writes {
        let again = || match body {
            Payload::None => Payload::None,
            Payload::Json(v) => Payload::Json(v.clone()),
            Payload::Multipart(c, b) => Payload::Multipart(c.clone(), b.clone()),
        };
        let r = app
            .send(method.clone(), path, As::Bearer(&app.reader), again())
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "reader {method} {path}");
        let r = app.send(method.clone(), path, As::Anonymous, again()).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "anonymous {method} {path}"
        );
        let r = app
            .send(method.clone(), path, As::Cookie(&cookie, false), again())
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "no CSRF {method} {path}");
    }
    // Nothing changed.
    assert_eq!(
        app.read(&format!("/api/devices/{dev}/attachments"))
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        app.read(&format!("/api/devices/{dev}/log")).await.json()[0]["description"],
        "x"
    );
    // With the CSRF header the editor's cookie session may change.
    for (method, path, body) in writes {
        let r = app
            .send(method.clone(), &path, As::Cookie(&cookie, true), body)
            .await;
        assert!(
            r.status.is_success(),
            "editor {method} {path}: {}",
            r.status
        );
    }
}

/// A claim pack built while an attachment is deleted still
/// downloads (200, a valid ZIP); the receipt is either fully in it and
/// listed in the summary, or left out and not listed. A store file that is
/// gone before the pack is built is skipped too.
#[tokio::test]
async fn claim_pack_survives_a_concurrent_attachment_delete() {
    let app = app();
    let dev = app.device(json!({"name": "Fridge"})).await;
    for round in 0..8u8 {
        let bytes = text_pdf(&["Receipt", &format!("round {round}")]);
        let att = app.upload(dev, "receipt", "receipt.pdf", &bytes).await;
        assert_eq!(att.status, StatusCode::CREATED);
        let id = att.json()["id"].as_i64().unwrap();
        let pack_path = format!("/api/devices/{dev}/claim-pack");
        let delete_path = format!("/api/attachments/{id}");
        let (pack, deleted) = tokio::join!(
            app.read(&pack_path),
            app.edit(Method::DELETE, &delete_path, None)
        );
        assert_eq!(deleted.status, StatusCode::NO_CONTENT);
        assert_eq!(pack.status, StatusCode::OK, "round {round}");
        let entries = unzip(&pack.bytes);
        assert_eq!(entries[0].0, "Warranty claim summary.pdf");
        if let Some((_, data)) = entries.iter().find(|(n, _)| n.starts_with("receipt/")) {
            assert_eq!(*data, bytes, "round {round}: a complete copy");
        }
    }
    // A store file removed behind the database's back is left out.
    let bytes = text_pdf(&["Receipt", "gone"]);
    let att = app.upload(dev, "receipt", "gone.pdf", &bytes).await.json();
    let path = manualhive_core::store::path_for(
        &app.dir.path().join("store"),
        att["sha256"].as_str().unwrap(),
    )
    .unwrap();
    std::fs::remove_file(path).unwrap();
    let pack = app.read(&format!("/api/devices/{dev}/claim-pack")).await;
    assert_eq!(pack.status, StatusCode::OK);
    let entries = unzip(&pack.bytes);
    assert_eq!(entries.len(), 1, "only the summary");
    if let Some(text) = pdf_text(&entries[0].1) {
        assert!(text.contains("no receipt on file"), "{text}");
    }
}

/// Maintenance done shows in the claim pack's history.
#[tokio::test]
async fn claim_pack_lists_maintenance_history() {
    let app = app();
    let dev = app.device(json!({"name": "Boiler"})).await;
    let r = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/tasks"),
            Some(json!({"title": "Annual service", "every": 1, "unit": "year"})),
        )
        .await;
    let id = r.json()["id"].as_i64().unwrap();
    let r = app
        .edit(
            Method::POST,
            &format!("/api/tasks/{id}/done"),
            Some(json!({"date": "2026-03-04"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let pack = app.read(&format!("/api/devices/{dev}/claim-pack")).await;
    let entries = unzip(&pack.bytes);
    if let Some(text) = pdf_text(&entries[0].1) {
        assert!(text.contains("Maintenance history"), "{text}");
        assert!(text.contains("2026-03-04"), "{text}");
        assert!(text.contains("Annual service"), "{text}");
    }
}
