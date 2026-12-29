//! Search API against the real router, a real SQLite file and a real
//! Tantivy index in a temporary data directory. The corpus is written
//! straight into SQLite (`manualhive_search::fixtures`); one test runs the
//! real pipeline (PDFium) from upload to search hit.

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_search::fixtures::{self, Corpus};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::Value;
use tower::ServiceExt;

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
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
        router: router(state.clone()),
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        state,
        db,
        _dir: dir,
    }
}

fn corpus_app() -> (App, Corpus) {
    let app = app();
    let corpus = fixtures::insert_corpus(&app.db.connect().unwrap());
    app.state.search.sync().unwrap();
    (app, corpus)
}

impl App {
    async fn send(&self, method: Method, path: &str, token: Option<&str>) -> (StatusCode, Value) {
        self.send_body(method, path, token, None).await
    }

    async fn send_body(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<(String, Vec<u8>)>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        req = match token {
            Some(t) => req.header(header::AUTHORIZATION, format!("Bearer {t}")),
            None => req.header(CSRF_HEADER, "1"),
        };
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
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
        };
        (status, json)
    }

    async fn search(&self, query: &str) -> Value {
        let (status, body) = self
            .send(
                Method::GET,
                &format!("/api/search?{query}"),
                Some(&self.reader),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        body
    }

    /// `(document id, page)` of the hits.
    async fn pages(&self, query: &str) -> Vec<(i64, i64)> {
        self.search(query).await["hits"]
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
}

/// The highlighted parts of a hit's snippet (offsets are characters).
fn highlighted(hit: &Value) -> Vec<String> {
    let chars: Vec<char> = hit["snippet"]["text"].as_str().unwrap().chars().collect();
    hit["snippet"]["highlights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let (a, b) = (
                r[0].as_u64().unwrap() as usize,
                r[1].as_u64().unwrap() as usize,
            );
            chars[a..b].iter().collect()
        })
        .collect()
}

#[tokio::test]
async fn search_returns_page_hits_with_snippets_devices_and_groups() {
    let (app, c) = corpus_app();
    let body = app.search("q=E2").await;
    assert_eq!(body["query"], "E2");
    assert_eq!(body["indexing"], false);
    let hit = &body["hits"][0];
    assert_eq!(hit["document"]["id"], c.dishwasher_doc);
    assert_eq!(hit["document"]["title"], "Dishwasher manual");
    assert_eq!(hit["page"], 1);
    assert_eq!(hit["lang"], "en");
    assert_eq!(hit["source"], "code");
    assert_eq!(hit["codes"], serde_json::json!(["E2"]));
    assert_eq!(hit["devices"][0]["id"], c.dishwasher);
    assert_eq!(hit["devices"][0]["name"], "Dishwasher");
    assert!(hit["score"].as_f64().unwrap() > 0.0);
    assert_eq!(highlighted(hit), ["E2"]);
    assert_eq!(body["groups"][0]["document"]["id"], c.dishwasher_doc);
    assert_eq!(body["groups"][0]["pages"][0], 1);

    // Character offsets survive non-ASCII text.
    let body = app.search("q=detartrer").await;
    let hit = &body["hits"][0];
    assert_eq!(hit["document"]["id"], c.french_doc);
    assert_eq!(highlighted(hit), ["détartrer"]);
    assert!(
        hit["devices"].as_array().unwrap().is_empty(),
        "Inbox document"
    );

    // The acceptance queries through HTTP.
    assert_eq!(app.pages("q=FOS").await[..2].len(), 2);
    assert!(app.pages("q=F-05").await[..2].contains(&(c.coffee_doc, 2)));
    assert_eq!(app.pages("q=entkalken").await[0], (c.coffee_doc, 1));
    assert_eq!(app.pages("q=filtr%20").await[0], (c.dishwasher_doc, 4));
    assert_eq!(app.pages("q=deskale%20").await[0], (c.dishwasher_doc, 3));
    assert_eq!(app.pages("q=desc").await[0], (c.dishwasher_doc, 3));
    assert_eq!(
        app.pages("q=%22drain%20pump%22").await,
        vec![(c.dishwasher_doc, 2)]
    );

    // Device scope, paging.
    assert_eq!(
        app.pages(&format!("q=E24&device={}", c.dishwasher)).await[0],
        (c.dishwasher_doc, 2)
    );
    assert!(
        app.pages(&format!("q=E24&device={}", c.coffee))
            .await
            .is_empty()
    );
    let all = app.search("q=the").await;
    let paged = app.search("q=the&limit=1&offset=1").await;
    assert_eq!(paged["hits"].as_array().unwrap().len(), 1);
    assert_eq!(paged["total"], all["total"]);
    assert_eq!(paged["hits"][0]["page"], all["hits"][1]["page"]);
    assert_eq!(paged["limit"], 1);
    assert_eq!(paged["offset"], 1);

    // Empty queries give nothing (search as you type starts empty).
    let empty = app.search("q=").await;
    assert_eq!(empty["total"], 0);
    assert!(empty["hits"].as_array().unwrap().is_empty());
    assert_eq!(app.search("").await["total"], 0);
}

#[tokio::test]
async fn best_pages_answer() {
    let (app, c) = corpus_app();
    let (status, body) = app
        .send(
            Method::GET,
            "/api/search/best?q=how%20to%20descale",
            Some(&app.reader),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hits = body["hits"].as_array().unwrap();
    assert!(!hits.is_empty() && hits.len() <= 3);
    assert_eq!(hits[0]["document"]["id"], c.dishwasher_doc);
    assert_eq!(hits[0]["page"], 3);
    assert!(highlighted(&hits[0]).iter().any(|h| h == "Descale"));
    let (_, body) = app
        .send(Method::GET, "/api/search/best?q=the", Some(&app.reader))
        .await;
    assert_eq!(body["hits"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn search_validates_input_and_requires_login() {
    let (app, c) = corpus_app();
    let long = "a".repeat(manualhive_search::MAX_QUERY_LEN + 1);
    for (query, want) in [
        (format!("q={long}"), StatusCode::BAD_REQUEST),
        ("q=x&limit=0".into(), StatusCode::BAD_REQUEST),
        ("q=x&limit=51".into(), StatusCode::BAD_REQUEST),
        ("q=x&offset=1001".into(), StatusCode::BAD_REQUEST),
        ("q=x&device=abc".into(), StatusCode::BAD_REQUEST),
        ("q=x&device=999999".into(), StatusCode::NOT_FOUND),
        (format!("q=x&device={}", c.coffee), StatusCode::OK),
    ] {
        let (status, body) = app
            .send(
                Method::GET,
                &format!("/api/search?{query}"),
                Some(&app.reader),
            )
            .await;
        assert_eq!(status, want, "{query}: {body}");
        if want != StatusCode::OK {
            assert!(body["error"].is_string(), "{body}");
        }
    }
    let (status, _) = app
        .send(
            Method::GET,
            &format!("/api/search/best?q={long}"),
            Some(&app.reader),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for path in ["/api/search?q=E2", "/api/search/best?q=E2"] {
        let (status, _) = app.send(Method::GET, path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn deletes_and_link_changes_through_the_api_update_the_index() {
    let (app, c) = corpus_app();
    let ed = Some(app.editor.as_str());
    // Link the coffee manual to the dishwasher: it joins that device's scope.
    let (status, _) = app
        .send(
            Method::PUT,
            &format!("/api/devices/{}/documents/{}", c.dishwasher, c.coffee_doc),
            ed,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    app.state.search.sync().unwrap();
    let scoped = format!("q=entkalken&device={}", c.dishwasher);
    assert_eq!(app.pages(&scoped).await, vec![(c.coffee_doc, 1)]);
    let names: Vec<String> = app.search("q=entkalken").await["hits"][0]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");

    let (status, _) = app
        .send(
            Method::DELETE,
            &format!("/api/devices/{}/documents/{}", c.dishwasher, c.coffee_doc),
            ed,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    app.state.search.sync().unwrap();
    assert!(app.pages(&scoped).await.is_empty());

    // Deleting a document removes its pages from the index. Even before the
    // index catches up, hits of a deleted document are not returned.
    let (status, _) = app
        .send(
            Method::DELETE,
            &format!("/api/documents/{}", c.dishwasher_doc),
            ed,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        app.pages("q=E24").await.is_empty(),
        "stale hits are dropped"
    );
    let before = app.state.search.num_pages();
    app.state.search.sync().unwrap();
    assert_eq!(app.state.search.num_pages(), before - 5);
    assert!(
        app.pages("q=descale")
            .await
            .iter()
            .all(|(d, _)| *d != c.dishwasher_doc)
    );

    // Deleting a device takes it out of the scope (and the hit's devices).
    let (status, _) = app
        .send(Method::DELETE, &format!("/api/devices/{}", c.coffee), ed)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    app.state.search.sync().unwrap();
    let hit = &app.search("q=entkalken").await["hits"][0];
    assert!(hit["devices"].as_array().unwrap().is_empty(), "{hit}");
}

fn pdfium_or_skip(test: &str) -> bool {
    if manualhive_ingest::pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh)");
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn uploaded_pdf_becomes_searchable_and_reprocessing_does_not_duplicate() {
    if !pdfium_or_skip("uploaded_pdf_becomes_searchable_and_reprocessing_does_not_duplicate") {
        return;
    }
    let app = app();
    app.state.ingest.start();
    app.state.search.start();
    let pdf = manualhive_ingest::fixtures::manual_pdf();
    let boundary = "----mh-search-test";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"wm.pdf\"\r\n\
         Content-Type: application/pdf\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&pdf);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let (status, up) = app
        .send_body(
            Method::POST,
            "/api/documents",
            Some(&app.editor),
            Some((format!("multipart/form-data; boundary={boundary}"), body)),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{up}");
    let id = up["documents"][0]["id"].as_i64().unwrap();

    // The background indexer picks the pages up once they are processed.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (_, doc) = app
            .send(
                Method::GET,
                &format!("/api/documents/{id}"),
                Some(&app.reader),
            )
            .await;
        if doc["status"] == "ready" && app.pages("q=E24").await == vec![(id, 2)] {
            break;
        }
        assert!(Instant::now() < deadline, "not searchable in time: {doc}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let hit = &app.search("q=FOS").await["hits"][0];
    assert_eq!(
        (hit["document"]["id"].as_i64(), hit["page"].as_i64()),
        (Some(id), Some(2))
    );
    assert_eq!(hit["source"], "code");
    assert_eq!(app.pages("q=%22Pumpe%20blockiert%22").await, vec![(id, 2)]);

    let (status, _) = app
        .send(
            Method::POST,
            &format!("/api/documents/{id}/reprocess"),
            Some(&app.editor),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (_, doc) = app
            .send(
                Method::GET,
                &format!("/api/documents/{id}"),
                Some(&app.reader),
            )
            .await;
        if doc["status"] == "ready" {
            break;
        }
        assert!(Instant::now() < deadline, "not reprocessed in time: {doc}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    app.state.ingest.stop();
    app.state.search.shutdown();
    app.state.search.sync().unwrap();
    assert_eq!(app.pages("q=E24").await, vec![(id, 2)]);
    assert_eq!(app.state.search.num_pages(), 3);
}
