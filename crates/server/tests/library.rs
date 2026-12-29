//! Library API against the real router, a real SQLite file and a real
//! content-addressed store in a temporary data directory.

use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

struct App {
    router: Router,
    db: Database,
    dir: tempfile::TempDir,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|_| panic!("non-JSON body: {}", String::from_utf8_lossy(&self.bytes)))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
}

/// How a request authenticates.
#[derive(Clone, Copy)]
enum As<'a> {
    Anon,
    Bearer(&'a str),
    /// A session cookie without the CSRF header.
    CookieNoCsrf(&'a str),
}

fn app_with_limit(max_upload_bytes: u64) -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        max_upload_bytes,
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    App {
        router: router(AppState::new(config, db.clone()).unwrap()),
        db,
        dir,
    }
}

fn app() -> App {
    app_with_limit(manualhive_core::config::DEFAULT_MAX_UPLOAD_BYTES)
}

impl App {
    fn data(&self) -> &Path {
        self.dir.path()
    }

    /// A user with `role` and a Bearer token for it (no argon2 needed).
    fn token(&self, name: &str, role: Role) -> String {
        let conn = self.db.connect().unwrap();
        let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
        let (token, prefix) = new_api_token();
        manualhive_db::api_tokens::create(
            &conn,
            user.id,
            "test",
            &hash_token(&token),
            &prefix,
            None,
        )
        .unwrap();
        token
    }

    /// A session cookie (`mh_session=…`) for a new user with `role`.
    fn session(&self, name: &str, role: Role) -> String {
        let conn = self.db.connect().unwrap();
        let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
        let secret = manualhive_server::auth::random_hex(32);
        manualhive_db::sessions::create(
            &conn,
            &hash_token(&secret),
            user.id,
            manualhive_db::now_ms() + 3_600_000,
            None,
        )
        .unwrap();
        format!("{}={secret}", manualhive_server::auth::SESSION_COOKIE)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        who: As<'_>,
        content_type: Option<&str>,
        body: Vec<u8>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        match who {
            As::Anon => req = req.header(CSRF_HEADER, "1"),
            As::Bearer(t) => req = req.header(header::AUTHORIZATION, format!("Bearer {t}")),
            As::CookieNoCsrf(c) => req = req.header(header::COOKIE, c),
        }
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let res = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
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

    async fn get(&self, path: &str, who: As<'_>) -> Reply {
        self.request(Method::GET, path, who, None, Vec::new(), &[])
            .await
    }

    async fn json(&self, method: Method, path: &str, who: As<'_>, body: Value) -> Reply {
        self.request(
            method,
            path,
            who,
            Some("application/json"),
            body.to_string().into_bytes(),
            &[],
        )
        .await
    }

    async fn upload(&self, who: As<'_>, files: &[(&str, &[u8])]) -> Reply {
        let (ct, body) = multipart(files);
        self.request(Method::POST, "/api/documents", who, Some(&ct), body, &[])
            .await
    }

    /// Every file under the data directory (relative paths).
    fn files(&self) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else {
                    out.push(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut out = Vec::new();
        walk(self.data(), self.data(), &mut out);
        out.sort();
        out
    }

    fn store_files(&self) -> Vec<String> {
        self.files()
            .into_iter()
            .filter(|f| f.starts_with("store/"))
            .collect()
    }
}

/// A multipart/form-data body with one `files` field per file.
fn multipart(files: &[(&str, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "----manualhive-test-boundary-7MA4YWxkTrZu0gW";
    let mut body = Vec::new();
    for (name, bytes) in files {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// A small but structurally valid one-page PDF showing `text` (correct xref
/// offsets), padded with a comment to at least `min_len` bytes.
fn pdf(text: &str, min_len: usize) -> Vec<u8> {
    let content = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET");
    let padding = "%".to_owned() + &"x".repeat(min_len.saturating_sub(600)) + "\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    out.extend_from_slice(padding.as_bytes());
    let mut offsets = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{obj}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

const PNG: &[u8] = b"\x89PNG\r\n\x1A\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1F\x15\xC4\x89\0\0\0\rIDATx\x9Cc\xF8\xFF\xFF?\0\x05\xFE\x02\xFE\xA7\x35\x81\x84\0\0\0\0IEND\xAEB`\x82";

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Uploads one file as an editor and returns the document JSON.
async fn upload_one(app: &App, token: &str, name: &str, bytes: &[u8]) -> Value {
    let r = app.upload(As::Bearer(token), &[(name, bytes)]).await;
    assert!(
        r.status.is_success(),
        "{} {}",
        r.status,
        String::from_utf8_lossy(&r.bytes)
    );
    r.json()["documents"][0].clone()
}

#[tokio::test]
async fn same_pdf_twice_is_one_document_and_one_file() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let bytes = pdf("Descale every 3 months", 4000);
    let sha = sha_hex(&bytes);

    let r = app
        .upload(
            As::Bearer(&editor),
            &[("Bosch_SMV4HCX48E_manual_de.pdf", &bytes)],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let first = r.json()["documents"][0].clone();
    assert_eq!(first["sha256"], sha);
    assert_eq!(first["created"], true);
    assert_eq!(first["status"], "pending");
    assert_eq!(first["mime"], "application/pdf");
    assert_eq!(first["size"], bytes.len());
    assert_eq!(first["original_filename"], "Bosch_SMV4HCX48E_manual_de.pdf");

    let r = app
        .upload(As::Bearer(&editor), &[("copy.pdf", &bytes)])
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "known content is not created again"
    );
    let second = r.json()["documents"][0].clone();
    assert_eq!(second["id"], first["id"]);
    assert_eq!(second["created"], false);

    let stored = format!("store/sha256/{}/{sha}", &sha[..2]);
    assert_eq!(app.store_files(), vec![stored.clone()]);
    assert_eq!(std::fs::read(app.data().join(&stored)).unwrap(), bytes);
    assert!(
        !app.files().iter().any(|f| f.starts_with("tmp/")),
        "no temporary files left: {:?}",
        app.files()
    );
    let list = app.get("/api/documents", As::Bearer(&editor)).await.json();
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn several_files_per_request_and_magic_byte_validation() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let a = pdf("A", 0);
    let r = app
        .upload(
            As::Bearer(&editor),
            &[
                ("a.pdf", &a),
                ("photo.png", PNG),
                ("evil.pdf", b"<html><script>alert(1)</script></html>"),
                ("empty.pdf", b""),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let j = r.json();
    let docs = j["documents"].as_array().unwrap();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[1]["mime"], "image/png");
    assert_eq!(docs[1]["status"], "pending");
    let rejected = j["rejected"].as_array().unwrap();
    assert_eq!(rejected.len(), 2);
    assert_eq!(rejected[0]["filename"], "evil.pdf");
    assert_eq!(rejected[0]["error"], "unsupported_type");
    assert_eq!(rejected[1]["error"], "empty");
    assert_eq!(app.store_files().len(), 2);

    // Only unsupported files: 415. A large non-PDF is rejected early.
    let big_text = vec![b'a'; 300_000];
    let r = app
        .upload(As::Bearer(&editor), &[("notes.txt", &big_text)])
        .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(r.json()["error"], "unsupported_media_type");
    assert_eq!(app.store_files().len(), 2);

    // No file fields at all: 400; not multipart at all: 4xx JSON.
    let r = app.upload(As::Bearer(&editor), &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .json(
            Method::POST,
            "/api/documents",
            As::Bearer(&editor),
            json!({}),
        )
        .await;
    assert!(r.status.is_client_error());
    assert!(r.json()["error"].is_string());
    assert!(!app.files().iter().any(|f| f.starts_with("tmp/")));
}

#[tokio::test]
async fn upload_size_limit_is_enforced_without_leftovers() {
    let app = app_with_limit(64 * 1024);
    let editor = app.token("ed", Role::Editor);
    let small = pdf("small", 1000);
    assert_eq!(
        app.upload(As::Bearer(&editor), &[("small.pdf", &small)])
            .await
            .status,
        StatusCode::CREATED
    );
    let big = pdf("big", 200 * 1024);
    let r = app.upload(As::Bearer(&editor), &[("big.pdf", &big)]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(r.json()["error"], "payload_too_large");
    assert_eq!(app.store_files().len(), 1);
    assert!(!app.files().iter().any(|f| f.starts_with("tmp/")));
    let list = app.get("/api/documents", As::Bearer(&editor)).await.json();
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn byte_ranges_and_conditional_requests() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let reader = app.token("rd", Role::Reader);
    let bytes = pdf("Range test", 5000);
    let len = bytes.len();
    let doc = upload_one(&app, &editor, "Spülmaschine.pdf", &bytes).await;
    let path = format!("/api/documents/{}/file", doc["id"]);
    let gzip = ("accept-encoding", "gzip, br");

    let r = app
        .request(
            Method::GET,
            &path,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[("range", "bytes=0-99"), gzip],
        )
        .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.bytes.len(), 100);
    assert_eq!(r.bytes, bytes[..100]);
    assert_eq!(
        r.header("content-range"),
        Some(&*format!("bytes 0-99/{len}"))
    );
    assert_eq!(r.header("content-length"), Some("100"));
    assert_eq!(r.header("accept-ranges"), Some("bytes"));
    assert_eq!(r.header("content-type"), Some("application/pdf"));
    assert_eq!(r.header("content-encoding"), None, "never compressed");

    let r = app.get(&path, As::Bearer(&reader)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, bytes);
    assert_eq!(r.header("accept-ranges"), Some("bytes"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert!(
        r.header("content-disposition")
            .unwrap()
            .contains("Sp%C3%BClmaschine.pdf")
    );
    let etag = r.header("etag").unwrap().to_owned();
    assert_eq!(etag, format!("\"{}\"", doc["sha256"].as_str().unwrap()));

    // Downloads are named after the title, sanitized, keeping the extension.
    let r = app
        .json(
            Method::PUT,
            &format!("/api/documents/{}", doc["id"]),
            As::Bearer(&editor),
            json!({"title": "Spüler: Anleitung/2024", "doc_type": "manual"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let named = app.get(&path, As::Bearer(&reader)).await;
    assert_eq!(
        named.header("content-disposition"),
        Some(
            "inline; filename=\"Sp_ler Anleitung 2024.pdf\"; filename*=UTF-8''Sp%C3%BCler%20Anleitung%202024.pdf"
        )
    );
    let pdf = app
        .get(
            &format!("/api/documents/{}/pdf", doc["id"]),
            As::Bearer(&reader),
        )
        .await;
    assert!(
        pdf.header("content-disposition")
            .unwrap()
            .contains("Sp%C3%BCler%20Anleitung%202024.pdf")
    );

    let tail = app
        .request(
            Method::GET,
            &path,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[("range", "bytes=-10")],
        )
        .await;
    assert_eq!(tail.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(tail.bytes, bytes[len - 10..]);

    let r = app
        .request(
            Method::GET,
            &path,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[("range", &format!("bytes={len}-"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(r.header("content-range"), Some(&*format!("bytes */{len}")));

    let r = app
        .request(
            Method::GET,
            &path,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[("if-none-match", &etag)],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    assert!(r.bytes.is_empty());

    // A stale If-Range validator gets the whole file.
    let r = app
        .request(
            Method::GET,
            &path,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[("range", "bytes=0-9"), ("if-range", "\"other\"")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes.len(), len);

    let r = app
        .request(
            Method::HEAD,
            &path,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-length"), Some(&*len.to_string()));
    assert!(r.bytes.is_empty());

    assert_eq!(
        app.get(&path, As::Anon).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.get("/api/documents/999/file", As::Bearer(&reader))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn inbox_lists_only_unlinked_documents() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let a = upload_one(&app, &editor, "a.pdf", &pdf("A", 0)).await;
    let b = upload_one(&app, &editor, "b.pdf", &pdf("B", 0)).await;
    let inbox_ids = |r: Reply| -> Vec<i64> {
        let mut ids: Vec<i64> = r.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_i64().unwrap())
            .collect();
        ids.sort();
        ids
    };
    let (a, b) = (a["id"].as_i64().unwrap(), b["id"].as_i64().unwrap());
    assert_eq!(
        inbox_ids(app.get("/api/inbox", As::Bearer(&editor)).await),
        vec![a, b]
    );

    let dev = app
        .json(
            Method::POST,
            "/api/devices",
            As::Bearer(&editor),
            json!({"name": "Dishwasher"}),
        )
        .await;
    assert_eq!(dev.status, StatusCode::CREATED);
    let dev = dev.json()["id"].as_i64().unwrap();
    let link = format!("/api/devices/{dev}/documents/{a}");
    let r = app
        .request(
            Method::PUT,
            &link,
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        inbox_ids(app.get("/api/inbox", As::Bearer(&editor)).await),
        vec![b]
    );

    let d = app
        .get(&format!("/api/devices/{dev}"), As::Bearer(&editor))
        .await
        .json();
    assert_eq!(d["documents"][0]["id"], a);
    let doc = app
        .get(&format!("/api/documents/{a}"), As::Bearer(&editor))
        .await
        .json();
    assert_eq!(doc["devices"][0]["id"], dev);

    let r = app
        .request(
            Method::DELETE,
            &link,
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = app
        .request(
            Method::DELETE,
            &link,
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        inbox_ids(app.get("/api/inbox", As::Bearer(&editor)).await),
        vec![a, b]
    );

    // Deleting a device returns its documents to the Inbox.
    app.request(
        Method::PUT,
        &link,
        As::Bearer(&editor),
        None,
        Vec::new(),
        &[],
    )
    .await;
    let r = app
        .request(
            Method::DELETE,
            &format!("/api/devices/{dev}"),
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        inbox_ids(app.get("/api/inbox", As::Bearer(&editor)).await),
        vec![a, b]
    );

    let r = app
        .request(
            Method::PUT,
            &format!("/api/devices/{dev}/documents/{a}"),
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reader_may_read_but_not_mutate() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let reader = app.token("rd", Role::Reader);
    let doc = upload_one(&app, &editor, "a.pdf", &pdf("A", 0)).await["id"].clone();
    let dev = app
        .json(
            Method::POST,
            "/api/devices",
            As::Bearer(&editor),
            json!({"name": "Boiler"}),
        )
        .await
        .json()["id"]
        .clone();
    let loc = app
        .json(
            Method::POST,
            "/api/locations",
            As::Bearer(&editor),
            json!({"name": "Cellar"}),
        )
        .await
        .json()["id"]
        .clone();
    let ess = app
        .json(
            Method::POST,
            "/api/house-essentials",
            As::Bearer(&editor),
            json!({"title": "Water"}),
        )
        .await
        .json()["id"]
        .clone();

    for path in [
        "/api/documents".to_owned(),
        "/api/inbox".to_owned(),
        format!("/api/documents/{doc}"),
        format!("/api/documents/{doc}/file"),
        "/api/devices".to_owned(),
        format!("/api/devices/{dev}"),
        format!("/api/devices/{dev}/documents"),
        "/api/locations".to_owned(),
        format!("/api/locations/{loc}"),
        "/api/brands".to_owned(),
        "/api/house-essentials".to_owned(),
        format!("/api/house-essentials/{ess}"),
    ] {
        let r = app.get(&path, As::Bearer(&reader)).await;
        assert_eq!(r.status, StatusCode::OK, "reader GET {path}");
        assert_eq!(
            app.get(&path, As::Anon).await.status,
            StatusCode::UNAUTHORIZED,
            "anon GET {path}"
        );
    }

    let body = json!({"name": "X", "title": "X", "doc_type": "manual"});
    let mutations: Vec<(Method, String)> = vec![
        (Method::POST, "/api/devices".into()),
        (Method::PUT, format!("/api/devices/{dev}")),
        (Method::DELETE, format!("/api/devices/{dev}")),
        (Method::PUT, format!("/api/devices/{dev}/documents/{doc}")),
        (
            Method::DELETE,
            format!("/api/devices/{dev}/documents/{doc}"),
        ),
        (Method::POST, "/api/locations".into()),
        (Method::PUT, format!("/api/locations/{loc}")),
        (Method::DELETE, format!("/api/locations/{loc}")),
        (Method::PUT, format!("/api/documents/{doc}")),
        (Method::DELETE, format!("/api/documents/{doc}")),
        (Method::POST, "/api/house-essentials".into()),
        (Method::PUT, format!("/api/house-essentials/{ess}")),
        (Method::DELETE, format!("/api/house-essentials/{ess}")),
    ];
    for (method, path) in &mutations {
        let r = app
            .json(method.clone(), path, As::Bearer(&reader), body.clone())
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "reader {method} {path}");
        let r = app.json(method.clone(), path, As::Anon, body.clone()).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "anon {method} {path}");
    }
    let r = app
        .upload(As::Bearer(&reader), &[("b.pdf", &pdf("B", 0))])
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        app.store_files().len(),
        1,
        "a rejected upload stores nothing"
    );

    // Cookie sessions need CSRF protection for uploads too.
    let cookie = app.session("ed2", Role::Editor);
    let r = app
        .upload(As::CookieNoCsrf(&cookie), &[("b.pdf", &pdf("B", 0))])
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["error"], "csrf");

    // Nothing changed.
    assert_eq!(
        app.get(&format!("/api/devices/{dev}"), As::Bearer(&reader))
            .await
            .json()["name"],
        "Boiler"
    );
    // Personal lists are the reader's own business.
    let r = app
        .json(
            Method::POST,
            "/api/favorites",
            As::Bearer(&reader),
            json!({"device_id": dev}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = app
        .json(
            Method::POST,
            "/api/recents",
            As::Bearer(&reader),
            json!({"document_id": doc, "page_no": 2}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn path_traversal_in_filenames_cannot_escape_the_store() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let names = [
        "../../../../../tmp/evil.pdf",
        "..\\..\\..\\windows\\evil2.pdf",
        "/etc/passwd",
        "..",
    ];
    let mut docs = Vec::new();
    for (i, name) in names.iter().enumerate() {
        docs.push(upload_one(&app, &editor, name, &pdf(&format!("t{i}"), 0)).await);
    }
    assert_eq!(docs[0]["original_filename"], "evil.pdf");
    assert_eq!(docs[1]["original_filename"], "evil2.pdf");
    assert_eq!(docs[2]["original_filename"], "passwd");
    assert_eq!(docs[3]["original_filename"], "upload");

    // Every file in the data directory is the database, the search index or
    // a hash-named store file.
    for f in app.files() {
        let ok = f.starts_with("manualhive.db")
            || f.starts_with(&format!("index/v{}/", manualhive_search::SCHEMA_VERSION))
            || f.strip_prefix("store/sha256/").is_some_and(|rest| {
                let (dir, name) = rest.split_once('/').unwrap();
                manualhive_core::store::is_sha256_hex(name) && name.starts_with(dir)
            });
        assert!(ok, "unexpected file {f}");
    }
    assert!(!app.data().parent().unwrap().join("tmp/evil.pdf").exists());
    assert!(!Path::new("/tmp/evil.pdf").exists());

    for path in [
        "/api/documents/..%2F..%2Fmanualhive.db/file",
        "/api/documents/../../manualhive.db/file",
        "/api/documents/1%2F..%2F2/file",
    ] {
        let r = app.get(path, As::Bearer(&editor)).await;
        assert!(r.status.is_client_error(), "{path}: {}", r.status);
        assert_ne!(r.header("content-type"), Some("application/octet-stream"));
    }
}

#[tokio::test]
async fn locations_devices_essentials_and_documents_crud() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let e = As::Bearer(&editor);

    // Locations: nested, moved, cycles refused, deleted.
    let house = app
        .json(Method::POST, "/api/locations", e, json!({"name": "House"}))
        .await
        .json();
    let kitchen = app
        .json(
            Method::POST,
            "/api/locations",
            e,
            json!({"name": "Kitchen", "parent_id": house["id"]}),
        )
        .await;
    assert_eq!(kitchen.status, StatusCode::CREATED);
    let kitchen = kitchen.json();
    assert_eq!(kitchen["parent_id"], house["id"]);
    let r = app
        .json(
            Method::PUT,
            &format!("/api/locations/{}", house["id"]),
            e,
            json!({"name": "House", "parent_id": kitchen["id"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .json(
            Method::PUT,
            &format!("/api/locations/{}", kitchen["id"]),
            e,
            json!({"name": "Küche", "sort": 2}),
        )
        .await;
    assert_eq!(r.json()["name"], "Küche");
    assert_eq!(r.json()["parent_id"], Value::Null);
    let r = app
        .json(Method::POST, "/api/locations", e, json!({"name": "  "}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Devices: brand by name, facts, validation (impossible date → 400).
    let r = app
        .json(
            Method::POST,
            "/api/devices",
            e,
            json!({"name": "Dishwasher", "brand": "BOSCH", "model": "SMV4HCX48E/01",
                   "location_id": kitchen["id"], "purchase_date": "2024-02-29",
                   "warranty_end": "2026-02-28", "price_cents": 64900, "currency": "eur",
                   "custom_fields": {"hardness": 3}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let dev = r.json();
    assert_eq!(dev["brand"], "BOSCH");
    assert_eq!(dev["model_normalized"], "SMV4HCX48E");
    assert_eq!(dev["currency"], "EUR");
    assert_eq!(dev["custom_fields"]["hardness"], 3);
    let r = app
        .json(
            Method::POST,
            "/api/devices",
            e,
            json!({"name": "Washer", "brand": "Robert Bosch GmbH"}),
        )
        .await;
    assert_eq!(
        r.json()["brand_id"],
        dev["brand_id"],
        "brand names are normalized"
    );
    let r = app
        .json(
            Method::POST,
            "/api/devices",
            e,
            json!({"name": "X", "warranty_end": "2024-02-31"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "invalid");
    let r = app
        .json(
            Method::POST,
            "/api/devices",
            e,
            json!({"name": "X", "location_id": 999}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .json(
            Method::PUT,
            &format!("/api/devices/{}", dev["id"]),
            e,
            json!({"name": "Dishwasher (old)"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["brand_id"], Value::Null);
    let r = app
        .get(&format!("/api/devices?location_id={}", kitchen["id"]), e)
        .await;
    assert_eq!(r.json().as_array().unwrap().len(), 0);
    assert_eq!(
        app.get("/api/devices", e)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        app.get("/api/devices?location_id=abc", e).await.status,
        StatusCode::BAD_REQUEST
    );
    let brands = app.get("/api/brands", e).await.json();
    assert_eq!(brands.as_array().unwrap().len(), 1);

    // Document metadata and deletion (removes the stored file).
    let doc = upload_one(&app, &editor, "a.pdf", &pdf("A", 0)).await;
    let r = app
        .json(
            Method::PUT,
            &format!("/api/documents/{}", doc["id"]),
            e,
            json!({"title": "Manual", "doc_type": "manual", "source_url": "https://example.com/a.pdf", "official": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json()["doc_type"], "manual");
    assert_eq!(r.json()["official"], true);
    let r = app
        .json(
            Method::PUT,
            &format!("/api/documents/{}", doc["id"]),
            e,
            json!({"doc_type": "nonsense"}),
        )
        .await;
    assert!(r.status.is_client_error());

    // House essentials pointing at a document page.
    let r = app
        .json(
            Method::POST,
            "/api/house-essentials",
            e,
            json!({"title": "Fuse box", "body": "Hallway, behind the mirror", "location_id": house["id"],
                   "document_id": doc["id"], "page_no": 3}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let ess = r.json();
    let r = app
        .json(
            Method::PUT,
            &format!("/api/house-essentials/{}", ess["id"]),
            e,
            json!({"title": "Fuses", "page_no": 3}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "page_no needs a document"
    );
    let r = app
        .json(
            Method::PUT,
            &format!("/api/house-essentials/{}", ess["id"]),
            e,
            json!({"title": "Fuses"}),
        )
        .await;
    assert_eq!(r.json()["title"], "Fuses");
    assert_eq!(
        app.get("/api/house-essentials", e)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Favorites and recents.
    let fav = app
        .json(
            Method::POST,
            "/api/favorites",
            e,
            json!({"document_id": doc["id"]}),
        )
        .await;
    assert_eq!(fav.status, StatusCode::CREATED);
    let r = app
        .json(
            Method::POST,
            "/api/favorites",
            e,
            json!({"device_id": 1, "document_id": doc["id"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    app.json(
        Method::POST,
        "/api/recents",
        e,
        json!({"device_id": dev["id"]}),
    )
    .await;
    app.json(
        Method::POST,
        "/api/recents",
        e,
        json!({"document_id": doc["id"], "page_no": 4}),
    )
    .await;
    let recents = app.get("/api/recents?limit=10", e).await.json();
    assert_eq!(recents.as_array().unwrap().len(), 2);
    assert_eq!(recents[0]["page_no"], 4);

    let stored = app.store_files();
    assert_eq!(stored.len(), 1);
    let r = app
        .request(
            Method::DELETE,
            &format!("/api/documents/{}", doc["id"]),
            e,
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(app.store_files().is_empty(), "stored file removed");
    assert_eq!(
        app.get(&format!("/api/documents/{}", doc["id"]), e)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(app.get("/api/favorites", e).await.json(), json!([]));
    let ess = app
        .get(&format!("/api/house-essentials/{}", ess["id"]), e)
        .await
        .json();
    assert_eq!(ess["document_id"], Value::Null);

    // Re-uploading the same content after deletion works.
    let again = upload_one(&app, &editor, "a.pdf", &pdf("A", 0)).await;
    assert_eq!(again["created"], true);
    assert_eq!(app.store_files(), stored);

    let r = app
        .request(
            Method::DELETE,
            &format!("/api/locations/{}", house["id"]),
            e,
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = app
        .request(
            Method::DELETE,
            &format!("/api/house-essentials/{}", ess["id"]),
            e,
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn if_range_needs_a_strong_matching_etag() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let bytes = pdf("If-Range", 3000);
    let doc = upload_one(&app, &editor, "r.pdf", &bytes).await;
    let path = format!("/api/documents/{}/file", doc["id"]);
    let etag = format!("\"{}\"", doc["sha256"].as_str().unwrap());
    let weak = format!("W/{etag}");
    let get = |if_range: String| {
        let (app, path, editor) = (&app, &path, &editor);
        async move {
            app.request(
                Method::GET,
                path,
                As::Bearer(editor),
                None,
                Vec::new(),
                &[("range", "bytes=0-9"), ("if-range", &if_range)],
            )
            .await
        }
    };
    let r = get(etag.clone()).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.bytes, bytes[..10]);
    for stale in [
        weak,
        "Wed, 21 Oct 2015 07:28:00 GMT".to_owned(),
        "*".to_owned(),
    ] {
        let r = get(stale.clone()).await;
        assert_eq!(r.status, StatusCode::OK, "If-Range: {stale}");
        assert_eq!(r.bytes.len(), bytes.len());
    }
}

#[tokio::test]
async fn failed_insert_removes_only_a_newly_placed_file() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let kept = pdf("already here", 1000);
    upload_one(&app, &editor, "kept.pdf", &kept).await;
    app.db
        .connect()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_docs BEFORE INSERT ON documents
             BEGIN SELECT RAISE(ABORT, 'insert refused by test'); END;",
        )
        .unwrap();

    let fresh = pdf("brand new", 1000);
    let r = app
        .upload(As::Bearer(&editor), &[("new.pdf", &fresh)])
        .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    let stores = app.store_files();
    assert_eq!(stores.len(), 1, "{stores:?}");
    assert!(stores[0].ends_with(&sha_hex(&kept)));

    // The same content as an existing document: the file stays.
    let r = app
        .upload(As::Bearer(&editor), &[("again.pdf", &kept)])
        .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(app.store_files(), stores);
}

#[tokio::test]
async fn deleting_a_document_clears_essential_page_references() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let doc = upload_one(&app, &editor, "fuses.pdf", &pdf("Fuse box", 1000)).await;
    let r = app
        .json(
            Method::POST,
            "/api/house-essentials",
            As::Bearer(&editor),
            json!({"title": "Fuse box", "document_id": doc["id"], "page_no": 1}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let ess = r.json();
    let r = app
        .request(
            Method::DELETE,
            &format!("/api/documents/{}", doc["id"]),
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let e = app
        .get(
            &format!("/api/house-essentials/{}", ess["id"]),
            As::Bearer(&editor),
        )
        .await
        .json();
    assert_eq!(e["document_id"], Value::Null);
    assert_eq!(e["page_no"], Value::Null);
    assert_eq!(e["title"], "Fuse box");
    // It can be saved back unchanged.
    let r = app
        .json(
            Method::PUT,
            &format!("/api/house-essentials/{}", ess["id"]),
            As::Bearer(&editor),
            json!({"title": e["title"], "body": e["body"], "document_id": e["document_id"], "page_no": e["page_no"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

fn image_bytes(w: u32, h: u32, format: image::ImageFormat, rgba: bool) -> Vec<u8> {
    let img = if rgba {
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(w, h, |x, _| {
            image::Rgba([200, 120, (x % 255) as u8, 128])
        }))
    } else {
        image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 255) as u8, (y % 255) as u8, 90])
        }))
    };
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

#[tokio::test]
async fn device_icon_emoji_and_photo() {
    let app = app();
    let editor = app.token("ed", Role::Editor);
    let reader = app.token("rd", Role::Reader);

    // Emoji: validated, stored, replaced by a full update.
    let r = app
        .json(
            Method::POST,
            "/api/devices",
            As::Bearer(&editor),
            json!({"name": "Coffee machine", "icon_emoji": " ☕ "}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let dev = r.json();
    assert_eq!(dev["icon_emoji"], "☕");
    let id = dev["id"].as_i64().unwrap();
    let path = format!("/api/devices/{id}");
    for bad in ["abc", "☕☕☕☕☕☕", "☕ x", "1"] {
        let r = app
            .json(
                Method::PUT,
                &path,
                As::Bearer(&editor),
                json!({"name": "Coffee machine", "icon_emoji": bad}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = app
        .json(
            Method::PUT,
            &path,
            As::Bearer(&editor),
            json!({"name": "Coffee machine", "icon_emoji": "🧊"}),
        )
        .await;
    assert_eq!(r.json()["icon_emoji"], "🧊");

    // Photo: editors only, scaled down, served to readers.
    let photo = format!("{path}/photo");
    let big = image_bytes(1200, 800, image::ImageFormat::Png, false);
    let (ct, body) = multipart(&[("me.png", &big)]);
    let r = app
        .request(
            Method::PUT,
            &photo,
            As::Bearer(&reader),
            Some(&ct),
            body.clone(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        app.get(&photo, As::Bearer(&reader)).await.status,
        StatusCode::NOT_FOUND
    );
    let r = app
        .request(
            Method::PUT,
            &photo,
            As::Bearer(&editor),
            Some(&ct),
            body,
            &[],
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.bytes)
    );
    let d = r.json();
    assert_eq!(d["photo_mime"], "image/jpeg");
    let first_sha = d["photo_sha256"].as_str().unwrap().to_owned();
    assert!(app.store_files().iter().any(|f| f.ends_with(&first_sha)));
    let r = app.get(&photo, As::Bearer(&reader)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), Some("image/jpeg"));
    let img = image::load_from_memory(&r.bytes).unwrap();
    assert_eq!((img.width(), img.height()), (256, 171));
    let etag = r.header("etag").unwrap().to_owned();
    let r = app
        .request(
            Method::GET,
            &photo,
            As::Bearer(&reader),
            None,
            Vec::new(),
            &[("if-none-match", &etag)],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);

    // Not an image: 415. A transparent WebP becomes a PNG and replaces the
    // first photo, whose file goes.
    let (ct, body) = multipart(&[("x.pdf", &pdf("not a photo", 1000))]);
    let r = app
        .request(
            Method::PUT,
            &photo,
            As::Bearer(&editor),
            Some(&ct),
            body,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let webp = image_bytes(64, 64, image::ImageFormat::WebP, true);
    let (ct, body) = multipart(&[("me.webp", &webp)]);
    let r = app
        .request(
            Method::PUT,
            &photo,
            As::Bearer(&editor),
            Some(&ct),
            body,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let d = r.json();
    assert_eq!(d["photo_mime"], "image/png");
    let sha = d["photo_sha256"].as_str().unwrap().to_owned();
    assert!(!app.store_files().iter().any(|f| f.ends_with(&first_sha)));

    // The device detail carries both; a backup holds the photo and restores it.
    let detail = app.get(&path, As::Bearer(&reader)).await.json();
    assert_eq!(detail["icon_emoji"], "🧊");
    assert_eq!(detail["photo_sha256"], sha.as_str());
    let out = tempfile::tempdir().unwrap();
    let zip_path = out.path().join("b.zip");
    manualhive_server::ownership::backup::create(app.data(), &zip_path).unwrap();
    let names: Vec<String> = {
        let f = std::fs::File::open(&zip_path).unwrap();
        let z = zip::ZipArchive::new(f).unwrap();
        z.file_names().map(|n| n.unwrap().into_owned()).collect()
    };
    assert!(names.iter().any(|n| n.ends_with(&sha)), "{names:?}");
    let target = out.path().join("restored");
    manualhive_server::ownership::backup::restore(&zip_path, &target).unwrap();
    let restored = Database::open_in_dir(&target).unwrap();
    let dev = manualhive_db::devices::get(&restored.connect().unwrap(), id).unwrap();
    assert_eq!(dev.icon_emoji.as_deref(), Some("🧊"));
    assert_eq!(dev.photo_sha256.as_deref(), Some(sha.as_str()));
    assert!(
        manualhive_core::store::path_for(&target.join("store"), &sha)
            .unwrap()
            .is_file()
    );

    // Removing it: 204, then 404, and the file goes.
    let r = app
        .request(
            Method::DELETE,
            &photo,
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get(&photo, As::Bearer(&reader)).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(!app.store_files().iter().any(|f| f.ends_with(&sha)));

    // Deleting a device takes its photo file along.
    let (ct, body) = multipart(&[("me.png", &big)]);
    let r = app
        .request(
            Method::PUT,
            &photo,
            As::Bearer(&editor),
            Some(&ct),
            body,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let sha = r.json()["photo_sha256"].as_str().unwrap().to_owned();
    assert!(app.store_files().iter().any(|f| f.ends_with(&sha)));
    let r = app
        .request(
            Method::DELETE,
            &path,
            As::Bearer(&editor),
            None,
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!app.store_files().iter().any(|f| f.ends_with(&sha)));
}
