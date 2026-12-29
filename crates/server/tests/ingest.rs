//! Ingest through the HTTP API: upload → processing → status, pages,
//! TOC and thumbnails, against the real router, SQLite file, store and
//! PDFium. Skips with a message when PDFium is missing, unless
//! MANUALHIVE_REQUIRE_PDFIUM=1 (CI).

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use image::ImageFormat;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::{fixtures, pdf};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::Value;
use tower::ServiceExt;

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!(
        "SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh or set MANUALHIVE_PDFIUM)"
    );
    false
}

struct App {
    router: Router,
    state: AppState,
    dir: tempfile::TempDir,
    editor: String,
    reader: String,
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
        router: router(state.clone()),
        editor: token(&db, "ed", Role::Editor),
        reader: token(&db, "rd", Role::Reader),
        state,
        dir,
    }
}

impl App {
    async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<(String, Vec<u8>)>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some((ct, b)) => {
                req = req.header(header::CONTENT_TYPE, ct);
                Body::from(b)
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

    async fn get(&self, path: &str) -> Reply {
        self.request(Method::GET, path, &self.reader, None, &[])
            .await
    }

    async fn upload(&self, name: &str, bytes: &[u8]) -> Value {
        let boundary = "----mh-ingest-test";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let r = self
            .request(
                Method::POST,
                "/api/documents",
                &self.editor,
                Some((format!("multipart/form-data; boundary={boundary}"), body)),
                &[],
            )
            .await;
        assert_eq!(
            r.status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&r.bytes)
        );
        r.json()["documents"][0].clone()
    }

    /// Polls `GET /api/documents/{id}` until the status is final.
    async fn wait_final(&self, id: &Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let doc = self.get(&format!("/api/documents/{id}")).await.json();
            if doc["status"] == "ready" || doc["status"] == "failed" {
                return doc;
            }
            assert!(Instant::now() < deadline, "not processed in 10 s: {doc}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn uploaded_pdf_is_processed_with_pages_toc_and_thumbnails() {
    if !pdfium_or_skip("uploaded_pdf_is_processed_with_pages_toc_and_thumbnails") {
        return;
    }
    let app = app();
    assert_eq!(app.state.ingest.start(), 2);
    let doc = app.upload("wm1000.pdf", &fixtures::manual_pdf()).await;
    assert_eq!(doc["status"], "pending");
    let id = &doc["id"];
    let doc = app.wait_final(id).await;
    assert_eq!(doc["status"], "ready", "{doc}");
    assert_eq!(doc["page_count"], 3);
    assert_eq!(doc["pdf_metadata"]["Title"], fixtures::MANUAL_TITLE);

    let st = app.get(&format!("/api/documents/{id}/status")).await.json();
    assert_eq!(st["status"], "ready");
    assert_eq!(st["pages"], 3);
    // prepare + 3 pages × (text, OCR check, analysis)
    assert_eq!(st["jobs"]["done"], 10);
    assert_eq!(st["jobs"]["queued"], 0);
    // Per stage: one prepare job, one job per page for each page stage.
    assert_eq!(st["stages"]["prepare"]["done"], 1);
    for stage in ["page_text", "ocr", "analyze"] {
        assert_eq!(st["stages"][stage]["done"], 3, "{stage}: {st}");
    }
    assert_eq!(st["pdfium_available"], true);

    let p2 = app
        .get(&format!("/api/documents/{id}/pages/2"))
        .await
        .json();
    assert!(p2["text"].as_str().unwrap().contains("Pumpe blockiert"));
    // Codes of the error table, raw and normalized; one household language.
    let codes: Vec<(&str, &str)> = p2["codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["raw"].as_str().unwrap(),
                c["normalized"].as_str().unwrap(),
            )
        })
        .collect();
    let want: Vec<(&str, &str)> =
        vec![("E01", "E1"), ("E24", "E24"), ("F05", "F5"), ("H32", "H32")];
    assert_eq!(want.len(), fixtures::MANUAL_CODES.len());
    assert_eq!(codes, want);
    assert_eq!(p2["lang"], "en");
    assert_eq!(p2["ocr"], false);
    let e24 = p2["words"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["t"] == "E24")
        .expect("word box for E24");
    for k in ["x", "y", "w", "h"] {
        let v = e24[k].as_f64().unwrap();
        assert!((0.0..=1.0).contains(&v), "{k}={v}");
    }
    assert_eq!(
        app.get(&format!("/api/documents/{id}/pages/4"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let toc = app.get(&format!("/api/documents/{id}/toc")).await.json();
    let titles: Vec<&str> = toc
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        fixtures::MANUAL_TOC.iter().map(|t| t.1).collect::<Vec<_>>()
    );

    let thumb = app.get(&format!("/api/documents/{id}/pages/1/thumb")).await;
    assert_eq!(thumb.status, StatusCode::OK);
    assert_eq!(thumb.headers["content-type"], "image/png");
    let img = image::load_from_memory_with_format(&thumb.bytes, ImageFormat::Png).unwrap();
    assert_eq!(img.width(), 320);
    let etag = thumb.headers["etag"].to_str().unwrap().to_owned();
    let r = app
        .request(
            Method::GET,
            &format!("/api/documents/{id}/pages/1/thumb"),
            &app.reader,
            None,
            &[("if-none-match", &etag)],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    assert_eq!(
        app.get(&format!("/api/documents/{id}/pages/9/thumb"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // The cache is disposable: a deleted thumbnail is rendered again.
    std::fs::remove_dir_all(app.dir.path().join("cache")).unwrap();
    let again = app.get(&format!("/api/documents/{id}/pages/3/thumb")).await;
    assert_eq!(again.status, StatusCode::OK);
    image::load_from_memory(&again.bytes).unwrap();

    // Readers may not reprocess; editors may.
    let r = app
        .request(
            Method::POST,
            &format!("/api/documents/{id}/reprocess"),
            &app.reader,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .request(
            Method::POST,
            &format!("/api/documents/{id}/reprocess"),
            &app.editor,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let doc = app.wait_final(id).await;
    assert_eq!(doc["status"], "ready");
    let pages = app.get(&format!("/api/documents/{id}/status")).await.json();
    assert_eq!(pages["pages"], 3);

    // Deleting removes cached thumbnails too.
    let r = app
        .request(
            Method::DELETE,
            &format!("/api/documents/{id}"),
            &app.editor,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let sha = doc["sha256"].as_str().unwrap();
    let thumbs =
        manualhive_ingest::pipeline::thumb_dir(&app.dir.path().join("cache"), sha).unwrap();
    assert!(!thumbs.exists());
    app.state.ingest.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn uploaded_image_becomes_a_one_page_document() {
    if !pdfium_or_skip("uploaded_image_becomes_a_one_page_document") {
        return;
    }
    let app = app();
    let jpeg = fixtures::sample_image_bytes(600, 800, ImageFormat::Jpeg);
    let doc = app.upload("label.jpg", &jpeg).await;
    assert_eq!(doc["mime"], "image/jpeg");
    app.state.ingest.run_until_idle().unwrap();
    let id = &doc["id"];
    let doc = app.get(&format!("/api/documents/{id}")).await.json();
    assert_eq!(doc["status"], "ready", "{doc}");
    assert_eq!(doc["page_count"], 1);
    // The original is still served byte-for-byte.
    let file = app.get(&format!("/api/documents/{id}/file")).await;
    assert_eq!(file.bytes, jpeg);
    assert_eq!(file.headers["content-type"], "image/jpeg");
    let thumb = app.get(&format!("/api/documents/{id}/pages/1/thumb")).await;
    assert_eq!(thumb.status, StatusCode::OK);
    let img = image::load_from_memory(&thumb.bytes).unwrap();
    assert_eq!((img.width(), img.height()), (320, 427));

    // Deleting removes the derived PDF.
    let sha = doc["sha256"].as_str().unwrap();
    let derived =
        manualhive_ingest::pipeline::derived_pdf_path(&app.dir.path().join("derived"), sha)
            .unwrap();
    assert!(derived.is_file());
    let r = app
        .request(
            Method::DELETE,
            &format!("/api/documents/{id}"),
            &app.editor,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!derived.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn unprocessed_and_broken_documents_report_their_state() {
    if !pdfium_or_skip("unprocessed_and_broken_documents_report_their_state") {
        return;
    }
    let app = app();
    let doc = app
        .upload("broken.pdf", b"%PDF-1.7\nnot a real pdf at all")
        .await;
    let id = &doc["id"];
    // Not processed yet (no workers running).
    let r = app.get(&format!("/api/documents/{id}/pages/1/thumb")).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let st = app.get(&format!("/api/documents/{id}/status")).await.json();
    assert_eq!(st["status"], "pending");
    assert_eq!(st["jobs"]["queued"], 1);

    app.state.ingest.run_until_idle().unwrap();
    let doc = app.get(&format!("/api/documents/{id}")).await.json();
    assert_eq!(doc["status"], "failed");
    assert!(doc["error"].as_str().unwrap().len() > 3);
    let r = app.get(&format!("/api/documents/{id}/pages/1/thumb")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        app.get("/api/documents/999/status").await.status,
        StatusCode::NOT_FOUND
    );
}

/// A small stand-in for a real manufacturer manual (a Siemens washing
/// machine): "untitled" metadata, a symbol-font outline with a copy of the
/// printed contents, callouts repeated in the outline.
fn messy_manual() -> Vec<u8> {
    use manualhive_ingest::pdfwrite::{Bookmark, Document, Page};
    let pages = [
        "Register your product online\nWaschmaschine\nWM..N...",
        "Ihre neue Waschmaschine der Marke Siemens. Siemens Qualitaet.",
        "Inhaltsverzeichnis Gebrauchs- und Aufstellanleitung",
        "Bestimmungsgemaesser Gebrauch",
        "Sicherheitshinweise",
        "Umweltschutz",
        "Technische Daten",
    ];
    let bm = |level: usize, title: &str, page: usize| Bookmark {
        level,
        title: title.into(),
        page,
    };
    Document {
        pages: pages
            .iter()
            .map(|t| {
                t.lines().enumerate().fold(Page::a4(), |p, (i, l)| {
                    p.text(72.0, 720.0 - 20.0 * i as f32, 14.0, l)
                })
            })
            .collect(),
        bookmarks: vec![
            bm(0, "Waschmaschine", 0),
            bm(1, "WM..N...", 0),
            bm(0, "Ihre neue Waschmaschine", 1),
            bm(0, ": Warnung!", 1),
            bm(
                0,
                "Inhaltsverzeichnisde Gebrauchs- und Aufstellanleitung",
                2,
            ),
            bm(1, "8 Bestimmungsgemäßer Gebrauch 4", 2),
            bm(1, "( Sicherheitshinweise 5", 2),
            bm(1, "7 Umweltschutz 6", 2),
            bm(1, "J Technische Daten 7", 2),
            bm(1, "8 Bestimmungsgemäßer Gebrauch", 3),
            bm(1, "( Sicherheitshinweise", 4),
            bm(2, ": Warnung", 4),
            bm(2, "Lebensgefahr!", 4),
            bm(2, ": Warnung", 4),
            bm(2, "Lebensgefahr!", 4),
            bm(2, ": Warnung", 4),
            bm(2, "Lebensgefahr!", 4),
            bm(1, "7 Umweltschutz", 5),
            bm(1, "J Technische Daten", 6),
        ],
        info: vec![("Title".into(), "untitled".into())],
    }
    .to_bytes()
}

#[tokio::test(flavor = "multi_thread")]
async fn messy_outlines_become_chapters_and_a_title_suggestion() {
    if !pdfium_or_skip("messy_outlines_become_chapters_and_a_title_suggestion") {
        return;
    }
    let app = app();
    app.state.ingest.start();
    let doc = app.upload("9001322947_A.pdf", &messy_manual()).await;
    let id = &doc["id"];
    assert_eq!(app.wait_final(id).await["status"], "ready");

    let chapters = app
        .get(&format!("/api/documents/{id}/chapters"))
        .await
        .json();
    let got: Vec<(i64, &str)> = chapters
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["page_no"].as_i64().unwrap(), c["title"].as_str().unwrap()))
        .collect();
    assert_eq!(
        got,
        [
            (4, "Bestimmungsgemäßer Gebrauch"),
            (5, "Sicherheitshinweise"),
            (6, "Umweltschutz"),
            (7, "Technische Daten"),
        ]
    );
    // The full outline keeps every entry, with cleaned titles.
    let toc = app.get(&format!("/api/documents/{id}/toc")).await.json();
    assert_eq!(toc.as_array().unwrap().len(), 19);
    assert_eq!(toc[5]["title"], "Bestimmungsgemäßer Gebrauch");

    let inbox = app.get("/api/inbox").await.json();
    let item = &inbox["items"][0];
    assert_eq!(item["suggestions"]["model"], Value::Null, "{item}");
    assert_eq!(
        item["suggested_title"],
        "Siemens Waschmaschine – Gebrauchs- und Aufstellanleitung"
    );
}
