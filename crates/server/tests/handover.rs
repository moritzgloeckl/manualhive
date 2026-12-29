//! Print & handover against the real router, a real SQLite file
//! and a real content store: the house binder PDF of a fixture library
//! (page count, device models in its text, a device QR code decoded with
//! rqrr from a PDFium render), handover bundles (contents, redaction of
//! prices and receipts), the continuity kit (admin text in, no secrets
//! out), the create-then-fetch job flow, roles and CSRF.
//!
//! PDF text and QR checks skip without PDFium unless
//! MANUALHIVE_REQUIRE_PDFIUM=1.

use std::io::{Cursor, Read};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::Database;
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::warranty::{self, AttachmentKind, NewAttachment};
use manualhive_ingest::pdf;
use manualhive_ingest::pdfwrite::{Document, Page};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use sha2::Digest;
use tower::ServiceExt;

const BASE: &str = "https://manuals.example.com";

struct App {
    router: Router,
    db: Database,
    dir: tempfile::TempDir,
    reader: String,
    editor: String,
    editor2: String,
    admin: String,
    admin_id: i64,
}

fn token(db: &Database, name: &str, display: Option<&str>, role: Role) -> (String, i64) {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, display, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    (token, user.id)
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let (admin, admin_id) = token(&db, "boss", Some("Alex Admin"), Role::Admin);
    App {
        router: router(state),
        reader: token(&db, "rd", None, Role::Reader).0,
        editor: token(&db, "ed", None, Role::Editor).0,
        editor2: token(&db, "ed2", None, Role::Editor).0,
        admin,
        admin_id,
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

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        auth: Option<(&str, bool)>,
        body: Option<Value>,
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        match auth {
            Some((t, false)) => req = req.header(header::AUTHORIZATION, format!("Bearer {t}")),
            Some((cookie, true)) => req = req.header(header::COOKIE, cookie),
            // Anonymous requests carry the CSRF header (so they fail auth).
            None => req = req.header(CSRF_HEADER, "1"),
        }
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
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            headers,
            bytes,
        }
    }

    async fn call(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        self.send(method, path, Some((token, false)), body).await
    }

    /// Starts a job and waits for it; returns the downloaded file.
    async fn make(&self, token: &str, body: Value) -> (Value, Vec<u8>) {
        let r = self
            .call(Method::POST, "/api/handover/jobs", token, Some(body))
            .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        let status = self.wait(token, &id).await;
        assert_eq!(status["state"], "done", "{status}");
        let f = self
            .call(
                Method::GET,
                &format!("/api/handover/jobs/{id}/file"),
                token,
                None,
            )
            .await;
        assert_eq!(f.status, StatusCode::OK);
        assert_eq!(f.header(header::CACHE_CONTROL), "no-store");
        assert!(
            f.header(header::CONTENT_DISPOSITION)
                .starts_with("attachment;")
        );
        assert_eq!(
            f.header(header::CONTENT_LENGTH),
            f.bytes.len().to_string().as_str()
        );
        assert_eq!(status["bytes"], f.bytes.len() as u64);
        (status, f.bytes)
    }

    async fn wait(&self, token: &str, id: &str) -> Value {
        for _ in 0..600 {
            let s = self
                .call(
                    Method::GET,
                    &format!("/api/handover/jobs/{id}"),
                    token,
                    None,
                )
                .await;
            assert_eq!(s.status, StatusCode::OK, "{}", s.json());
            let v = s.json();
            if v["state"] != "running" {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job {id} did not finish");
    }

    fn store(&self, bytes: &[u8]) -> String {
        let sha = hex(&sha2::Sha256::digest(bytes));
        let path = manualhive_core::store::path_for(&self.dir.path().join("store"), &sha).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        sha
    }

    /// A stored, linked document.
    fn document(
        &self,
        device: i64,
        bytes: &[u8],
        name: &str,
        doc_type: DocType,
        pages: i64,
    ) -> i64 {
        let sha = self.store(bytes);
        let conn = self.db.connect().unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: sha,
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: name.into(),
                title: None,
                doc_type,
                provenance: Default::default(),
            },
        )
        .unwrap();
        documents::set_pdf_info(&conn, doc.id, pages, None).unwrap();
        documents::link(&conn, device, doc.id).unwrap();
        doc.id
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A real PDF with one page per entry, each with these lines.
fn text_pdf(pages: &[&[&str]]) -> Vec<u8> {
    Document {
        pages: pages
            .iter()
            .map(|lines| {
                let mut page = Page::a4();
                for (i, line) in lines.iter().enumerate() {
                    page = page.text(72.0, 760.0 - 24.0 * i as f32, 18.0, line);
                }
                page
            })
            .collect(),
        ..Default::default()
    }
    .to_bytes()
}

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

fn pdfium() -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED PDF checks: PDFium not found");
    false
}

fn page_texts(bytes: &[u8]) -> Vec<String> {
    let doc = pdf::engine().unwrap().open_bytes(bytes.to_vec()).unwrap();
    (0..doc.page_count())
        .map(|i| doc.extract_page(i).unwrap().text)
        .collect()
}

/// The PDF's document information (as JSON text) and its outline titles.
fn pdf_title_and_outline(bytes: &[u8]) -> (String, Vec<String>) {
    let doc = pdf::engine().unwrap().open_bytes(bytes.to_vec()).unwrap();
    let meta = doc.metadata().to_string();
    let outline = doc.toc().into_iter().map(|e| e.title).collect();
    (meta, outline)
}

fn page_count(bytes: &[u8]) -> usize {
    String::from_utf8_lossy(bytes)
        .matches("/Type /Page ")
        .count()
}

/// Every QR code in a grayscale render.
fn decode_all(img: &image::GrayImage) -> Vec<String> {
    let mut prepared = rqrr::PreparedImage::prepare(img.clone());
    prepared
        .detect_grids()
        .into_iter()
        .filter_map(|g| g.decode().ok().map(|(_, content)| content))
        .collect()
}

struct Fixture {
    kitchen: i64,
    dishwasher: i64,
    fridge: i64,
    boiler: i64,
    receipt_bytes: Vec<u8>,
    receipt_doc_bytes: Vec<u8>,
}

/// Three devices in two locations (one nested), a pinned manual page,
/// confirmed and suggested code cards, a maintenance task, a price, a
/// receipt attachment, a receipt document, a warranty card and two
/// essentials.
async fn fixture(app: &App) -> Fixture {
    let r = app
        .call(
            Method::PUT,
            "/api/settings/public-url",
            &app.admin,
            Some(json!({ "public_base_url": BASE })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let loc = |name: &str, parent: Option<i64>| {
        let body = json!({ "name": name, "parent_id": parent });
        async move {
            let r = app
                .call(Method::POST, "/api/locations", &app.editor, Some(body))
                .await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
            r.json()["id"].as_i64().unwrap()
        }
    };
    let kitchen = loc("Kitchen", None).await;
    let basement = loc("Basement", None).await;
    let boiler_room = loc("Boiler room", Some(basement)).await;
    let device = |body: Value| async move {
        let r = app
            .call(Method::POST, "/api/devices", &app.editor, Some(body))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
        r.json()["id"].as_i64().unwrap()
    };
    let dishwasher = device(json!({
        "name": "Dishwasher", "brand": "Bosch", "model": "SMV4HCX48E", "serial": "FD-9912-77",
        "location_id": kitchen, "purchase_date": "2024-03-02", "price_cents": 64_900,
        "currency": "EUR", "seller": "Elektro Huber", "warranty_end": "2099-03-02",
        "warranty_notes": "Extended 3 years, paid 199 EUR",
        "custom_fields": { "Colour": "white", "Kaufpreis": "649 EUR",
                           "Notes": "cost me 120 EUR", "Remark": "1.299,00 Euro" }
    }))
    .await;
    let fridge = device(json!({
        "name": "Fridge", "brand": "Liebherr", "model": "KGN39VI45", "location_id": kitchen,
        "price_cents": 129_999, "currency": "EUR"
    }))
    .await;
    let boiler = device(json!({
        "name": "Boiler", "brand": "Vaillant", "model": "VC206-5-5", "location_id": boiler_room
    }))
    .await;
    // A two-page manual with page 2 pinned.
    let manual = text_pdf(&[
        &["Dishwasher manual", "Contents"],
        &["Error codes", "E24 Drain blocked", "E15 Water in base"],
    ]);
    let doc = app.document(dishwasher, &manual, "smv4-manual.pdf", DocType::Manual, 2);
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{dishwasher}/pins"),
            &app.editor,
            Some(json!({ "document_id": doc, "page_no": 2, "title": "Error code table" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    // Code cards: one confirmed, one only suggested (not printed).
    for (code, confirm) in [("E24", true), ("E99", false)] {
        let r = app
            .call(
                Method::POST,
                &format!("/api/devices/{dishwasher}/codes"),
                &app.editor,
                Some(json!({ "code": code, "meaning": format!("Meaning of {code}"),
                             "remedy": "Clean the drain filter", "document_id": doc, "page_no": 2 })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
        let id = r.json()["id"].as_i64().unwrap();
        let status = if confirm { "confirmed" } else { "suggested" };
        let r = app
            .call(
                Method::PATCH,
                &format!("/api/code-cards/{id}"),
                &app.editor,
                Some(json!({ "status": status })),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    }
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{boiler}/tasks"),
            &app.editor,
            Some(json!({ "title": "Bleed the radiators", "every": 1, "unit": "year" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    for (title, body) in [
        ("Main water shut-off", "Red lever **under the stairs**"),
        ("Fuse box", "Hallway cupboard"),
    ] {
        let r = app
            .call(
                Method::POST,
                "/api/house-essentials",
                &app.editor,
                Some(json!({ "title": title, "body": body, "location_id": basement })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    }
    // Receipt and warranty card attachments, and a receipt document.
    let receipt_bytes = text_pdf(&[&["RECEIPT Elektro Huber", "Total 649.00 EUR"]]);
    let card_bytes = text_pdf(&[&["Warranty card Bosch"]]);
    {
        let conn = app.db.connect().unwrap();
        for (kind, bytes, name) in [
            (AttachmentKind::Receipt, &receipt_bytes, "kassenbon.pdf"),
            (AttachmentKind::WarrantyCard, &card_bytes, "garantie.pdf"),
        ] {
            let sha = app.store(bytes);
            warranty::add_attachment(
                &conn,
                &NewAttachment {
                    device_id: dishwasher,
                    kind,
                    sha256: &sha,
                    mime: "application/pdf",
                    filename: name,
                    size: bytes.len() as i64,
                    created_by: None,
                },
            )
            .unwrap();
        }
    }
    // The fridge's receipt document is titled with its price, pinned and
    // linked from an essential: all of it must vanish when redacting.
    let receipt_doc_bytes = text_pdf(&[&["INVOICE fridge", "1299.99 EUR"]]);
    let receipt_doc = app.document(
        fridge,
        &receipt_doc_bytes,
        "fridge-invoice.pdf",
        DocType::Receipt,
        1,
    );
    {
        let conn = app.db.connect().unwrap();
        documents::update_meta(
            &conn,
            receipt_doc,
            &documents::DocumentMeta {
                title: Some("Receipt 649 EUR".into()),
                doc_type: DocType::Receipt,
                provenance: Default::default(),
            },
        )
        .unwrap();
    }
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{fridge}/pins"),
            &app.editor,
            Some(json!({ "document_id": receipt_doc, "page_no": 1, "title": "Proof of purchase" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let r = app
        .call(
            Method::POST,
            "/api/house-essentials",
            &app.editor,
            Some(
                json!({ "title": "Fridge paperwork", "body": "Kept in the blue folder",
                         "document_id": receipt_doc }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    Fixture {
        kitchen,
        dishwasher,
        fridge,
        boiler,
        receipt_bytes,
        receipt_doc_bytes,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn binder_has_cover_essentials_and_one_page_per_device() {
    let app = app();
    let fx = fixture(&app).await;
    let r = app
        .call(
            Method::PUT,
            "/api/handover/settings",
            &app.admin,
            Some(json!({ "household_name": "The Testers" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let (status, pdf) = app.make(&app.editor, json!({ "kind": "binder" })).await;
    assert!(pdf.starts_with(b"%PDF-"));
    // Cover + essentials + 3 devices.
    assert_eq!(page_count(&pdf), 5);
    assert_eq!(status["total"], 5);
    assert_eq!(status["done"], 5);
    assert_eq!(status["kind"], "binder");
    assert!(
        status["filename"]
            .as_str()
            .unwrap()
            .starts_with("House binder - The Testers - ")
    );
    // The pinned page is embedded as a rendered image (with PDFium).
    if !pdfium() {
        return;
    }
    assert!(String::from_utf8_lossy(&pdf).contains("/DCTDecode"));
    let texts = page_texts(&pdf);
    assert_eq!(texts.len(), 5);
    assert!(texts[0].contains("The Testers") && texts[0].contains("House binder"));
    assert!(texts[0].contains(BASE));
    assert!(texts[1].contains("House essentials") && texts[1].contains("Main water shut-off"));
    assert!(texts[1].contains("under the stairs") && !texts[1].contains("**"));
    // Grouped by location: Basement › Boiler room, then Kitchen (Dishwasher,
    // Fridge).
    assert!(texts[2].contains("VC206-5-5"));
    assert!(texts[2].contains("Basement › Boiler room"), "{}", texts[2]);
    assert!(texts[2].contains("Bleed the radiators"));
    assert!(texts[3].contains("SMV4HCX48E") && texts[3].contains("FD-9912-77"));
    assert!(texts[3].contains("649.00 EUR"));
    assert!(texts[3].contains("Error code table") && texts[3].contains("p. 2"));
    assert!(texts[3].contains("E24") && texts[3].contains("Meaning of E24"));
    assert!(!texts[3].contains("E99"), "suggested cards are not printed");
    assert!(texts[4].contains("KGN39VI45"));
    // The device page's QR code opens the device.
    let doc = pdf::engine().unwrap().open_bytes(pdf.clone()).unwrap();
    let img = doc.render_gray(3, 200.0).unwrap();
    drop(doc);
    let codes = decode_all(&img);
    assert_eq!(
        codes,
        vec![format!("{BASE}/device/{}", fx.dishwasher)],
        "the device QR code"
    );
    // The cover's code opens the instance.
    let doc = pdf::engine().unwrap().open_bytes(pdf).unwrap();
    let img = doc.render_gray(0, 150.0).unwrap();
    drop(doc);
    assert_eq!(decode_all(&img), vec![BASE.to_owned()]);
    let all = texts.join("\n");
    assert!(all.contains("Receipt 649 EUR") && all.contains("paid 199 EUR"));
    assert!(all.contains("cost me 120 EUR"));

    // Redacted: the receipt is gone everywhere (essential place, pinned
    // page, caption), free-text amounts are replaced, the rest stays.
    let (_, pdf) = app
        .make(&app.editor, json!({ "kind": "binder", "redact": true }))
        .await;
    let texts = page_texts(&pdf);
    let all = texts.join("\n");
    assert!(all.contains("Fridge paperwork") && all.contains("blue folder"));
    assert!(all.contains("Error code table") && all.contains("white"));
    assert!(all.contains("[redacted]"));
    for p in [
        "Receipt 649",
        "Proof of purchase",
        "paid 199",
        "cost me 120",
        "1.299,00",
        "649.00",
        "Kaufpreis",
        "1299.99",
    ] {
        assert!(!all.contains(p), "{p} in the redacted binder");
    }
    assert_eq!(
        String::from_utf8_lossy(&pdf).matches("/DCTDecode").count(),
        1
    );
    let _ = (fx.kitchen, fx.fridge, fx.boiler);
}

#[tokio::test(flavor = "multi_thread")]
async fn bundles_hold_manuals_facts_and_optionally_receipts() {
    let app = app();
    let fx = fixture(&app).await;
    // Full bundle of the kitchen with receipts.
    let (status, zip) = app
        .make(
            &app.editor,
            json!({ "kind": "bundle", "location_id": fx.kitchen, "include_receipts": true }),
        )
        .await;
    assert!(
        status["filename"]
            .as_str()
            .unwrap()
            .starts_with("Handover - Kitchen - ")
    );
    let entries = unzip(&zip);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    for want in [
        "README.txt",
        "binder.pdf",
        "facts.json",
        "facts.csv",
        "manuals/Dishwasher/smv4-manual.pdf",
        "receipts/Dishwasher/kassenbon.pdf",
        "warranty-cards/Dishwasher/garantie.pdf",
        "receipts/Fridge/Receipt 649 EUR.pdf",
    ] {
        assert!(names.contains(&want), "{want} in {names:?}");
    }
    assert!(!names.iter().any(|n| n.contains("Boiler")), "{names:?}");
    let get = |name: &str| &entries.iter().find(|(n, _)| n == name).unwrap().1;
    assert_eq!(get("receipts/Dishwasher/kassenbon.pdf"), &fx.receipt_bytes);
    let facts: Value = serde_json::from_slice(get("facts.json")).unwrap();
    assert_eq!(facts["devices"].as_array().unwrap().len(), 2);
    assert_eq!(facts["devices"][0]["model"], "SMV4HCX48E");
    assert_eq!(facts["devices"][0]["price"], "649.00 EUR");
    assert_eq!(
        facts["devices"][0]["url"],
        format!("{BASE}/device/{}", fx.dishwasher)
    );
    let csv = String::from_utf8(get("facts.csv").clone()).unwrap();
    assert!(csv.starts_with("id,name,location,"));
    assert!(csv.contains("SMV4HCX48E") && csv.contains("649.00 EUR"));
    let binder = get("binder.pdf");
    assert_eq!(page_count(binder), 3, "cover + 2 kitchen devices");
    if pdfium() {
        // Unredacted, the pinned receipt page is printed too.
        let raw = String::from_utf8_lossy(binder);
        assert_eq!(raw.matches("/DCTDecode").count(), 2);
        assert!(page_texts(binder).join("\n").contains("Receipt 649 EUR"));
    }

    // Redacted: no price strings, no receipt files (even when asked to
    // include receipts); warranty cards stay.
    let (_, zip) = app
        .make(
            &app.editor,
            json!({ "kind": "bundle", "location_id": fx.kitchen, "redact": true,
                    "include_receipts": true }),
        )
        .await;
    let entries = unzip(&zip);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        !names.iter().any(|n| n.starts_with("receipts/")),
        "{names:?}"
    );
    assert!(names.contains(&"warranty-cards/Dishwasher/garantie.pdf"));
    assert!(names.contains(&"manuals/Dishwasher/smv4-manual.pdf"));
    for (name, data) in &entries {
        assert_ne!(data, &fx.receipt_bytes, "{name} is the receipt");
        assert_ne!(
            data, &fx.receipt_doc_bytes,
            "{name} is the receipt document"
        );
    }
    let prices = [
        "649.00",
        "649,00",
        "64900",
        "649 EUR",
        "1299.99",
        "129999",
        "Kaufpreis",
        "paid 199",
        "cost me 120",
        "1.299,00",
        "Receipt 649",
        "Proof of purchase",
    ];
    for (name, data) in &entries {
        let text = String::from_utf8_lossy(data);
        for p in prices {
            assert!(!text.contains(p), "{p} in {name}");
            assert!(!name.contains(p), "{p} in the entry name {name}");
        }
    }
    let facts: Value =
        serde_json::from_slice(&entries.iter().find(|(n, _)| n == "facts.json").unwrap().1)
            .unwrap();
    assert_eq!(facts["prices_redacted"], true);
    assert!(facts["devices"][0].get("price").is_none());
    assert_eq!(facts["devices"][0]["custom_fields"]["Colour"], "white");
    assert!(facts["devices"][0]["custom_fields"].get("Notes").is_none());
    assert!(facts["devices"][0]["custom_fields"].get("Remark").is_none());
    assert_eq!(facts["devices"][0]["warranty_notes"], "[redacted]");
    let csv = String::from_utf8(
        entries
            .iter()
            .find(|(n, _)| n == "facts.csv")
            .unwrap()
            .1
            .clone(),
    )
    .unwrap();
    assert!(!csv.lines().next().unwrap().contains("price"));
    if pdfium() {
        let binder = &entries.iter().find(|(n, _)| n == "binder.pdf").unwrap().1;
        let text = page_texts(binder).join("\n");
        assert!(text.contains("SMV4HCX48E") && text.contains("KGN39VI45"));
        assert!(text.contains("left out of this copy"));
        for p in prices {
            assert!(!text.contains(p), "{p} in the binder text");
        }
        // Only the dishwasher's manual page is rendered, not the receipt.
        let raw = String::from_utf8_lossy(binder);
        assert_eq!(raw.matches("/DCTDecode").count(), 1, "one excerpt image");
    }

    // Without receipts (default), no receipt document among the manuals.
    let (_, zip) = app
        .make(
            &app.editor,
            json!({ "kind": "bundle", "device_id": fx.fridge }),
        )
        .await;
    let names: Vec<String> = unzip(&zip).into_iter().map(|(n, _)| n).collect();
    assert!(!names.iter().any(|n| n.contains("Receipt")), "{names:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn continuity_kit_has_the_admin_text_and_no_secrets() {
    let app = app();
    let r = app
        .call(
            Method::PUT,
            "/api/settings/public-url",
            &app.admin,
            Some(json!({ "public_base_url": BASE })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let settings = json!({
        "household_name": "The Testers",
        "binder_location": "Blue folder in the kitchen drawer",
        "offline_copy_location": "USB stick in the safe",
        "contacts": "Plumber Jo Weber 0170 1234567",
        "access": "Only from the home Wi-Fi",
        "notes": "Grandma knows where the spare key is."
    });
    let r = app
        .call(
            Method::PUT,
            "/api/handover/settings",
            &app.admin,
            Some(settings.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json(), settings);
    // Secrets that exist on the instance: the users' API tokens and a
    // notification channel secret.
    let r = app
        .call(
            Method::POST,
            "/api/notify/channels",
            &app.admin,
            Some(
                json!({ "kind": "ntfy", "name": "Phone", "secret": "tk_ntfy_secret_99",
                         "config": { "url": "https://ntfy.example.com", "topic": "house" } }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let channel_secret = Some("tk_ntfy_secret_99");
    // A real password hash for the admin.
    app.db
        .connect()
        .unwrap()
        .execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            manualhive_db::rusqlite::params![
                "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$Zm9vYmFyYmF6cXV4",
                app.admin_id
            ],
        )
        .unwrap();
    let (status, pdf) = app.make(&app.admin, json!({ "kind": "continuity" })).await;
    assert_eq!(page_count(&pdf), 1);
    assert_eq!(status["kind"], "continuity");
    let raw = String::from_utf8_lossy(&pdf).to_lowercase();
    for secret in [&app.admin, &app.editor, &app.reader]
        .into_iter()
        .map(|s| s.to_lowercase())
        .chain(channel_secret.map(str::to_owned))
    {
        assert!(!raw.contains(&secret), "a secret is in the kit");
    }
    for word in ["password", "token"] {
        assert!(!raw.contains(word), "{word}");
    }
    assert!(!raw.contains("argon2id"), "no password hash");
    if !pdfium() {
        return;
    }
    let text = page_texts(&pdf).join("\n");
    for s in [
        "If the admin isn't around",
        "The Testers",
        "Blue folder in the kitchen drawer",
        "USB stick in the safe",
        "Plumber Jo Weber 0170 1234567",
        "Only from the home Wi-Fi",
        "Grandma knows where the spare key is.",
        "Alex Admin",
        BASE,
    ] {
        assert!(text.contains(s), "{s} in {text}");
    }
    let lower = text.to_lowercase();
    assert!(!lower.contains("password") && !lower.contains("token"));
    let doc = pdf::engine().unwrap().open_bytes(pdf).unwrap();
    let img = doc.render_gray(0, 150.0).unwrap();
    drop(doc);
    assert_eq!(decode_all(&img), vec![BASE.to_owned()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_csrf_validation_and_job_privacy() {
    let app = app();
    let fx = fixture(&app).await;
    let jobs = "/api/handover/jobs";
    // Readers can neither start jobs nor read the settings.
    let r = app
        .call(
            Method::POST,
            jobs,
            &app.reader,
            Some(json!({ "kind": "binder" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(Method::GET, "/api/handover/settings", &app.reader, None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Editors read the settings but only admins change them or print the kit.
    let r = app
        .call(Method::GET, "/api/handover/settings", &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["household_name"], "");
    let r = app
        .call(
            Method::PUT,
            "/api/handover/settings",
            &app.editor,
            Some(json!({ "household_name": "x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(
            Method::POST,
            jobs,
            &app.editor,
            Some(json!({ "kind": "continuity" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Anonymous.
    let r = app
        .send(Method::POST, jobs, None, Some(json!({ "kind": "binder" })))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // A cookie session without the CSRF header is refused.
    let cookie = {
        let conn = app.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, "cookie", None, "x", Role::Editor).unwrap();
        let secret = "a-cookie-session-secret-for-p2-12";
        manualhive_db::sessions::create(
            &conn,
            &hash_token(secret),
            u.id,
            manualhive_db::now_ms() + 3_600_000,
            None,
        )
        .unwrap();
        format!("mh_session={secret}")
    };
    let r = app
        .send(
            Method::POST,
            jobs,
            Some((&cookie, true)),
            Some(json!({ "kind": "binder" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.json());
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(jobs)
        .header(header::COOKIE, &cookie)
        .header(CSRF_HEADER, "1")
        .header(header::CONTENT_TYPE, "application/json");
    req = req.header(header::ACCEPT, "application/json");
    let res = app
        .router
        .clone()
        .oneshot(
            req.body(Body::from(json!({ "kind": "continuity" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "CSRF passes, role does not"
    );
    // Validation.
    for (body, status) in [
        (json!({ "kind": "poster" }), StatusCode::BAD_REQUEST),
        (json!({ "kind": "bundle" }), StatusCode::BAD_REQUEST),
        (
            json!({ "kind": "bundle", "location_id": fx.kitchen, "device_id": fx.fridge }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "kind": "binder", "device_id": fx.fridge }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "kind": "bundle", "device_id": 999 }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "kind": "bundle", "location_id": 999 }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "kind": "binder", "extra": 1 }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({ "kind": "binder", "base_url": "ftp://x" }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let r = app
            .call(Method::POST, jobs, &app.editor, Some(body.clone()))
            .await;
        assert_eq!(r.status, status, "{body}: {}", r.json());
    }
    // An empty location.
    let r = app
        .call(
            Method::POST,
            "/api/locations",
            &app.editor,
            Some(json!({ "name": "Attic" })),
        )
        .await;
    let attic = r.json()["id"].as_i64().unwrap();
    let r = app
        .call(
            Method::POST,
            jobs,
            &app.editor,
            Some(json!({ "kind": "bundle", "location_id": attic })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A job and its file belong to its maker (and admins).
    let r = app
        .call(
            Method::POST,
            jobs,
            &app.editor,
            Some(json!({ "kind": "bundle", "device_id": fx.boiler })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
    let id = r.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 32);
    app.wait(&app.editor, &id).await;
    for path in [format!("{jobs}/{id}"), format!("{jobs}/{id}/file")] {
        let r = app.call(Method::GET, &path, &app.editor2, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        let r = app.call(Method::GET, &path, &app.reader, None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}");
        let r = app.call(Method::GET, &path, &app.admin, None).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
    }
    let r = app
        .call(
            Method::GET,
            &format!("{jobs}/nonsense/file"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Settings validation.
    let r = app
        .call(
            Method::PUT,
            "/api/handover/settings",
            &app.admin,
            Some(json!({ "notes": "x".repeat(3000) })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn qr_codes_need_a_public_address() {
    let app = app();
    let r = app
        .call(
            Method::POST,
            "/api/handover/jobs",
            &app.editor,
            Some(json!({ "kind": "binder" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "no_public_url");
    // A confirmed address in the request works, even for an empty library.
    let (_, pdf) = app
        .make(
            &app.editor,
            json!({ "kind": "binder", "base_url": "http://192.168.1.20:8080/" }),
        )
        .await;
    assert_eq!(page_count(&pdf), 2, "cover and essentials");
    // The kit works without one.
    let (_, pdf) = app.make(&app.admin, json!({ "kind": "continuity" })).await;
    assert_eq!(page_count(&pdf), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_job_at_a_time() {
    let app = app();
    let fx = fixture(&app).await;
    // Make the library big enough that the first job is still running.
    {
        let conn = app.db.connect().unwrap();
        for i in 0..150 {
            manualhive_db::devices::create(
                &conn,
                DEFAULT_SPACE_ID,
                &manualhive_db::devices::DeviceInput {
                    name: format!("Lamp {i}"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    let r = app
        .call(
            Method::POST,
            "/api/handover/jobs",
            &app.editor,
            Some(json!({ "kind": "binder" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let second = app
        .call(
            Method::POST,
            "/api/handover/jobs",
            &app.editor,
            Some(json!({ "kind": "bundle", "device_id": fx.boiler })),
        )
        .await;
    let first = app.wait(&app.editor, &id).await;
    if second.status == StatusCode::CONFLICT {
        assert_eq!(second.json()["error"], "busy");
        assert!(!second.header(header::RETRY_AFTER).is_empty());
    } else {
        // The first job was already done (fast machine).
        assert_eq!(second.status, StatusCode::ACCEPTED);
    }
    assert_eq!(first["state"], "done");
    assert_eq!(first["total"], 2 + 153);
}

/// Whether output text mentions the fixture amount (or any euro sign).
fn leaks(text: &str) -> Option<&'static str> {
    ["499", "€", "1.299,00", "EUR"]
        .into_iter()
        .find(|p| text.contains(p))
}

/// Every free-text field of a library holds "499 €" (device and location
/// names excepted: they are not scanned, see `handover::redact`). A
/// redacted bundle and binder must not show the amount anywhere: not in
/// any ZIP entry (each is checked, whatever it is: link stubs,
/// facts.json, facts.csv, README, the binder's text via PDFium, copied
/// files), not in any entry name, and no receipt file at all.
#[tokio::test(flavor = "multi_thread")]
async fn redaction_covers_every_output_of_every_field() {
    let app = app();
    // Fails here (not later, silently) when MANUALHIVE_REQUIRE_PDFIUM=1
    // and PDFium is missing.
    let have_pdfium = pdfium();
    let amount = "499 €";
    let r = app
        .call(
            Method::PUT,
            "/api/settings/public-url",
            &app.admin,
            Some(json!({ "public_base_url": BASE })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let r = app
        .call(
            Method::PUT,
            "/api/handover/settings",
            &app.admin,
            Some(json!({ "household_name": format!("Home {amount}") })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let r = app
        .call(
            Method::POST,
            "/api/locations",
            &app.editor,
            Some(json!({ "name": "Kitchen" })),
        )
        .await;
    let kitchen = r.json()["id"].as_i64().unwrap();
    let r = app
        .call(
            Method::POST,
            "/api/devices",
            &app.editor,
            Some(json!({
                "name": "Kettle", "location_id": kitchen,
                "brand": format!("Brand {amount}"), "model": format!("Model {amount}"),
                "serial": format!("SN {amount}"), "category": format!("Cat {amount}"),
                "device_type": format!("Type {amount}"), "seller": format!("MediaMarkt, {amount}"),
                "purchase_date": "2024-03-02", "price_cents": 49_900, "currency": "EUR",
                "warranty_end": "2099-01-01", "warranty_notes": format!("Extended, {amount}"),
                "custom_fields": { "Notes": amount, "Purchase": 499, "Bought for": "1.299,00",
                                   "Colour": "white" }
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let kettle = r.json()["id"].as_i64().unwrap();

    // Documents: a titled manual, one named only by its PDF metadata, one
    // by its file name, a link with notes and timestamp labels, a receipt.
    let manual = app.document(
        kettle,
        &text_pdf(&[&["Kettle manual"], &["Descaling"]]),
        "kettle.pdf",
        DocType::Manual,
        2,
    );
    let by_meta = app.document(
        kettle,
        &text_pdf(&[&["Quick start"]]),
        "quick.pdf",
        DocType::Manual,
        1,
    );
    app.document(
        kettle,
        &text_pdf(&[&["Spare parts"]]),
        &format!("parts {amount}.pdf"),
        DocType::Manual,
        1,
    );
    let receipt_bytes = text_pdf(&[&["RECEIPT", "Kettle"]]);
    let receipt = app.document(kettle, &receipt_bytes, "bon.pdf", DocType::Receipt, 1);
    let attachment_receipt = text_pdf(&[&["KASSENBON"]]);
    let card_bytes = text_pdf(&[&["Warranty card"]]);
    let assignee;
    {
        let conn = app.db.connect().unwrap();
        for (id, title) in [
            (manual, format!("Manual {amount}")),
            (receipt, format!("Receipt {amount}")),
        ] {
            let doc = documents::get(&conn, id).unwrap();
            documents::update_meta(
                &conn,
                id,
                &documents::DocumentMeta {
                    title: Some(title),
                    doc_type: doc.doc_type,
                    provenance: Default::default(),
                },
            )
            .unwrap();
        }
        documents::set_pdf_info(
            &conn,
            by_meta,
            1,
            Some(&json!({ "Title": format!("Quick start {amount}") })),
        )
        .unwrap();
        let (link, _) = manualhive_db::links::create(
            &conn,
            &manualhive_db::links::NewLink {
                space_id: DEFAULT_SPACE_ID,
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                title: Some(format!("Video {amount}")),
                notes: format!("Bought the PDF for {amount}"),
                timestamps: vec![manualhive_db::links::Timestamp {
                    seconds: 42,
                    label: format!("Spare part {amount}"),
                }],
                doc_type: None,
            },
        )
        .unwrap();
        documents::link(&conn, kettle, link.id).unwrap();
        // A link whose address carries the amount.
        let (shop, _) = manualhive_db::links::create(
            &conn,
            &manualhive_db::links::NewLink {
                space_id: DEFAULT_SPACE_ID,
                url: "https://shop.example/kettle?price=499&eur=1".into(),
                title: Some("Shop page".into()),
                notes: String::new(),
                timestamps: vec![],
                doc_type: None,
            },
        )
        .unwrap();
        documents::link(&conn, kettle, shop.id).unwrap();
        for (kind, bytes, name) in [
            (
                AttachmentKind::Receipt,
                &attachment_receipt,
                format!("kassenbon {amount}.pdf"),
            ),
            (
                AttachmentKind::WarrantyCard,
                &card_bytes,
                format!("garantie {amount}.pdf"),
            ),
        ] {
            let sha = app.store(bytes);
            warranty::add_attachment(
                &conn,
                &NewAttachment {
                    device_id: kettle,
                    kind,
                    sha256: &sha,
                    mime: "application/pdf",
                    filename: &name,
                    size: bytes.len() as i64,
                    created_by: None,
                },
            )
            .unwrap();
        }
        assignee = manualhive_db::users::create(
            &conn,
            "pat",
            Some(&format!("Pat {amount}")),
            "x",
            Role::Editor,
        )
        .unwrap()
        .id;
    }
    for (doc, page, title) in [
        (manual, 2, format!("Pin {amount}")),
        (receipt, 1, "Proof".into()),
    ] {
        let r = app
            .call(
                Method::POST,
                &format!("/api/devices/{kettle}/pins"),
                &app.editor,
                Some(json!({ "document_id": doc, "page_no": page, "title": title })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    }
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{kettle}/codes"),
            &app.editor,
            Some(
                json!({ "code": "E1", "meaning": format!("Meaning {amount}"),
                         "remedy": format!("Remedy {amount}") }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let card = r.json()["id"].as_i64().unwrap();
    let r = app
        .call(
            Method::PATCH,
            &format!("/api/code-cards/{card}"),
            &app.editor,
            Some(json!({ "status": "confirmed" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{kettle}/tasks"),
            &app.editor,
            Some(
                json!({ "title": format!("Descale {amount}"), "every": 3, "unit": "month",
                         "assignee_id": assignee, "notes": format!("Kit {amount}") }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let r = app
        .call(
            Method::POST,
            "/api/house-essentials",
            &app.editor,
            Some(
                json!({ "title": format!("Water {amount}"), "body": format!("**Lever** {amount}"),
                         "document_id": receipt }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());

    // Unredacted, the amount reaches every kind of output (so the checks
    // below are meaningful).
    let (_, zip) = app
        .make(
            &app.editor,
            json!({ "kind": "bundle", "location_id": kitchen, "include_receipts": true }),
        )
        .await;
    let entries = unzip(&zip);
    let text_of = |name: &str| {
        String::from_utf8_lossy(&entries.iter().find(|(n, _)| n.ends_with(name)).unwrap().1)
            .into_owned()
    };
    assert!(text_of("facts.json").matches(amount).count() >= 9);
    assert!(text_of("facts.csv").contains(amount));
    let stubs: String = entries
        .iter()
        .filter(|(n, _)| n.ends_with(".html"))
        .map(|(_, d)| String::from_utf8_lossy(d).into_owned())
        .collect();
    assert!(stubs.contains("Bought the PDF for") && stubs.contains("Spare part"));
    assert!(stubs.contains("price=499"), "{stubs}");
    assert!(entries.iter().any(|(n, _)| n.contains("garantie 499")));
    if have_pdfium {
        // The binder's document title and outline carry the amount too.
        let binder = &entries.iter().find(|(n, _)| n == "binder.pdf").unwrap().1;
        let (meta, outline) = pdf_title_and_outline(binder);
        assert!(meta.contains("499"), "{meta}");
        assert!(!outline.is_empty());
    }

    let check = |what: &str, entries: &[(String, Vec<u8>)]| {
        for (name, data) in entries {
            assert_eq!(leaks(name), None, "{what}: entry name {name}");
            assert_ne!(data, &receipt_bytes, "{what}: {name} is the receipt");
            assert_ne!(data, &attachment_receipt, "{what}: {name} is the receipt");
            if name.ends_with(".pdf") {
                if have_pdfium {
                    let text = page_texts(data).join("\n");
                    assert_eq!(leaks(&text), None, "{what}: {name}: {text}");
                    assert!(!text.contains("RECEIPT") && !text.contains("KASSENBON"));
                    // The document information and the outline as well.
                    let (meta, outline) = pdf_title_and_outline(data);
                    assert_eq!(leaks(&meta), None, "{what}: {name}: Info {meta}");
                    for title in &outline {
                        assert_eq!(leaks(title), None, "{what}: {name}: outline {title}");
                    }
                }
            } else {
                let text = String::from_utf8_lossy(data);
                assert_eq!(leaks(&text), None, "{what}: {name}: {text}");
            }
        }
    };
    let (status, zip) = app
        .make(
            &app.editor,
            json!({ "kind": "bundle", "location_id": kitchen, "redact": true,
                    "include_receipts": true }),
        )
        .await;
    assert_eq!(leaks(status["filename"].as_str().unwrap()), None);
    let entries = unzip(&zip);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    for want in ["README.txt", "binder.pdf", "facts.json", "facts.csv"] {
        assert!(names.contains(&want), "{want} in {names:?}");
    }
    assert!(names.iter().any(|n| n.ends_with(".html")), "{names:?}");
    assert!(
        names.iter().any(|n| n.starts_with("warranty-cards/")),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.starts_with("receipts/")),
        "{names:?}"
    );
    check("redacted bundle", &entries);
    let facts: Value =
        serde_json::from_slice(&entries.iter().find(|(n, _)| n == "facts.json").unwrap().1)
            .unwrap();
    assert_eq!(
        facts["devices"][0]["custom_fields"],
        json!({ "Colour": "white" })
    );
    assert_eq!(facts["devices"][0]["name"], "Kettle");
    if have_pdfium {
        let binder = &entries.iter().find(|(n, _)| n == "binder.pdf").unwrap().1;
        let text = page_texts(binder).join("\n");
        assert!(text.contains("Kettle") && text.contains("white"), "{text}");
        let (meta, outline) = pdf_title_and_outline(binder);
        assert!(meta.contains("Title"), "the binder has a title: {meta}");
        assert!(outline.iter().any(|t| t.contains("Kettle")), "{outline:?}");
        let raw = String::from_utf8_lossy(binder);
        assert_eq!(raw.matches("/DCTDecode").count(), 1, "only the manual page");
    }

    // The house binder (with the essentials) as well.
    let (status, pdf) = app
        .make(&app.editor, json!({ "kind": "binder", "redact": true }))
        .await;
    assert_eq!(leaks(status["filename"].as_str().unwrap()), None);
    check("redacted binder", &[("binder.pdf".to_owned(), pdf)]);
}

/// A client that goes away while the job is being prepared (a big library
/// takes a while to read) must not keep the single job slot taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_request_frees_the_job_slot() {
    let app = app();
    let r = app
        .call(
            Method::PUT,
            "/api/settings/public-url",
            &app.admin,
            Some(json!({ "public_base_url": BASE })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    {
        let mut conn = app.db.connect().unwrap();
        let tx = conn.transaction().unwrap();
        for i in 0..4000 {
            manualhive_db::devices::create(
                &tx,
                DEFAULT_SPACE_ID,
                &manualhive_db::devices::DeviceInput {
                    name: format!("Lamp {i}"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    let request = || {
        Request::builder()
            .method(Method::POST)
            .uri("/api/handover/jobs")
            .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "kind": "binder" }).to_string()))
            .unwrap()
    };
    // Drop the handler future at different points of its work.
    for ms in [2, 5, 10, 20, 40, 80, 160] {
        let res = tokio::time::timeout(
            Duration::from_millis(ms),
            app.router.clone().oneshot(request()),
        )
        .await;
        if let Ok(res) = res {
            // It finished in time: let that job end before the next try.
            let res = res.unwrap();
            if res.status() == StatusCode::CONFLICT {
                // An earlier cancelled request is still reading the library.
                continue;
            }
            assert_eq!(res.status(), StatusCode::ACCEPTED);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let id = serde_json::from_slice::<Value>(&body).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
            app.wait(&app.editor, &id).await;
        }
    }
    // The slot is free once the last abandoned library read is over (the
    // slot is held until then): a new job is accepted, not
    // answered with 409 for good.
    let mut r = None;
    for _ in 0..600 {
        let reply = app
            .call(
                Method::POST,
                "/api/handover/jobs",
                &app.editor,
                Some(json!({ "kind": "binder" })),
            )
            .await;
        if reply.status != StatusCode::CONFLICT {
            r = Some(reply);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r = r.expect("the slot was never freed");
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
    let id = r.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(app.wait(&app.editor, &id).await["state"], "done");
}
