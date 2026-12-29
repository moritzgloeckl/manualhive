//! Slim edition against the real router, a real SQLite file, the
//! real ingest pipeline and PDFium: a 300-page multilingual manual
//! (generated here, see `manualhive_ingest::fixtures::slim_manual_pdf`)
//! slims to exactly the expected pages, in the expected order, with the
//! page map as data and printed; the job lifecycle (create, poll, fetch,
//! owner only, one at a time) and who may make one (readers yes, other
//! spaces and guests no; never receipts).
//!
//! Skipped without PDFium unless MANUALHIVE_REQUIRE_PDFIUM=1.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents;
use manualhive_db::pins::{self, PinInput};
use manualhive_db::spaces::{self, DEFAULT_SPACE_ID, Membership};
use manualhive_ingest::fixtures::slim_manual_pdf;
use manualhive_ingest::pdf;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::handover::Kind;
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

fn pdfium() -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED: PDFium not found");
    false
}

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    admin: String,
    editor: String,
    reader: String,
    /// An editor who is only a reader in the first space.
    space_reader: String,
    /// A user of another space only.
    outsider: String,
}

fn token(db: &Database, name: &str, role: Role) -> (String, i64) {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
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
    let (space_reader, sr_id) = token(&db, "sr", Role::Editor);
    let (outsider, out_id) = token(&db, "out", Role::Editor);
    {
        let conn = db.connect().unwrap();
        let other = spaces::create(&conn, "Holiday flat").unwrap();
        spaces::set_memberships(
            &conn,
            sr_id,
            &[Membership {
                space_id: DEFAULT_SPACE_ID,
                role: Role::Reader,
            }],
        )
        .unwrap();
        spaces::set_memberships(
            &conn,
            out_id,
            &[Membership {
                space_id: other.id,
                role: Role::Editor,
            }],
        )
        .unwrap();
    }
    App {
        router: router(state.clone()),
        admin: token(&db, "boss", Role::Admin).0,
        editor: token(&db, "ed", Role::Editor).0,
        reader: token(&db, "rd", Role::Reader).0,
        space_reader,
        outsider,
        state,
        db,
        _dir: dir,
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&self.bytes)))
    }
}

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<(String, Vec<u8>)>,
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        } else {
            req = req.header("X-ManualHive-CSRF", "1");
        }
        let body = match body {
            Some((ct, bytes)) => {
                req = req.header(header::CONTENT_TYPE, ct);
                Body::from(bytes)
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
        self.send(
            method,
            path,
            Some(token),
            body.map(|v| ("application/json".to_owned(), v.to_string().into_bytes())),
        )
        .await
    }

    /// Uploads a PDF as the editor and processes it with the real pipeline.
    async fn upload(&self, name: &str, bytes: &[u8]) -> i64 {
        let boundary = "----mh-slim-test";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/pdf\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let r = self
            .send(
                Method::POST,
                "/api/documents",
                Some(&self.editor),
                Some((format!("multipart/form-data; boundary={boundary}"), body)),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
        let id = r.json()["documents"][0]["id"].as_i64().unwrap();
        let ingest = self.state.ingest.clone();
        tokio::task::spawn_blocking(move || ingest.run_until_idle().unwrap())
            .await
            .unwrap();
        id
    }

    /// Starts a slim edition and waits for it; returns the final status and
    /// the PDF.
    async fn slim(&self, token: &str, device: i64, opts: Value) -> (Value, Vec<u8>) {
        let r = self
            .call(
                Method::POST,
                &format!("/api/devices/{device}/slim"),
                token,
                Some(opts),
            )
            .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        assert_eq!(r.json()["kind"], "slim");
        let status = self.wait(token, &id).await;
        assert_eq!(status["state"], "done", "{status}");
        let f = self
            .call(Method::GET, &format!("/api/slim/{id}/file"), token, None)
            .await;
        assert_eq!(f.status, StatusCode::OK);
        assert_eq!(f.headers[header::CONTENT_TYPE], "application/pdf");
        assert_eq!(f.headers[header::CACHE_CONTROL], "no-store");
        assert!(
            f.headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment;")
        );
        assert_eq!(status["bytes"], f.bytes.len() as u64);
        (status, f.bytes)
    }

    async fn wait(&self, token: &str, id: &str) -> Value {
        for _ in 0..1200 {
            let s = self
                .call(Method::GET, &format!("/api/slim/{id}"), token, None)
                .await;
            assert_eq!(s.status, StatusCode::OK, "{}", s.json());
            let v = s.json();
            if v["state"] != "running" {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("slim job {id} did not finish");
    }
}

/// Texts of every page of a PDF.
fn page_texts(bytes: &[u8]) -> Vec<String> {
    let doc = pdf::engine().unwrap().open_bytes(bytes.to_vec()).unwrap();
    (0..doc.page_count())
        .map(|i| doc.extract_page(i).unwrap().text)
        .collect()
}

fn pages(r: std::ops::RangeInclusive<i64>) -> Vec<i64> {
    r.collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_multilingual_manual_slims_to_the_expected_pages() {
    if !pdfium() {
        return;
    }
    let app = app();
    // The household reads English and German.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/languages",
            &app.admin,
            Some(json!({"languages": ["en", "de"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let fixture = slim_manual_pdf();
    let manual = app.upload("wm3000.pdf", &fixture).await;
    let receipt = app
        .upload("receipt.pdf", &manualhive_ingest::fixtures::numbered_pdf(1))
        .await;
    let spec = app
        .upload("spec.pdf", &manualhive_ingest::fixtures::numbered_pdf(2))
        .await;
    let device = {
        let conn = app.db.connect().unwrap();
        for (id, t) in [
            (manual, "manual"),
            (receipt, "receipt"),
            (spec, "spec_sheet"),
        ] {
            conn.execute("UPDATE documents SET doc_type = ?1 WHERE id = ?2", (t, id))
                .unwrap();
            assert_eq!(
                documents::get(&conn, id).unwrap().status.to_string(),
                "ready"
            );
        }
        let d = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: "Washing machine".into(),
                model: Some("WM-3000".into()),
                ..Default::default()
            },
        )
        .unwrap();
        for id in [manual, receipt, spec] {
            documents::link(&conn, d.id, id).unwrap();
        }
        // Pinned: a French page, an English page, an English safety page,
        // and a page of the receipt (never included).
        for (doc, page, title) in [
            (manual, 150, "Codes (FR)"),
            (manual, 30, "Filter"),
            (manual, 5, "Safety"),
            (receipt, 1, "Receipt"),
        ] {
            pins::create(
                &conn,
                d.id,
                &PinInput {
                    document_id: doc,
                    page_no: page,
                    title: title.into(),
                },
                None,
            )
            .unwrap();
        }
        d.id
    };
    let originals = page_texts(&fixture);

    // Household languages, safety pages left out, made by a reader.
    let (status, bytes) = app
        .slim(&app.reader, device, json!({"leave_out_safety": true}))
        .await;
    let res = &status["result"];
    assert_eq!(res["languages"], json!(["en", "de"]));
    let pinned = [150, 30, 5];
    let mut expected: Vec<i64> = pinned.to_vec();
    for n in pages(1..=3)
        .into_iter()
        .chain(pages(7..=63))
        .chain(pages(67..=123))
        .chain([299, 300])
    {
        if !pinned.contains(&n) {
            expected.push(n);
        }
    }
    assert_eq!(expected.len(), 121);
    let front = res["front_pages"].as_u64().unwrap() as usize;
    assert!((1..=3).contains(&front), "{front}");
    let map: Vec<(u64, i64, i64, bool)> = res["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["slim_page"].as_u64().unwrap(),
                p["document_id"].as_i64().unwrap(),
                p["page_no"].as_i64().unwrap(),
                p["pinned"].as_bool().unwrap(),
            )
        })
        .collect();
    let want: Vec<(u64, i64, i64, bool)> = expected
        .iter()
        .enumerate()
        .map(|(i, n)| ((front + i + 1) as u64, manual, *n, i < 3))
        .collect();
    assert_eq!(map, want);
    assert_eq!(res["total_pages"], (front + 121) as u64);
    let doc = &res["documents"][0];
    assert_eq!(doc["document_id"], manual);
    assert_eq!(doc["pages"], 300);
    assert_eq!(doc["kept"], 121);
    assert_eq!(doc["ranges"], "1–3, 7–29, 31–63, 67–123, 299–300");
    // FR, ES, IT sections (59 + 59 + 55 pages, one pinned) and the figure
    // pages between them (140/160, 183, 200/220, 243, 260/280 are inside).
    assert_eq!(doc["left_out_language"], 59 + 59 + 55 - 1 + 2);
    assert_eq!(doc["other_languages"], json!(["fr", "es", "it"]));
    assert_eq!(doc["left_out_safety"], 5, "4, 6, 64, 65, 66");
    let title = doc["title"].as_str().unwrap().to_owned();
    assert_eq!(res["left_out"][0]["document_id"], spec);
    assert_eq!(res["left_out"][0]["reason"], "not_a_manual");
    assert_eq!(res["left_out"].as_array().unwrap().len(), 1);
    let spec_title = res["left_out"][0]["title"].as_str().unwrap().to_owned();
    assert_eq!(res["receipts_left_out"], 1);

    // The PDF: the front pages, then the original pages with their text
    // (imported, not rasterised).
    let texts = page_texts(&bytes);
    assert_eq!(texts.len(), front + 121);
    for (i, n) in expected.iter().enumerate() {
        assert_eq!(
            texts[front + i].trim(),
            originals[(*n - 1) as usize].trim(),
            "slim page {} = original page {n}",
            front + i + 1
        );
    }
    let cover = texts[..front].join("\n");
    for want in [
        "Slim edition".to_owned(),
        "Washing machine".to_owned(),
        "WM-3000".to_owned(),
        "Languages: English and German".to_owned(),
        "Pinned pages".to_owned(),
        format!("Codes (FR) ({title}, p. 150)"),
        "p. 1–3, 7–29, 31–63, 67–123, 299–300 (121 of 300 pages)".to_owned(),
        "174 pages in other languages (French, Spanish and Italian)".to_owned(),
        "5 pages of generic safety instructions".to_owned(),
        format!("{spec_title}: not a manual"),
        "1 receipt or warranty paper: never included".to_owned(),
        "Page map".to_owned(),
        "Pinned: Codes (FR)".to_owned(),
    ] {
        assert!(cover.contains(&want), "{want:?} not on the cover:\n{cover}");
    }
    assert!(
        cover.contains(&format!("{}–{}", front + 4, front + 6)),
        "map row of pages 1–3:\n{cover}"
    );
    assert!(!cover.contains("Receipt"), "{cover}");

    // Only French, safety pages kept: the French section with the figure
    // pages on its borders, the cover and back figures; the pinned pages.
    let (status, bytes) = app
        .slim(&app.editor, device, json!({"languages": ["fr"]}))
        .await;
    let res = &status["result"];
    let got: Vec<i64> = res["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["page_no"].as_i64().unwrap())
        .collect();
    let mut want = vec![150, 30, 5];
    want.extend(
        pages(1..=3)
            .into_iter()
            .chain(pages(123..=183).into_iter().filter(|n| *n != 150))
            .chain([299, 300]),
    );
    assert_eq!(got, want);
    assert_eq!(res["documents"][0]["left_out_safety"], 0);
    assert_eq!(
        page_texts(&bytes).len(),
        res["front_pages"].as_u64().unwrap() as usize + want.len()
    );

    // Lifecycle and access.
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{device}/slim"),
            &app.space_reader,
            Some(json!({})),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::ACCEPTED,
        "a space reader may: {}",
        r.json()
    );
    let id = r.json()["id"].as_str().unwrap().to_owned();
    app.wait(&app.space_reader, &id).await;
    for (who, status) in [
        (&app.editor, StatusCode::NOT_FOUND),
        (&app.outsider, StatusCode::NOT_FOUND),
        (&app.admin, StatusCode::OK),
        (&app.space_reader, StatusCode::OK),
    ] {
        let r = app
            .call(Method::GET, &format!("/api/slim/{id}/file"), who, None)
            .await;
        assert_eq!(r.status, status);
    }
    // Another space's user does not see the device.
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{device}/slim"),
            &app.outsider,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.json());
    // Without credentials.
    let r = app
        .send(
            Method::POST,
            &format!("/api/devices/{device}/slim"),
            None,
            Some(("application/json".into(), b"{}".to_vec())),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Bad options.
    for body in [
        json!({"languages": ["english"]}),
        json!({"languages": "en"}),
        json!({"pages": 3}),
    ] {
        let r = app
            .call(
                Method::POST,
                &format!("/api/devices/{device}/slim"),
                &app.reader,
                Some(body.clone()),
            )
            .await;
        assert!(
            r.status == StatusCode::BAD_REQUEST || r.status == StatusCode::UNPROCESSABLE_ENTITY,
            "{body}: {}",
            r.status
        );
    }
    // One print job at a time: a binder holds the slot.
    let (busy, _, _) = app
        .state
        .handover
        .start(
            &Kind::Binder {
                redact: false,
                cheat_sheets: false,
            },
            1,
        )
        .unwrap();
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{device}/slim"),
            &app.reader,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["error"], "busy");
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    // A print job is not a slim job.
    let r = app
        .call(Method::GET, &format!("/api/slim/{busy}"), &app.admin, None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    app.state.handover.abandon(&busy);
    // Malformed and unknown ids.
    for id in ["x", "0123456789abcdef0123456789abcdef"] {
        let r = app
            .call(Method::GET, &format!("/api/slim/{id}"), &app.reader, None)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
}

/// A device with nothing to put in (only a receipt) answers 422, and the
/// job slot is free again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_without_manual_pages_has_no_slim_edition() {
    if !pdfium() {
        return;
    }
    let app = app();
    let receipt = app
        .upload("receipt.pdf", &manualhive_ingest::fixtures::numbered_pdf(2))
        .await;
    let device = {
        let conn = app.db.connect().unwrap();
        conn.execute(
            "UPDATE documents SET doc_type = 'receipt' WHERE id = ?1",
            [receipt],
        )
        .unwrap();
        let d = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: "Kettle".into(),
                ..Default::default()
            },
        )
        .unwrap();
        documents::link(&conn, d.id, receipt).unwrap();
        d.id
    };
    for _ in 0..2 {
        let r = app
            .call(
                Method::POST,
                &format!("/api/devices/{device}/slim"),
                &app.reader,
                Some(json!({})),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.json());
        assert_eq!(r.json()["error"], "nothing_to_include");
    }
    let r = app
        .call(
            Method::POST,
            "/api/devices/999999/slim",
            &app.reader,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// A device with these documents (`(id, doc_type, title)`), linked, and
/// these pins (`(document, page)`).
fn device_with(app: &App, name: &str, docs: &[(i64, &str, &str)], pinned: &[(i64, i64)]) -> i64 {
    let conn = app.db.connect().unwrap();
    for (id, t, title) in docs {
        conn.execute(
            "UPDATE documents SET doc_type = ?1, title = ?2 WHERE id = ?3",
            (t, title, id),
        )
        .unwrap();
    }
    let d = devices::create(
        &conn,
        DEFAULT_SPACE_ID,
        &DeviceInput {
            name: name.into(),
            ..Default::default()
        },
    )
    .unwrap();
    for (id, _, _) in docs {
        documents::link(&conn, d.id, *id).unwrap();
    }
    for (doc, page) in pinned {
        pins::create(
            &conn,
            d.id,
            &PinInput {
                document_id: *doc,
                page_no: *page,
                title: format!("Page {page}"),
            },
            None,
        )
        .unwrap();
    }
    d.id
}

/// The memory cap: a scanned manual over
/// [`slim::SOURCE_CAP_BYTES`] is left out with its pinned page, listed on
/// the cover and in the result with its size; smaller documents still go
/// in, and the page map matches the PDF. With nothing under the cap the
/// slim edition is only its cover, saying why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn documents_over_the_source_cap_are_left_out_and_listed() {
    use manualhive_ingest::fixtures::{heavy_manual_pdf, numbered_pdf};
    use manualhive_server::slim::SOURCE_CAP_BYTES;
    if !pdfium() {
        return;
    }
    let app = app();
    // Three pages of 2000×2000 noise: about 36 MB, over the 32 MiB cap.
    let big_bytes = heavy_manual_pdf(3, 2000, 11);
    assert!(big_bytes.len() as u64 > SOURCE_CAP_BYTES);
    let big = app.upload("big-scan.pdf", &big_bytes).await;
    drop(big_bytes);
    let small_bytes = heavy_manual_pdf(2, 256, 12);
    let small = app.upload("small-scan.pdf", &small_bytes).await;
    let guide_bytes = numbered_pdf(3);
    let guide = app.upload("guide.pdf", &guide_bytes).await;
    let device = device_with(
        &app,
        "Dryer",
        &[
            (big, "manual", "Big scanned manual"),
            (small, "manual", "Small scanned manual"),
            (guide, "quick_guide", "Quick guide"),
        ],
        &[(big, 2), (guide, 3)],
    );
    let (status, bytes) = app.slim(&app.reader, device, json!({})).await;
    let res = &status["result"];
    let big_size = std::fs::metadata(
        app.state
            .ingest
            .source_pdf(&documents::get(&app.db.connect().unwrap(), big).unwrap())
            .unwrap(),
    )
    .unwrap()
    .len();
    assert_eq!(
        res["left_out"],
        json!([{
            "document_id": big,
            "title": "Big scanned manual",
            "reason": "too_large",
            "bytes": big_size,
            "pinned_pages": 1
        }])
    );
    let docs: Vec<i64> = res["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["document_id"].as_i64().unwrap())
        .collect();
    assert_eq!(docs, [small, guide]);
    // The page map: the guide's pinned page, then the small scan and the
    // rest of the guide; never a page of the big one.
    let front = res["front_pages"].as_u64().unwrap() as usize;
    let map: Vec<(u64, i64, i64, bool)> = res["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["slim_page"].as_u64().unwrap(),
                p["document_id"].as_i64().unwrap(),
                p["page_no"].as_i64().unwrap(),
                p["pinned"].as_bool().unwrap(),
            )
        })
        .collect();
    let f = front as u64;
    assert_eq!(
        map,
        [
            (f + 1, guide, 3, true),
            (f + 2, small, 1, false),
            (f + 3, small, 2, false),
            (f + 4, guide, 1, false),
            (f + 5, guide, 2, false),
        ]
    );
    assert_eq!(res["total_pages"].as_u64().unwrap(), f + 5);
    let texts = page_texts(&bytes);
    assert_eq!(texts.len(), front + 5);
    let small_texts = page_texts(&small_bytes);
    let guide_texts = page_texts(&guide_bytes);
    for (slim, doc, page, _) in &map {
        let original = if *doc == small {
            &small_texts
        } else {
            &guide_texts
        };
        assert_eq!(
            texts[(*slim - 1) as usize].trim(),
            original[(*page - 1) as usize].trim(),
            "slim page {slim}"
        );
    }
    let cover = texts[..front].join("\n");
    let mb = format!("{:.0} MB", big_size as f64 / 1_048_576.0);
    let line = format!(
        "Big scanned manual: too large for a slim edition ({mb}; at most 32 MB of manuals go into one), with its 1 pinned page"
    );
    // The cover wraps long lines: compare without line breaks.
    let flat = cover.replace(['\n', '\r'], " ").replace("  ", " ");
    assert!(flat.contains(&line), "{line:?} not on the cover:\n{cover}");
    assert!(
        status["bytes"].as_u64().unwrap() < SOURCE_CAP_BYTES,
        "the big scan is not in it"
    );

    // Only the big scan: the cover alone, saying why.
    let only = device_with(
        &app,
        "Old dryer",
        &[(big, "manual", "Big scanned manual")],
        &[],
    );
    let (status, bytes) = app.slim(&app.reader, only, json!({})).await;
    let res = &status["result"];
    assert_eq!(res["pages"], json!([]));
    assert_eq!(res["documents"], json!([]));
    assert_eq!(res["left_out"][0]["reason"], "too_large");
    assert_eq!(res["total_pages"], res["front_pages"]);
    let cover = page_texts(&bytes).join("\n");
    assert!(cover.contains("No pages."), "{cover}");
    assert!(cover.contains("too large for a slim edition"), "{cover}");
}

/// Pins interleaved across two documents whose pages share one picture:
/// each document is imported once, so the slim edition holds
/// one copy of each picture however many parts the pins make, and the page
/// map still matches the PDF page by page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interleaved_pins_copy_shared_pictures_once() {
    use manualhive_ingest::fixtures::shared_image_pdf;
    if !pdfium() {
        return;
    }
    let app = app();
    // 6 pages each, one 512×512 noise picture (768 KiB) named by every page.
    const PICTURE: u64 = 512 * 512 * 3;
    let a_bytes = shared_image_pdf("Washer", 6, 1, 512, 21);
    let b_bytes = shared_image_pdf("Dryer", 6, 1, 512, 22);
    let a = app.upload("washer.pdf", &a_bytes).await;
    let b = app.upload("dryer.pdf", &b_bytes).await;
    let pins = [(a, 5), (b, 2), (a, 1), (b, 6), (a, 3), (b, 4)];
    let device = device_with(
        &app,
        "Laundry",
        &[
            (a, "manual", "Washer manual"),
            (b, "manual", "Dryer manual"),
        ],
        &pins,
    );
    let (status, bytes) = app.slim(&app.reader, device, json!({})).await;
    let res = &status["result"];
    assert_eq!(res["left_out"], json!([]), "{res}");
    let size = bytes.len() as u64;
    assert!(
        (2 * PICTURE..3 * PICTURE).contains(&size),
        "one copy of each picture, not one per pin: {size} bytes"
    );
    let front = res["front_pages"].as_u64().unwrap();
    let map: Vec<(u64, i64, i64, bool)> = res["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["slim_page"].as_u64().unwrap(),
                p["document_id"].as_i64().unwrap(),
                p["page_no"].as_i64().unwrap(),
                p["pinned"].as_bool().unwrap(),
            )
        })
        .collect();
    let mut expected: Vec<(i64, i64, bool)> = pins.iter().map(|&(d, n)| (d, n, true)).collect();
    expected.extend([2, 4, 6].map(|n| (a, n, false)));
    expected.extend([1, 3, 5].map(|n| (b, n, false)));
    let expected: Vec<(u64, i64, i64, bool)> = expected
        .into_iter()
        .enumerate()
        .map(|(i, (d, n, p))| (front + 1 + i as u64, d, n, p))
        .collect();
    assert_eq!(map, expected);
    assert_eq!(res["total_pages"].as_u64().unwrap(), front + 12);
    let texts = page_texts(&bytes);
    assert_eq!(texts.len() as u64, front + 12);
    for (slim, doc, page, _) in &map {
        let label = if *doc == a { "Washer" } else { "Dryer" };
        let head = texts[(*slim - 1) as usize]
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        assert_eq!(head, format!("{label} page {page}"), "slim page {slim}");
    }
    // The cover's page map lists the pins in the same order.
    let cover = texts[..front as usize].join("\n");
    let at = |needle: &str| {
        cover
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?}:\n{cover}"))
    };
    assert!(at("Pinned: Page 5") < at("Pinned: Page 2"), "{cover}");
}

/// A failed job names the document, never the store path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_errors_name_the_document_not_its_path() {
    use manualhive_ingest::fixtures::numbered_pdf;
    if !pdfium() {
        return;
    }
    let app = app();
    let manual = app.upload("old.pdf", &numbered_pdf(3)).await;
    let device = device_with(
        &app,
        "Fridge",
        &[(manual, "manual", "Old manual")],
        &[(manual, 3)],
    );
    let stored = app
        .state
        .ingest
        .source_pdf(&documents::get(&app.db.connect().unwrap(), manual).unwrap())
        .unwrap();
    let data_dir = app._dir.path().to_string_lossy().into_owned();
    // The stored file lost pages behind the app's back, then got damaged.
    let damaged = {
        let b = numbered_pdf(3);
        b[..b.len() / 3].to_vec()
    };
    for (bytes, want) in [
        (numbered_pdf(1), "page 3 is not in Old manual"),
        (damaged, "Old manual: "),
    ] {
        // Stored originals are read-only (STORE_FILE_MODE); only root could
        // write them without this.
        manualhive_server::store::set_mode(&stored, 0o644).unwrap();
        std::fs::write(&stored, bytes).unwrap();
        let r = app
            .call(
                Method::POST,
                &format!("/api/devices/{device}/slim"),
                &app.reader,
                Some(json!({})),
            )
            .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        let status = app.wait(&app.reader, &id).await;
        assert_eq!(status["state"], "failed", "{status}");
        let error = status["error"].as_str().unwrap();
        assert!(error.contains(want), "{error}");
        let stored_name = stored.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            !error.contains(&data_dir) && !error.contains(&stored_name) && !error.contains('/'),
            "{error}"
        );
    }
}

/// Readers share the single print slot fairly: a non-admin may start
/// [`SLIM_PER_HOUR`] slim editions an hour, then gets 429 with
/// `Retry-After`; refused starts do not count; admins are not limited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_cannot_keep_the_print_slot() {
    use manualhive_ingest::fixtures::numbered_pdf;
    use manualhive_server::handover::SLIM_PER_HOUR;
    if !pdfium() {
        return;
    }
    let app = app();
    let manual = app.upload("m.pdf", &numbered_pdf(2)).await;
    let device = device_with(&app, "Oven", &[(manual, "manual", "Oven manual")], &[]);
    let start = |token: String| {
        let app = &app;
        async move {
            app.call(
                Method::POST,
                &format!("/api/devices/{device}/slim"),
                &token,
                Some(json!({})),
            )
            .await
        }
    };
    // Refused starts (busy) are not counted.
    let (busy, _, _) = app.state.handover.start(&Kind::Continuity, 1).unwrap();
    for _ in 0..3 {
        assert_eq!(start(app.reader.clone()).await.status, StatusCode::CONFLICT);
    }
    app.state.handover.abandon(&busy);
    for i in 0..SLIM_PER_HOUR {
        let r = start(app.reader.clone()).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "start {i}: {}", r.json());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        assert_eq!(app.wait(&app.reader, &id).await["state"], "done");
    }
    let r = start(app.reader.clone()).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.json());
    assert_eq!(r.json()["error"], "rate_limited");
    let wait: u64 = r.headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((3000..=3600).contains(&wait), "{wait}");
    // Per user: another user and the admin may still start one.
    for token in [app.space_reader.clone(), app.admin.clone()] {
        let r = start(token.clone()).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        app.wait(&token, &id).await;
    }
    // Admins are never limited.
    for _ in 0..SLIM_PER_HOUR {
        let r = start(app.admin.clone()).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.json());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        app.wait(&app.admin, &id).await;
    }
}
