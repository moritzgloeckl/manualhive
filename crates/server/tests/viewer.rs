//! Viewer support against the real router, SQLite file, store and
//! search index: pinned pages, page notes, word-box matches for highlights,
//! in-document search and the viewer PDF (derived for images). One test runs
//! the real pipeline with PDFium and tesseract on a scanned page; it skips
//! when they are missing unless MANUALHIVE_REQUIRE_PDFIUM=1 /
//! MANUALHIVE_REQUIRE_TESSERACT=1 (CI).

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use image::ImageFormat;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::pages::{self, PageInput, WordBox};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, devices};
use manualhive_ingest::{fixtures, ocr, pdf};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    reader: String,
    editor: String,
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
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        state,
        db,
        _dir: dir,
    }
}

fn word(t: &str, x: f32, y: f32) -> WordBox {
    WordBox {
        text: t.into(),
        x,
        y,
        w: 0.05,
        h: 0.02,
    }
}

impl App {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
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

    async fn get(&self, path: &str) -> Reply {
        self.call(Method::GET, path, &self.reader, None, &[]).await
    }

    async fn edit(&self, method: Method, path: &str, body: Value) -> Reply {
        self.call(method, path, &self.editor, Some(body), &[]).await
    }

    /// A device with a linked 3-page document whose pages hold word boxes:
    /// page 2 born-digital with E24, page 3 OCR'd with "FOS" (a misread F05).
    fn library(&self) -> (i64, i64) {
        let conn = self.db.connect().unwrap();
        let dev = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: "c".repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "dishwasher.pdf".into(),
                title: None,
                doc_type: DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        documents::set_pdf_info(&conn, doc.id, 3, None).unwrap();
        documents::link(&conn, dev.id, doc.id).unwrap();
        let pages: [(&[WordBox], bool, &str); 3] = [
            (&[word("Instructions", 0.1, 0.1)], false, "en"),
            (
                &[
                    word("If", 0.1, 0.2),
                    word("the", 0.15, 0.2),
                    word("display", 0.2, 0.2),
                    word("shows", 0.3, 0.2),
                    word("E24,", 0.4, 0.2),
                    word("descale.", 0.5, 0.2),
                ],
                false,
                "en",
            ),
            (
                &[
                    word("Error", 0.1, 0.3),
                    word("FOS", 0.2, 0.3),
                    word("drain", 0.3, 0.3),
                    word("Err", 0.1, 0.4),
                    word("5", 0.15, 0.4),
                ],
                true,
                "en",
            ),
        ];
        for (i, (words, ocr, lang)) in pages.iter().enumerate() {
            let text = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            pages::upsert(
                &conn,
                doc.id,
                &PageInput {
                    page_no: i as i64 + 1,
                    text,
                    words: words.to_vec(),
                    lang: Some((*lang).into()),
                    has_text_layer: !ocr,
                    ocr: *ocr,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        (dev.id, doc.id)
    }
}

#[tokio::test]
async fn pins_are_editor_managed_and_shown_on_the_device() {
    let app = app();
    let (dev, doc) = app.library();
    let pins = format!("/api/devices/{dev}/pins");

    // Readers may look but not pin.
    let r = app
        .call(
            Method::POST,
            &pins,
            &app.reader,
            Some(json!({"document_id": doc, "page_no": 2, "title": "Error codes"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let r = app
        .edit(
            Method::POST,
            &pins,
            json!({"document_id": doc, "page_no": 2, "title": " Error codes "}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let a = r.json();
    assert_eq!(a["title"], "Error codes");
    assert_eq!(a["page_no"], 2);
    assert_eq!(a["document_id"], doc);

    for (body, why) in [
        (
            json!({"document_id": doc, "page_no": 4, "title": "x"}),
            "no such page",
        ),
        (
            json!({"document_id": doc, "page_no": 1, "title": ""}),
            "empty title",
        ),
        (json!({"document_id": doc, "page_no": 1}), "missing title"),
        (
            json!({"document_id": doc, "page_no": 1, "title": "x", "extra": 1}),
            "unknown field",
        ),
    ] {
        let r = app.edit(Method::POST, &pins, body).await;
        assert!(r.status.is_client_error(), "{why}: {}", r.status);
    }
    let r = app
        .edit(
            Method::POST,
            "/api/devices/999/pins",
            json!({"document_id": doc, "page_no": 1, "title": "x"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let b = app
        .edit(
            Method::POST,
            &pins,
            json!({"document_id": doc, "page_no": 3, "title": "Descaling"}),
        )
        .await
        .json();

    // The device page gets its pins with the device, in order.
    let detail = app.get(&format!("/api/devices/{dev}")).await.json();
    let titles: Vec<&str> = detail["pins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Error codes", "Descaling"]);

    // Readers can neither reorder nor rename pins.
    let r = app
        .call(
            Method::PUT,
            &format!("{pins}/order"),
            &app.reader,
            Some(json!({"ids": [b["id"], a["id"]]})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(
            Method::PATCH,
            &format!("/api/pins/{}", a["id"]),
            &app.reader,
            Some(json!({"title": "Mine"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Reorder, rename, list per document, delete.
    let r = app
        .edit(
            Method::PUT,
            &format!("{pins}/order"),
            json!({"ids": [b["id"], a["id"]]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json()[0]["id"], b["id"]);
    let r = app
        .edit(
            Method::PUT,
            &format!("{pins}/order"),
            json!({"ids": [b["id"]]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/pins/{}", a["id"]),
            json!({"title": "Codes"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["title"], "Codes");
    assert_eq!(r.json()["page_no"], 2);

    let listed = app.get(&format!("/api/documents/{doc}/pins")).await.json();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(app.get(&pins).await.json()[0]["title"], "Descaling");

    let r = app
        .call(
            Method::DELETE,
            &format!("/api/pins/{}", b["id"]),
            &app.reader,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/pins/{}", b["id"]),
            &app.editor,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    // Unlinking the document removes the device's pins of it.
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/devices/{dev}/documents/{doc}"),
            &app.editor,
            None,
            &[],
        )
        .await;
    assert!(r.status.is_success());
    assert_eq!(app.get(&pins).await.json(), json!([]));
}

#[tokio::test]
async fn page_notes_are_plain_text_per_page() {
    let app = app();
    let (_, doc) = app.library();
    let notes = format!("/api/documents/{doc}/notes");
    let r = app
        .call(
            Method::POST,
            &notes,
            &app.reader,
            Some(json!({"page_no": 2, "body": "x"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let body = "We use **two** tablets.\n<img src=x onerror=alert(1)>";
    let r = app
        .edit(Method::POST, &notes, json!({"page_no": 2, "body": body}))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let n = r.json();
    // Stored and returned as written; rendering is the client's job (as text).
    assert_eq!(n["body"], body);
    assert_eq!(n["author"], "ed");
    assert_eq!(n["page_no"], 2);

    for b in [
        json!({"page_no": 9, "body": "x"}),
        json!({"page_no": 1, "body": "   "}),
        json!({"page_no": 1, "body": "x".repeat(10_001)}),
    ] {
        let r = app.edit(Method::POST, &notes, b).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    app.edit(Method::POST, &notes, json!({"page_no": 1, "body": "p1"}))
        .await;

    let page2 = app.get(&format!("{notes}?page=2")).await.json();
    assert_eq!(page2.as_array().unwrap().len(), 1);
    assert_eq!(app.get(&notes).await.json().as_array().unwrap().len(), 2);
    assert_eq!(
        app.get(&format!("{notes}?page=x")).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.get("/api/documents/999/notes").await.status,
        StatusCode::NOT_FOUND
    );

    // Readers can neither edit nor delete notes.
    let r = app
        .call(
            Method::PUT,
            &format!("/api/notes/{}", n["id"]),
            &app.reader,
            Some(json!({"body": "Mine"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/notes/{}", n["id"]),
            &app.reader,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        app.get(&format!("{notes}?page=2")).await.json()[0]["body"],
        body
    );

    let r = app
        .edit(
            Method::PUT,
            &format!("/api/notes/{}", n["id"]),
            json!({"body": "Two tablets"}),
        )
        .await;
    assert_eq!(r.json()["body"], "Two tablets");
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/notes/{}", n["id"]),
            &app.editor,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(app.get(&format!("{notes}?page=2")).await.json(), json!([]));
}

#[tokio::test]
async fn device_notes_are_editor_managed() {
    let app = app();
    let (dev, _) = app.library();
    let notes = format!("/api/devices/{dev}/notes");
    assert_eq!(app.get(&notes).await.json(), json!([]));

    // Readers may read, not write.
    let r = app
        .call(
            Method::POST,
            &notes,
            &app.reader,
            Some(json!({"body": "x"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // An empty note, an unknown field, an unknown device.
    for b in [json!({"body": "  "}), json!({"body": "x", "page_no": 1})] {
        let r = app.edit(Method::POST, &notes, b).await;
        assert!(r.status.is_client_error(), "{}", r.status);
        assert_ne!(r.status, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        app.edit(Method::POST, &notes, json!({"body": "  "}))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.edit(Method::POST, "/api/devices/999/notes", json!({"body": "x"}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.get("/api/devices/999/notes").await.status,
        StatusCode::NOT_FOUND
    );

    let r = app
        .edit(
            Method::POST,
            &notes,
            json!({"body": "Salt every 2 months."}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let n = r.json();
    assert_eq!(n["device_id"], dev);
    assert_eq!(n["document_id"], Value::Null);
    assert_eq!(n["page_no"], Value::Null);
    assert_eq!(n["author"], "ed");
    assert_eq!(app.get(&notes).await.json(), json!([n]));

    // Edited and deleted through the common note routes (editors only).
    let one = format!("/api/notes/{}", n["id"]);
    let r = app
        .call(
            Method::PUT,
            &one,
            &app.reader,
            Some(json!({"body": "Mine"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .edit(Method::PUT, &one, json!({"body": "Salt monthly."}))
        .await;
    assert_eq!(r.json()["body"], "Salt monthly.");
    let r = app.call(Method::DELETE, &one, &app.editor, None, &[]).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(app.get(&notes).await.json(), json!([]));
}

#[tokio::test]
async fn matches_mark_word_boxes_like_search_does() {
    let app = app();
    let (_, doc) = app.library();
    let m = app
        .get(&format!("/api/documents/{doc}/pages/2/matches?q=E24"))
        .await;
    assert_eq!(m.status, StatusCode::OK);
    let m = m.json();
    assert_eq!(m["page_no"], 2);
    assert_eq!(m["ocr"], false);
    assert_eq!(m["matches"].as_array().unwrap().len(), 1);
    // The trailing comma is not highlighted: text and box are trimmed.
    assert_eq!(m["matches"][0]["t"], "E24");
    assert_eq!(m["matches"][0]["kind"], "code");
    assert!((m["matches"][0]["x"].as_f64().unwrap() - 0.4).abs() < 1e-6);
    let w = m["matches"][0]["w"].as_f64().unwrap();
    assert!(w > 0.04 && w < 0.05, "{w}");

    // OCR'd page: the misread "FOS" is the code F05; "Err 5" spans two words.
    let m = app
        .get(&format!("/api/documents/{doc}/pages/3/matches?q=F05"))
        .await
        .json();
    let words: Vec<&str> = m["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["t"].as_str().unwrap())
        .collect();
    assert_eq!(words, ["FOS"]);
    assert_eq!(m["ocr"], true);
    let m = app
        .get(&format!("/api/documents/{doc}/pages/3/matches?q=ERR5"))
        .await
        .json();
    assert_eq!(m["matches"].as_array().unwrap().len(), 2);

    // Words, stems and an empty query.
    let m = app
        .get(&format!(
            "/api/documents/{doc}/pages/2/matches?q=descaling%20display"
        ))
        .await
        .json();
    assert_eq!(m["matches"].as_array().unwrap().len(), 2);
    let m = app
        .get(&format!("/api/documents/{doc}/pages/2/matches?q="))
        .await
        .json();
    assert_eq!(m["matches"], json!([]));
    assert_eq!(
        app.get(&format!("/api/documents/{doc}/pages/4/matches?q=E24"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let long = "x".repeat(manualhive_search::MAX_QUERY_LEN + 1);
    assert_eq!(
        app.get(&format!("/api/documents/{doc}/pages/2/matches?q={long}"))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn search_can_be_limited_to_one_document() {
    let app = app();
    let (_, doc) = app.library();
    let other = {
        let conn = app.db.connect().unwrap();
        let (d, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: "d".repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "other.pdf".into(),
                title: None,
                doc_type: DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        manualhive_search::fixtures::add_page(&conn, d.id, 1, "Error E24 again", "en", false);
        d.id
    };
    app.state.search.sync().unwrap();
    let all = app.get("/api/search?q=E24").await.json();
    assert_eq!(all["total"], 2);
    let one = app
        .get(&format!("/api/search?q=E24&document={doc}"))
        .await
        .json();
    assert_eq!(one["total"], 1);
    assert_eq!(one["hits"][0]["document"]["id"], doc);
    assert_eq!(one["hits"][0]["page"], 2);
    let one = app
        .get(&format!("/api/search?q=E24&document={other}"))
        .await
        .json();
    assert_eq!(one["hits"][0]["document"]["id"], other);
    assert_eq!(
        app.get("/api/search?q=E24&document=999").await.status,
        StatusCode::NOT_FOUND
    );
}

async fn upload(app: &App, name: &str, bytes: &[u8]) -> Value {
    let boundary = "----mh-viewer-test";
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
        .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice::<Value>(&bytes).unwrap()["documents"][0].clone()
}

#[tokio::test]
async fn viewer_pdf_is_the_original_or_the_derived_pdf_with_ranges() {
    let app = app();
    // A PDF document: the original bytes.
    let pdf_bytes = fixtures::numbered_pdf(2);
    let doc = upload(&app, "two.pdf", &pdf_bytes).await;
    let r = app.get(&format!("/api/documents/{}/pdf", doc["id"])).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, pdf_bytes);
    assert_eq!(r.headers["accept-ranges"], "bytes");
    assert!(r.headers.get("content-encoding").is_none());

    // An image document: a PDF derived from it (created on demand), served
    // with byte ranges and a stable ETag; the original stays the image.
    let png = fixtures::sample_image_bytes(300, 400, ImageFormat::Png);
    let img = upload(&app, "label.png", &png).await;
    let path = format!("/api/documents/{}/pdf", img["id"]);
    let r = app.get(&path).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-type"], "application/pdf");
    assert!(r.bytes.starts_with(b"%PDF-"));
    let len: usize = r.headers["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(len, r.bytes.len());
    assert!(
        r.headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains("label.pdf")
    );
    let etag = r.headers["etag"].to_str().unwrap().to_owned();
    let part = app
        .call(
            Method::GET,
            &path,
            &app.reader,
            None,
            &[("range", "bytes=0-9")],
        )
        .await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.bytes, &r.bytes[..10]);
    assert_eq!(
        part.headers["content-range"],
        format!("bytes 0-9/{len}").as_str()
    );
    let again = app
        .call(
            Method::GET,
            &path,
            &app.reader,
            None,
            &[("if-none-match", &etag)],
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    let original = app.get(&format!("/api/documents/{}/file", img["id"])).await;
    assert_eq!(original.bytes, png);
    assert_eq!(
        app.get("/api/documents/999/pdf").await.status,
        StatusCode::NOT_FOUND
    );
}

fn ocr_or_skip(test: &str) -> bool {
    if !pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
        }
        eprintln!("SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh)");
        return false;
    }
    if ocr::tesseract().is_none() {
        if std::env::var("MANUALHIVE_REQUIRE_TESSERACT").as_deref() == Ok("1") {
            panic!("{test}: tesseract is required (MANUALHIVE_REQUIRE_TESSERACT=1) but not found");
        }
        eprintln!("SKIPPED {test}: tesseract not found (apt-get install tesseract-ocr)");
        return false;
    }
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn scanned_page_gets_highlight_boxes_from_ocr() {
    if !ocr_or_skip("scanned_page_gets_highlight_boxes_from_ocr") {
        return;
    }
    let app = app();
    let scanned = fixtures::scan(&fixtures::ocr_document().to_bytes(), 0, 200.0).unwrap();
    let doc = upload(&app, "scan.pdf", &scanned).await;
    let id = &doc["id"];
    app.state.ingest.run_until_idle().unwrap();
    let page = app
        .get(&format!("/api/documents/{id}/pages/1"))
        .await
        .json();
    assert_eq!(page["ocr"], true, "{page}");

    let m = app
        .get(&format!("/api/documents/{id}/pages/1/matches?q=F05"))
        .await
        .json();
    let boxes = m["matches"].as_array().unwrap();
    assert_eq!(boxes.len(), 1, "{m}");
    assert_eq!(boxes[0]["kind"], "code");
    // The box sits where the code was printed: after "Error " on the line
    // whose baseline is OCR_SENTENCE_AT (points from the bottom of an A4 page).
    let (x, baseline, size) = fixtures::OCR_SENTENCE_AT;
    let (bx, by, bh) = (
        boxes[0]["x"].as_f64().unwrap(),
        boxes[0]["y"].as_f64().unwrap(),
        boxes[0]["h"].as_f64().unwrap(),
    );
    assert!(bx > f64::from(x) / 595.0, "x={bx}");
    let top = 1.0 - f64::from(baseline + size) / 842.0;
    assert!((by - top).abs() < 0.03 && bh > 0.0, "y={by} h={bh}");

    app.state.search.sync().unwrap();
    let hits = app
        .get(&format!("/api/search?q=F05&document={id}"))
        .await
        .json();
    assert_eq!(hits["hits"][0]["page"], 1, "{hits}");
}
