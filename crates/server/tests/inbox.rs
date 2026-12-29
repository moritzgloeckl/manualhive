//! Inbox suggestions and accepting them against the real router, SQLite
//! file and store; the processed-text case also runs the real ingest
//! pipeline (PDFium; skipped without it unless MANUALHIVE_REQUIRE_PDFIUM=1).

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::{pdf, pdfwrite};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    state: AppState,
    _dir: tempfile::TempDir,
    editor: String,
    reader: String,
}

struct Reply {
    status: StatusCode,
    body: Value,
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
        _dir: dir,
    }
}

fn pdf_with(info: &[(&str, &str)], lines: &[&str]) -> Vec<u8> {
    let mut page = pdfwrite::Page::a4();
    for (i, line) in lines.iter().enumerate() {
        page = page.text(72.0, 760.0 - 20.0 * i as f32, 12.0, line);
    }
    pdfwrite::Document {
        pages: vec![page],
        info: info
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        ..Default::default()
    }
    .to_bytes()
}

impl App {
    async fn call(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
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
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)));
        Reply { status, body }
    }

    async fn upload(&self, name: &str, bytes: &[u8]) -> i64 {
        let boundary = "----manualhive-inbox-test";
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
            .header(header::AUTHORIZATION, format!("Bearer {}", self.editor))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        assert!(res.status().is_success(), "{}", res.status());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["documents"][0]["id"].as_i64().unwrap()
    }

    async fn inbox_item(&self, id: i64) -> Value {
        let r = self
            .call(
                Method::GET,
                "/api/inbox?limit=100",
                &self.reader.clone(),
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            .cloned()
            .unwrap_or(Value::Null)
    }

    async fn accept(&self, id: i64, body: Value) -> Reply {
        self.call(
            Method::POST,
            &format!("/api/inbox/{id}/accept"),
            &self.editor.clone(),
            Some(body),
        )
        .await
    }
}

#[tokio::test]
async fn filename_suggestion_and_accepting_twice_links_one_device() {
    let app = app();
    let a = app
        .upload(
            "Bosch_SMV4HCX48E_manual_de.pdf",
            &pdf_with(&[], &["Seite 1"]),
        )
        .await;

    let item = app.inbox_item(a).await;
    let s = &item["suggestions"];
    assert_eq!(s["brand"]["value"], "Bosch", "{item}");
    assert_eq!(s["brand"]["key"], "bosch");
    assert_eq!(s["brand"]["source"], "filename");
    assert!(s["brand"]["confidence"].as_f64().unwrap() >= 0.8);
    assert!(s["brand"]["reason"].as_str().unwrap().contains("file name"));
    assert_eq!(s["model"]["value"], "SMV4HCX48E");
    assert_eq!(s["doc_type"]["value"], "manual");
    assert!(item["existing_device"].is_null());

    // Accept: a device is created and the document leaves the Inbox.
    let r = app.accept(a, json!({})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["device_created"], true);
    let device = &r.body["device"];
    assert_eq!(device["name"], "Bosch SMV4HCX48E");
    assert_eq!(device["model_normalized"], "SMV4HCX48E");
    let device_id = device["id"].as_i64().unwrap();
    assert_eq!(r.body["document"]["doc_type"], "manual");
    assert!(app.inbox_item(a).await.is_null());

    // Accepting again for the same model links to the same device: the
    // same document (idempotent) ...
    let r = app.accept(a, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["device"]["id"], device_id);
    // ... and another document of that model, spelled differently.
    let b = app
        .upload(
            "BOSCH smv4hcx48e-01 Kurzanleitung.pdf",
            &pdf_with(&[], &["Seite 2"]),
        )
        .await;
    let item = app.inbox_item(b).await;
    assert_eq!(item["existing_device"]["id"], device_id, "{item}");
    assert_eq!(item["suggestions"]["doc_type"]["value"], "quick_guide");
    let r = app.accept(b, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["device_created"], false);
    assert_eq!(r.body["device"]["id"], device_id);
    assert_eq!(r.body["document"]["doc_type"], "quick_guide");
    let docs = app
        .call(
            Method::GET,
            &format!("/api/devices/{device_id}/documents"),
            &app.reader.clone(),
            None,
        )
        .await;
    assert_eq!(docs.body.as_array().unwrap().len(), 2);
    let devices = app
        .call(Method::GET, "/api/devices", &app.reader.clone(), None)
        .await;
    assert_eq!(devices.body.as_array().unwrap().len(), 1);
    // One brand row for "Bosch" and "BOSCH".
    let brands = app
        .call(Method::GET, "/api/brands", &app.reader.clone(), None)
        .await;
    assert_eq!(brands.body.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn editing_before_accepting_and_errors() {
    let app = app();
    let a = app.upload("scan_0001.pdf", &pdf_with(&[], &["x"])).await;
    let item = app.inbox_item(a).await;
    assert!(item["suggestions"]["brand"].is_null(), "{item}");
    assert!(item["suggestions"]["model"].is_null());
    // No title to suggest from a page with only "x".
    assert!(item["suggested_title"].is_null(), "{item}");

    // Nothing to build a device from.
    let r = app.accept(a, json!({})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // Readers cannot accept.
    let r = app
        .call(
            Method::POST,
            &format!("/api/inbox/{a}/accept"),
            &app.reader.clone(),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Unknown fields and documents.
    assert_eq!(
        app.accept(a, json!({"colour": "red"})).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        app.accept(999, json!({"brand": "Miele"})).await.status,
        StatusCode::NOT_FOUND
    );

    // Edited values win over (missing) suggestions.
    let r = app
        .accept(
            a,
            json!({"brand": "Miele & Cie. KG", "model": "G 7100 SC", "device_type": "Dishwasher",
                   "doc_type": "warranty", "name": "Kitchen dishwasher",
                   "title": "  Miele G 7100 SC warranty "}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["document"]["title"], "Miele G 7100 SC warranty");
    assert_eq!(r.body["device"]["name"], "Kitchen dishwasher");
    assert_eq!(r.body["device"]["device_type"], "Dishwasher");
    assert_eq!(r.body["device"]["model_normalized"], "G7100SC");
    assert_eq!(r.body["document"]["doc_type"], "warranty");
    let miele = r.body["device"]["id"].clone();

    // An empty string clears a suggested value; device_id links directly.
    let b = app
        .upload("Miele_G7100SC_manual.pdf", &pdf_with(&[], &["y"]))
        .await;
    assert_eq!(app.inbox_item(b).await["existing_device"]["id"], miele);
    let r = app
        .accept(
            b,
            json!({"model": "", "brand": "", "device_type": "Fridge"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["device"]["name"], "Fridge");
    assert!(r.body["device"]["model"].is_null());
    let c = app.upload("whatever.pdf", &pdf_with(&[], &["z"])).await;
    let r = app.accept(c, json!({"device_id": miele})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["device"]["id"], miele);
    assert_eq!(
        app.accept(c, json!({"device_id": 999})).await.status,
        StatusCode::NOT_FOUND
    );
}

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

#[tokio::test(flavor = "multi_thread")]
async fn suggestions_from_pdf_metadata_and_first_page_text() {
    if !pdfium_or_skip("suggestions_from_pdf_metadata_and_first_page_text") {
        return;
    }
    let app = app();
    app.state.ingest.start();
    let bytes = pdf_with(
        &[
            ("Title", "Gebrauchsanleitung Geschirrspüler"),
            ("Producer", "Acme PDF Library 9"),
        ],
        &[
            "Siemens",
            "Gebrauchsanleitung",
            "Geschirrspüler",
            "Register your product: E-Nr. SN23HI60CE/12",
            "BSH Hausgeräte GmbH, Carl-Wery-Straße 34, D-81739 München",
        ],
    );
    let id = app.upload("download (3).pdf", &bytes).await;
    // Before processing: nothing to go on but the file name.
    let deadline = Instant::now() + Duration::from_secs(10);
    let item = loop {
        let item = app.inbox_item(id).await;
        if item["status"] == "ready" {
            break item;
        }
        assert_ne!(item["status"], "failed", "{item}");
        assert!(Instant::now() < deadline, "not processed: {item}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    app.state.ingest.shutdown(Duration::from_secs(5));
    let s = &item["suggestions"];
    assert_eq!(s["brand"]["value"], "Siemens", "{item}");
    assert_eq!(s["brand"]["source"], "text");
    assert_eq!(s["model"]["key"], "SN23HI60CE", "{item}");
    assert!(s["model"]["reason"].as_str().unwrap().contains("E-Nr"));
    assert_eq!(s["device_type"]["value"], "Dishwasher");
    assert_eq!(s["device_type"]["source"], "pdf_metadata");
    assert_eq!(s["doc_type"]["value"], "manual");

    let r = app.accept(id, json!({})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["device"]["name"], "Siemens Dishwasher SN23HI60CE/12");
    assert_eq!(r.body["device"]["device_type"], "Dishwasher");
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_accepts_of_one_model_create_one_device() {
    let app = app();
    let mut ids = Vec::new();
    for i in 0..6 {
        ids.push(
            app.upload(
                &format!("LG_F4WV709P1E_part{i}.pdf"),
                &pdf_with(&[], &[&format!("page {i}")]),
            )
            .await,
        );
    }
    let results =
        futures_util::future::join_all(ids.iter().map(|id| app.accept(*id, json!({})))).await;
    let created = results
        .iter()
        .filter(|r| r.status == StatusCode::CREATED)
        .count();
    assert_eq!(created, 1, "exactly one accept creates the device");
    let device_ids: std::collections::HashSet<_> = results
        .iter()
        .map(|r| r.body["device"]["id"].as_i64().unwrap())
        .collect();
    assert_eq!(device_ids.len(), 1);
}

#[tokio::test]
async fn inbox_is_paginated_newest_first() {
    let app = app();
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(
            app.upload(
                &format!("page-test-{i}.pdf"),
                &pdf_with(&[], &[&format!("doc {i}")]),
            )
            .await,
        );
    }
    let reader = app.reader.clone();
    let first = app
        .call(Method::GET, "/api/inbox?limit=2", &reader, None)
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["total"], 5);
    let page_ids = |r: &Reply| -> Vec<i64> {
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_i64().unwrap())
            .collect()
    };
    assert_eq!(page_ids(&first), vec![ids[4], ids[3]]);
    assert!(first.body["items"][0]["suggestions"].is_object());
    let cursor = first.body["next_before"].as_i64().unwrap();
    assert_eq!(cursor, ids[3]);

    let second = app
        .call(
            Method::GET,
            &format!("/api/inbox?limit=2&before={cursor}"),
            &reader,
            None,
        )
        .await;
    assert_eq!(page_ids(&second), vec![ids[2], ids[1]]);
    let cursor = second.body["next_before"].as_i64().unwrap();
    let last = app
        .call(
            Method::GET,
            &format!("/api/inbox?limit=2&before={cursor}"),
            &reader,
            None,
        )
        .await;
    assert_eq!(page_ids(&last), vec![ids[0]]);
    assert!(last.body["next_before"].is_null());

    // Default page size is 20; bad limits are refused.
    let all = app.call(Method::GET, "/api/inbox", &reader, None).await;
    assert_eq!(page_ids(&all).len(), 5);
    assert!(all.body["next_before"].is_null());
    for bad in ["limit=0", "limit=101", "limit=x", "before=y", "other=1"] {
        let r = app
            .call(Method::GET, &format!("/api/inbox?{bad}"), &reader, None)
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
}
