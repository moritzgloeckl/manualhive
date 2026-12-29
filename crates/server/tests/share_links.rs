//! Share links against the real router, a real SQLite file, real
//! stored PDFs and real PDFium renders: off by default; created by admins
//! and the editors of the space only; the guest view shows notes, house
//! essentials and official links, and manual pages only when included;
//! nothing of another device, another space, a receipt, a warranty paper,
//! a price or AI text the household did not approve; identical 404s for
//! unknown, expired, revoked and switched-off links and for path tricks;
//! the guest headers on every response; guessing limited per address;
//! views logged with a coarse client; only the secret's hash stored.
//!
//! The manual-page checks skip without PDFium unless
//! MANUALHIVE_REQUIRE_PDFIUM=1.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_db::api_tokens::Scope;
use manualhive_db::spaces::{self, DEFAULT_SPACE_ID as HOME, Membership};
use manualhive_db::{devices, documents, essentials, links, locations, notes};
use manualhive_ingest::pdf;
use manualhive_ingest::pdfwrite::{Document, Page};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0";

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    flat: i64,
    admin: String,
    home_ed: String,
    home_rd: String,
    flat_ed: String,
    kitchen: i64,
    dishwasher: i64,
    oven: i64,
    flat_boiler: i64,
    /// The dishwasher's manual, its receipt and its warranty paper.
    manual: i64,
    receipt: i64,
    warranty: i64,
    /// The oven's manual (same space, not shared with the dishwasher).
    oven_manual: i64,
    /// The flat boiler's manual.
    flat_manual: i64,
    /// Whether the PDFs were processed (PDFium present).
    processed: bool,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
    text: String,
    body: Value,
}

fn user(db: &Database, name: &str, role: Role, member: &[(i64, Role)]) -> String {
    let conn = db.connect().unwrap();
    let u = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let m: Vec<Membership> = member
        .iter()
        .map(|(space_id, role)| Membership {
            space_id: *space_id,
            role: *role,
        })
        .collect();
    spaces::set_memberships(&conn, u.id, &m).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create_scoped(
        &conn,
        u.id,
        "t",
        &hash_token(&token),
        &prefix,
        None,
        Scope::Api,
    )
    .unwrap();
    token
}

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("{test}: PDFium not found, manual pages skipped");
    false
}

async fn app() -> App {
    app_with(|_| {}).await
}

async fn app_with(tweak: impl FnOnce(&mut Config)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    tweak(&mut config);
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let (flat, kitchen, dishwasher, oven, flat_boiler) = {
        let conn = db.connect().unwrap();
        let flat = spaces::create(&conn, "Holiday flat").unwrap().id;
        let kitchen = locations::create(&conn, HOME, None, "Kitchen").unwrap().id;
        let cellar = locations::create(&conn, HOME, None, "Cellar").unwrap().id;
        let hall = locations::create(&conn, flat, None, "Flat hall")
            .unwrap()
            .id;
        let dishwasher = devices::create(
            &conn,
            HOME,
            &devices::DeviceInput {
                name: "Dishwasher".into(),
                location_id: Some(kitchen),
                model: Some("SMV4HCX48E".into()),
                serial: Some("FD9901SERIALX".into()),
                brand_id: Some(
                    manualhive_db::brands::get_or_create(&conn, "Bosch")
                        .unwrap()
                        .id,
                ),
                device_type: Some("Dishwasher".into()),
                price_cents: Some(64_900),
                currency: Some("EUR".into()),
                seller: Some("Shopsellerco".into()),
                warranty_end: Some("2031-02-03".into()),
                warranty_notes: Some("Extended by Warrantyproviderco".into()),
                custom_fields: serde_json::from_value(
                    json!({"Colour": "Turquoisecolour", "Kaufpreis": "649"}),
                )
                .unwrap(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let oven = devices::create(
            &conn,
            HOME,
            &devices::DeviceInput {
                name: "Oven".into(),
                location_id: Some(cellar),
                serial: Some("OVENSERIAL77".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let flat_boiler = devices::create(
            &conn,
            flat,
            &devices::DeviceInput {
                name: "Flat boiler".into(),
                location_id: Some(hall),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        (flat, kitchen, dishwasher, oven, flat_boiler)
    };
    let admin = user(&db, "boss", Role::Admin, &[]);
    let home_ed = user(&db, "hanna", Role::Editor, &[(HOME, Role::Editor)]);
    let home_rd = user(&db, "rita", Role::Reader, &[(HOME, Role::Reader)]);
    let flat_ed = user(&db, "fritz", Role::Editor, &[(flat, Role::Editor)]);
    let mut app = App {
        router: router(state.clone()),
        state,
        db,
        dir,
        flat,
        admin,
        home_ed,
        home_rd,
        flat_ed,
        kitchen,
        dishwasher,
        oven,
        flat_boiler,
        manual: 0,
        receipt: 0,
        warranty: 0,
        oven_manual: 0,
        flat_manual: 0,
        processed: false,
    };
    app.manual = app.upload(&app.home_ed, "dishwasher.pdf", 3, None).await;
    app.receipt = app.upload(&app.home_ed, "receipt.pdf", 1, None).await;
    app.warranty = app.upload(&app.home_ed, "warranty.pdf", 2, None).await;
    app.oven_manual = app.upload(&app.home_ed, "oven.pdf", 4, None).await;
    app.flat_manual = app
        .upload(&app.flat_ed, "boiler.pdf", 5, Some(app.flat))
        .await;
    app.processed = pdf::available();
    if app.processed {
        app.state.ingest.run_until_idle().unwrap();
    }
    {
        let conn = app.db.connect().unwrap();
        for (dev, doc) in [
            (dishwasher, app.manual),
            (dishwasher, app.receipt),
            (dishwasher, app.warranty),
            (oven, app.oven_manual),
            (flat_boiler, app.flat_manual),
        ] {
            documents::link(&conn, dev, doc).unwrap();
        }
        conn.execute(
            "UPDATE documents SET title = 'Dishwasher manual',
                 source_url = 'https://www.bosch-home.com/manuals/smv4.pdf', official = 1
             WHERE id = ?1",
            [app.manual],
        )
        .unwrap();
        conn.execute(
            "UPDATE documents SET doc_type = 'receipt', title = 'Receipttitleword' WHERE id = ?1",
            [app.receipt],
        )
        .unwrap();
        conn.execute(
            "UPDATE documents SET doc_type = 'warranty', title = 'Warrantytitleword'
             WHERE id = ?1",
            [app.warranty],
        )
        .unwrap();
        conn.execute(
            "UPDATE documents SET title = 'Flatboilermanualword' WHERE id = ?1",
            [app.flat_manual],
        )
        .unwrap();
        conn.execute(
            "UPDATE documents SET title = 'Ovenmanualword' WHERE id = ?1",
            [app.oven_manual],
        )
        .unwrap();
        // An official web page and the household's own video.
        let (page, _) = links::create(
            &conn,
            &links::NewLink {
                space_id: HOME,
                url: "https://www.bosch-home.com/support/smv4".into(),
                title: Some("Bosch support page".into()),
                notes: "Register here".into(),
                ..Default::default()
            },
        )
        .unwrap();
        conn.execute("UPDATE documents SET official = 1 WHERE id = ?1", [page.id])
            .unwrap();
        documents::link(&conn, dishwasher, page.id).unwrap();
        let (video, _) = links::create(
            &conn,
            &links::NewLink {
                space_id: HOME,
                url: "https://www.youtube.com/watch?v=abc123".into(),
                title: Some("Descaling video".into()),
                ..Default::default()
            },
        )
        .unwrap();
        documents::link(&conn, dishwasher, video.id).unwrap();
        notes::create_for_device(&conn, dishwasher, "Use 2 tablets, not 1.", None).unwrap();
        notes::create_for_device(&conn, dishwasher, "We paid 499 EUR at Pricenoteshop", None)
            .unwrap();
        notes::create_for_device(&conn, flat_boiler, "Flatnoteword", None).unwrap();
        essentials::create(
            &conn,
            HOME,
            &essentials::EssentialInput {
                title: "Kitchen water valve".into(),
                body: "Under the **sink**, turn right.".into(),
                location_id: Some(kitchen),
                ..Default::default()
            },
        )
        .unwrap();
        // An essential that points to the dishwasher's manual: the one a
        // device link shows.
        essentials::create(
            &conn,
            HOME,
            &essentials::EssentialInput {
                title: "Rinse aid refill".into(),
                body: "Blue bottle under the sink.".into(),
                document_id: Some(app.manual),
                ..Default::default()
            },
        )
        .unwrap();
        essentials::create(
            &conn,
            HOME,
            &essentials::EssentialInput {
                title: "Fuse box".into(),
                body: "In the cellar.".into(),
                ..Default::default()
            },
        )
        .unwrap();
        essentials::create(
            &conn,
            flat,
            &essentials::EssentialInput {
                title: "Flatessentialword".into(),
                ..Default::default()
            },
        )
        .unwrap();
        if app.processed {
            manualhive_db::pins::create(
                &conn,
                dishwasher,
                &manualhive_db::pins::PinInput {
                    document_id: app.manual,
                    page_no: 2,
                    title: "Filter cleaning".into(),
                },
                None,
            )
            .unwrap();
            // AI text nobody approved: key functions and a page
            // summary.
            conn.execute(
                "INSERT INTO ai_cheat_functions (device_id, document_id, page_no, ord, name,
                     description, quote, model_id, prompt_version, generated_at)
                 VALUES (?1, ?2, 1, 0, 'Aifunctionword', 'Aidescriptionword', 'q', 'm', 1, 0)",
                (dishwasher, app.manual),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ai_page_texts (page_id, document_id, page_no, lang, summary, model,
                     prompt_version, generated_at)
                 SELECT id, document_id, page_no, 'en', 'Aisummaryword', 'p/m', 1, 0
                 FROM pages WHERE document_id = ?1 AND page_no = 1",
                [app.manual],
            )
            .unwrap();
        }
    }
    app
}

impl App {
    async fn request(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
        ip: [u8; 4],
        ua: Option<&str>,
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "manualhive.local:8080");
        if let Some(t) = token {
            req = req
                .header(header::AUTHORIZATION, format!("Bearer {t}"))
                .header(CSRF_HEADER, "1");
        }
        if let Some(ua) = ua {
            req = req.header(header::USER_AGENT, ua);
        }
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((ip, 40000))));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            bytes,
            text,
        }
    }

    async fn api(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        self.request(method, path, Some(token), body, [127, 0, 0, 1], None)
            .await
    }

    /// A guest request from `ip`.
    async fn guest(&self, path: &str, ip: [u8; 4]) -> Reply {
        self.request(Method::GET, path, None, None, ip, Some(FIREFOX))
            .await
    }

    async fn upload(&self, token: &str, name: &str, pages: usize, space: Option<i64>) -> i64 {
        let boundary = "----mh-share-test";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/pdf\r\n\r\n"
        )
        .into_bytes();
        // Distinct files: the name is drawn on every page.
        let doc = Document {
            pages: (1..=pages)
                .map(|k| Page::a4().text(72.0, 760.0, 14.0, &format!("{name} page {k}")))
                .collect(),
            ..Default::default()
        };
        body.extend_from_slice(&doc.to_bytes());
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/documents")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(CSRF_HEADER, "1")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            );
        if let Some(s) = space {
            req = req.header("x-manualhive-space", s.to_string());
        }
        let res = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v["documents"][0]["id"].as_i64().unwrap()
    }

    async fn switch(&self, on: bool) {
        let r = self
            .api(
                Method::PUT,
                "/api/settings/share-links",
                &self.admin,
                Some(json!({"enabled": on})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }

    /// Creates a link; returns `(id, path)`.
    async fn share(&self, token: &str, body: Value) -> (i64, String) {
        let mut body = body;
        let obj = body.as_object_mut().unwrap();
        obj.entry("recipient").or_insert(json!("Anna"));
        obj.entry("expires_in_days").or_insert(json!(7));
        let r = self
            .api(Method::POST, "/api/share-links", token, Some(body))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        let secret = r.body["secret"].as_str().unwrap().to_owned();
        assert_eq!(secret.len(), 43);
        assert_eq!(r.body["path"], format!("/s/{secret}"));
        // No public base URL saved and no trusted proxy: the server does
        // not build an address from the client's Host header.
        assert_eq!(r.body["url"], Value::Null, "{}", r.text);
        assert_eq!(r.body["public_base_url_set"], false);
        assert_eq!(r.body["link"]["status"], "active");
        (
            r.body["link"]["id"].as_i64().unwrap(),
            format!("/s/{secret}"),
        )
    }

    fn count(&self, sql: &str) -> i64 {
        let conn = self.db.connect().unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

/// The guest headers on `r`.
fn assert_guest_headers(r: &Reply, what: &str) {
    let h = |n: &str| {
        r.headers
            .get(n)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    assert!(h("x-robots-tag").contains("noindex"), "{what}");
    assert!(h("x-robots-tag").contains("nofollow"), "{what}");
    assert_eq!(h("referrer-policy"), "no-referrer", "{what}");
    assert_eq!(h("cache-control"), "no-store", "{what}");
    let csp = h("content-security-policy");
    assert!(csp.starts_with("default-src 'none'"), "{what}: {csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{what}: {csp}");
    assert!(
        !csp.contains("unsafe-inline") && !csp.contains("script-src"),
        "{what}: {csp}"
    );
    assert_eq!(h("x-content-type-options"), "nosniff", "{what}");
    assert!(r.headers.get(header::SET_COOKIE).is_none(), "{what}");
}

/// The text of the shared page holds none of `words`.
fn assert_absent(text: &str, words: &[&str], what: &str) {
    for w in words {
        assert!(!text.contains(w), "{what}: {w:?} must not be shown");
    }
}

#[tokio::test]
async fn links_are_off_by_default_and_only_editors_of_the_space_make_them() {
    let app = app().await;
    let device = json!({"device_id": app.dishwasher});
    // Off by default: nothing can be created, the list says so.
    let r = app
        .api(
            Method::POST,
            "/api/share-links",
            &app.home_ed,
            Some(json!({
                "device_id": app.dishwasher, "recipient": "Anna", "expires_in_days": 7
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.body["error"], "share_links_off");
    let r = app
        .api(
            Method::GET,
            &format!("/api/share-links?device={}", app.dishwasher),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["enabled"], false);
    assert_eq!(r.body["max_days"], 90);
    // The switch is the admins'.
    let r = app
        .api(Method::GET, "/api/settings/share-links", &app.admin, None)
        .await;
    assert_eq!(r.body, json!({"enabled": false, "last_restore": null}));
    let r = app
        .api(
            Method::PUT,
            "/api/settings/share-links",
            &app.home_ed,
            Some(json!({"enabled": true})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    app.switch(true).await;

    // Options are checked.
    for (body, why) in [
        (json!({"recipient": " ", "expires_in_days": 7}), "recipient"),
        (
            json!({"recipient": "Anna", "expires_in_days": 91}),
            "too long",
        ),
        (
            json!({"recipient": "Anna", "expires_in_days": 0}),
            "no expiry",
        ),
        (json!({"recipient": "Anna"}), "expiry missing"),
        (
            json!({"recipient": "Anna", "expires_in_days": 7, "allow_download": true}),
            "download without files",
        ),
    ] {
        let mut b = body.clone();
        b["device_id"] = json!(app.dishwasher);
        let r = app
            .api(Method::POST, "/api/share-links", &app.home_ed, Some(b))
            .await;
        assert!(r.status.is_client_error(), "{why}: {}", r.text);
        assert_ne!(r.status, StatusCode::FORBIDDEN, "{why}");
    }
    let r = app
        .api(Method::POST, "/api/share-links", &app.home_ed, Some(json!({
            "device_id": app.dishwasher, "space_id": HOME, "recipient": "A", "expires_in_days": 1
        })))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "two targets");

    // A reader of the space, and an editor of another space, cannot.
    let r = app
        .api(
            Method::POST,
            "/api/share-links",
            &app.home_rd,
            Some(json!({
                "device_id": app.dishwasher, "recipient": "A", "expires_in_days": 1
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    for (body, list) in [
        (
            json!({"device_id": app.dishwasher}),
            format!("/api/share-links?device={}", app.dishwasher),
        ),
        (
            json!({"location_id": app.kitchen}),
            format!("/api/share-links?location={}", app.kitchen),
        ),
        (
            json!({"space_id": HOME}),
            format!("/api/share-links?space={HOME}"),
        ),
    ] {
        let mut b = body.clone();
        b["recipient"] = json!("A");
        b["expires_in_days"] = json!(1);
        let r = app
            .api(Method::POST, "/api/share-links", &app.flat_ed, Some(b))
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{body}: {}", r.text);
        let r = app.api(Method::GET, &list, &app.flat_ed, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{list}");
        let r = app.api(Method::GET, &list, &app.home_rd, None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{list}");
    }

    // Editors of the space and admins can; the list shows both.
    let (id, _) = app.share(&app.home_ed, device.clone()).await;
    app.share(&app.admin, device.clone()).await;
    let r = app
        .api(
            Method::GET,
            &format!("/api/share-links?device={}", app.dishwasher),
            &app.home_ed,
            None,
        )
        .await;
    let links = r.body["links"].as_array().unwrap();
    assert_eq!(links.len(), 2);
    assert_eq!(r.body["enabled"], true);
    assert_eq!(links[1]["id"], id);
    assert_eq!(links[1]["recipient"], "Anna");
    assert_eq!(links[1]["creator"], "hanna");
    assert_eq!(links[1]["view_count"], 0);
    assert!(links[1].get("token_hash").is_none() && links[1].get("secret").is_none());
    let week = links[1]["expires_at"].as_i64().unwrap() - links[1]["created_at"].as_i64().unwrap();
    assert_eq!(week, 7 * 86_400_000);
    // The link is not listed elsewhere.
    let r = app
        .api(
            Method::GET,
            &format!("/api/share-links?device={}", app.oven),
            &app.home_ed,
            None,
        )
        .await;
    assert!(r.body["links"].as_array().unwrap().is_empty());
    // Revoke and the view log: not across spaces, not for readers.
    for path in [
        format!("/api/share-links/{id}/views"),
        format!("/api/share-links/{id}/revoke"),
    ] {
        let method = if path.ends_with("revoke") {
            Method::POST
        } else {
            Method::GET
        };
        let r = app.api(method.clone(), &path, &app.flat_ed, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        let r = app.api(method, &path, &app.home_rd, None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}");
    }
    let r = app
        .api(
            Method::POST,
            &format!("/api/share-links/{id}/revoke"),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["status"], "revoked");

    // Listed in the API description.
    let spec = app
        .request(
            Method::GET,
            "/api/openapi.json",
            None,
            None,
            [127, 0, 0, 1],
            None,
        )
        .await;
    for p in [
        "/api/share-links",
        "/api/share-links/{id}/revoke",
        "/api/share-links/{id}/views",
        "/api/settings/share-links",
        "/s/{secret}",
        "/s/{secret}/manual/{doc}/page/{page}",
    ] {
        assert!(spec.body["paths"].get(p).is_some(), "{p}");
    }
}

#[tokio::test]
async fn the_guest_sees_notes_essentials_and_official_links_only() {
    let app = app().await;
    app.switch(true).await;
    let (_, path) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    let r = app.guest(&path, [10, 0, 0, 1]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_guest_headers(&r, "overview");
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let t = &r.text;
    for shown in [
        "<h1>Dishwasher</h1>",
        "Shared with Anna",
        "SMV4HCX48E",
        "Kitchen",
        // Notes first, then the essential that points to its manual.
        "Use 2 tablets, not 1.",
        "Rinse aid refill",
        "Blue bottle under the sink.",
        // Official links with where they lead.
        "https://www.bosch-home.com/support/smv4",
        "Web page on bosch-home.com · the manufacturer's site",
        "https://www.youtube.com/watch?v=abc123",
        "Video on youtube.com · saved by the household",
        "https://www.bosch-home.com/manuals/smv4.pdf",
        "Download on bosch-home.com",
        "rel=\"noopener noreferrer nofollow\"",
        "Register here",
    ] {
        assert!(t.contains(shown), "{shown:?} missing:\n{t}");
    }
    assert!(t.find("Use 2 tablets").unwrap() < t.find("Official links").unwrap());
    assert_absent(
        t,
        &[
            "FD9901SERIALX",
            "Shopsellerco",
            "649",
            "Kaufpreis",
            "Turquoisecolour",
            "Warrantyproviderco",
            "2031",
            "499",
            "Pricenoteshop",
            "Receipttitleword",
            "Warrantytitleword",
            "Ovenmanualword",
            "Oven",
            "Flatboilermanualword",
            "Flatnoteword",
            "Flatessentialword",
            "Fuse box",
            // Another essential at the device's location is not the
            // device's business.
            "Kitchen water valve",
            "Under the sink",
            "Aifunctionword",
            "Aidescriptionword",
            "Aisummaryword",
            "hanna",
            "/manual/",
            "<script",
            "<form",
            "<h3>Manuals</h3>",
        ],
        "device link without files",
    );
    assert!(
        t.contains("[redacted]"),
        "the note with an amount is replaced"
    );
    // No manual page without the files.
    for p in [
        format!("{path}/manual/{}", app.manual),
        format!("{path}/manual/{}/page/1", app.manual),
        format!("{path}/manual/{}/file", app.manual),
    ] {
        assert_eq!(
            app.guest(&p, [10, 0, 0, 1]).await.status,
            StatusCode::NOT_FOUND,
            "{p}"
        );
    }

    // A location link: its devices (and sub-locations), its essentials.
    let (_, loc) = app
        .share(&app.home_ed, json!({"location_id": app.kitchen}))
        .await;
    let r = app.guest(&loc, [10, 0, 0, 1]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text.contains("Dishwasher") && r.text.contains("Kitchen water valve"));
    assert_absent(
        &r.text,
        &["Oven", "Fuse box", "Flat", "Rinse aid refill"],
        "location link",
    );
    // The house manual: every device and essential of the space, nothing
    // of the flat.
    let (_, house) = app.share(&app.admin, json!({"space_id": HOME})).await;
    let r = app.guest(&house, [10, 0, 0, 1]).await;
    assert_eq!(r.status, StatusCode::OK);
    for shown in [
        "House manual: Home",
        "Dishwasher",
        "Oven",
        "Fuse box",
        "Kitchen water valve",
        "Rinse aid refill",
    ] {
        assert!(r.text.contains(shown), "{shown}");
    }
    assert_absent(
        &r.text,
        &[
            "Flat boiler",
            "Flatnoteword",
            "Flatessentialword",
            "Receipttitleword",
        ],
        "house manual",
    );
}

#[tokio::test]
async fn manual_pages_only_when_included_and_only_of_the_shared_items() {
    let app = app().await;
    if !pdfium_or_skip("manual_pages_only_when_included") {
        return;
    }
    app.switch(true).await;
    let (_, path) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "include_files": true}),
        )
        .await;
    let ip = [10, 0, 0, 2];
    let r = app.guest(&path, ip).await;
    assert_eq!(r.status, StatusCode::OK);
    let manual_href = format!("{}/manual/{}", &path[3..], app.manual);
    assert!(
        r.text.contains(&format!("href=\"{manual_href}\"")),
        "{}",
        r.text
    );
    assert!(r.text.contains("Dishwasher manual") && r.text.contains("(3 pages)"));
    assert!(r.text.contains("Filter cleaning"), "pinned page listed");
    assert_absent(
        &r.text,
        &[
            "Receipttitleword",
            "Warrantytitleword",
            "Ovenmanualword",
            "Aisummaryword",
        ],
        "with files",
    );

    let r = app
        .guest(&format!("{path}/manual/{}", app.manual), ip)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_guest_headers(&r, "manual");
    assert!(r.text.contains(&format!("src=\"{}/page/1\"", app.manual)));
    assert!(r.text.contains(&format!("src=\"{}/page/3\"", app.manual)));
    assert!(r.text.contains("alt=\"Page 2 of Dishwasher manual\""));
    assert!(
        !r.text.contains("Download the PDF"),
        "no download unless chosen"
    );
    assert_absent(&r.text, &["Aisummaryword", "Aifunctionword"], "manual page");

    let img = app
        .guest(&format!("{path}/manual/{}/page/2", app.manual), ip)
        .await;
    assert_eq!(img.status, StatusCode::OK, "{}", img.text);
    assert_eq!(img.headers[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(&img.bytes[..3], &[0xFF, 0xD8, 0xFF]);
    assert_guest_headers(&img, "page image");
    let decoded = image::load_from_memory(&img.bytes).unwrap();
    assert!(decoded.width() <= 1000 && decoded.height() <= 1400);
    assert!(decoded.width() >= 900 || decoded.height() >= 1300);

    // Nothing outside the shared set, whatever the address says.
    let not_found = app.guest("/s/nope", [10, 9, 9, 9]).await;
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    let mut tricks = vec![
        format!("{path}/manual/{}/file", app.manual),
        format!("{path}/manual/{}/page/0", app.manual),
        format!("{path}/manual/{}/page/4", app.manual),
        format!("{path}/manual/{}/page/-1", app.manual),
        format!("{path}/manual/{}/page/1.0", app.manual),
        format!("{path}/manual/{}/page/abc", app.manual),
        format!("{path}/manual/x{}", app.manual),
        format!("{path}/manual/{}%2Fpage%2F1", app.manual),
        format!("{path}/manual/{}/page/1/..", app.manual),
        format!(
            "{path}/manual/{}/page/1/../../{}/page/1",
            app.manual, app.oven_manual
        ),
        format!("{path}/../../api/documents/{}/file", app.manual),
        format!("{path}%2Fmanual%2F{}", app.manual),
        format!("{path}/"),
        format!("{path}/manual"),
        "/s".to_owned(),
        "/s/".to_owned(),
        "/s/..%2F..%2Fapi%2Fdevices".to_owned(),
        format!("{path}x"),
        format!("/s/{}", &path[3..path.len() - 1]),
    ];
    for doc in [
        app.receipt,
        app.warranty,
        app.oven_manual,
        app.flat_manual,
        999_999,
    ] {
        tricks.push(format!("{path}/manual/{doc}"));
        tricks.push(format!("{path}/manual/{doc}/page/1"));
        tricks.push(format!("{path}/manual/{doc}/file"));
    }
    for (i, p) in tricks.iter().enumerate() {
        // A new address for each, so the guessing limit stays out of it.
        let r = app
            .guest(p, [10, 1, (i / 200) as u8, (i % 200) as u8 + 1])
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{p}: {}", r.text);
        assert_eq!(r.bytes, not_found.bytes, "{p}: same 404");
        assert_guest_headers(&r, p);
    }

    // With the download chosen: the PDF, as an attachment.
    let (_, dl) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "include_files": true, "allow_download": true}),
        )
        .await;
    let r = app.guest(&format!("{dl}/manual/{}", app.manual), ip).await;
    assert!(r.text.contains("Download the PDF"));
    let f = app
        .guest(&format!("{dl}/manual/{}/file", app.manual), ip)
        .await;
    assert_eq!(f.status, StatusCode::OK, "{}", f.text);
    assert_eq!(f.headers[header::CONTENT_TYPE], "application/pdf");
    assert!(f.bytes.starts_with(b"%PDF"));
    assert!(
        f.headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert_guest_headers(&f, "file");
    for doc in [app.receipt, app.warranty, app.oven_manual] {
        let r = app.guest(&format!("{dl}/manual/{doc}/file"), ip).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }

    // The house manual with files: the other device's manual too, never a
    // receipt or a warranty paper, nothing of the flat.
    let (_, house) = app
        .share(&app.admin, json!({"space_id": HOME, "include_files": true}))
        .await;
    for (doc, ok) in [
        (app.manual, true),
        (app.oven_manual, true),
        (app.receipt, false),
        (app.warranty, false),
        (app.flat_manual, false),
    ] {
        let r = app.guest(&format!("{house}/manual/{doc}/page/1"), ip).await;
        assert_eq!(r.status == StatusCode::OK, ok, "{doc}");
    }
    // A link of the flat does not reach Home's manuals.
    let (_, flat) = app
        .share(
            &app.flat_ed,
            json!({"device_id": app.flat_boiler, "include_files": true}),
        )
        .await;
    let r = app
        .guest(&format!("{flat}/manual/{}/page/1", app.flat_manual), ip)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app
        .guest(&format!("{flat}/manual/{}/page/1", app.manual), ip)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unknown_expired_revoked_and_switched_off_links_look_the_same() {
    let app = app().await;
    app.switch(true).await;
    let (id, path) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    let (expiring, expired_path) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    let ip = [10, 0, 0, 3];
    assert_eq!(app.guest(&path, ip).await.status, StatusCode::OK);
    assert_eq!(app.guest(&expired_path, ip).await.status, StatusCode::OK);
    let unknown = app
        .guest(
            "/s/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            [10, 0, 0, 4],
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_guest_headers(&unknown, "404");

    // Expired.
    {
        let conn = app.db.connect().unwrap();
        conn.execute(
            "UPDATE share_links SET expires_at = created_at + 1 WHERE id = ?1",
            [expiring],
        )
        .unwrap();
    }
    let expired = app.guest(&expired_path, [10, 0, 0, 5]).await;
    // Revoked: at once.
    app.api(
        Method::POST,
        &format!("/api/share-links/{id}/revoke"),
        &app.home_ed,
        None,
    )
    .await;
    let revoked = app.guest(&path, [10, 0, 0, 6]).await;
    // Switched off: even a good link.
    let (_, good) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    app.switch(false).await;
    let off = app.guest(&good, [10, 0, 0, 7]).await;
    let malformed = app.guest("/s/short", [10, 0, 0, 8]).await;
    for (r, what) in [
        (&expired, "expired"),
        (&revoked, "revoked"),
        (&off, "switched off"),
        (&malformed, "malformed"),
    ] {
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{what}");
        assert_eq!(r.bytes, unknown.bytes, "{what}");
        let mut a: Vec<_> = r
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut b: Vec<_> = unknown
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        a.sort_by(|x, y| x.0.as_str().cmp(y.0.as_str()));
        b.sort_by(|x, y| x.0.as_str().cmp(y.0.as_str()));
        assert_eq!(a, b, "{what}: same headers");
    }
    // On again: the good link works again; the revoked one never does.
    app.switch(true).await;
    assert_eq!(app.guest(&good, [10, 0, 0, 9]).await.status, StatusCode::OK);
    assert_eq!(
        app.guest(&path, [10, 0, 0, 9]).await.status,
        StatusCode::NOT_FOUND
    );

    // A device that moves to another space takes no link along.
    let r = app
        .api(
            Method::POST,
            &format!("/api/devices/{}/space", app.dishwasher),
            &app.admin,
            Some(json!({"space_id": app.flat})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    assert_eq!(
        app.guest(&good, [10, 0, 0, 9]).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.count("SELECT count(*) FROM share_links WHERE device_id IS NOT NULL"),
        0
    );
}

#[tokio::test]
async fn guessing_is_limited_per_address_and_only_the_hash_is_stored() {
    let app = app().await;
    app.switch(true).await;
    let (id, path) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    let secret = path.trim_start_matches("/s/").to_owned();
    let attacker = [192, 0, 2, 66];
    for i in 0..30 {
        let (guess, _) = manualhive_server::sharelinks::new_secret();
        let r = app.guest(&format!("/s/{guess}"), attacker).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "guess {i}");
    }
    // Used up: refused, even for a real link, until the window ends.
    let r = app.guest(&path, attacker).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    assert_guest_headers(&r, "429");
    // Other addresses are not affected.
    assert_eq!(
        app.guest(&path, [192, 0, 2, 67]).await.status,
        StatusCode::OK
    );

    // Only the SHA-256 of the secret is stored, nowhere the secret.
    let stored: String = {
        let conn = app.db.connect().unwrap();
        conn.query_row(
            "SELECT token_hash FROM share_links WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(stored, hash_token(&secret));
    {
        let conn = app.db.connect().unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
    }
    for entry in std::fs::read_dir(app.dir.path()).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            let bytes = std::fs::read(&p).unwrap();
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{}",
                p.display()
            );
        }
    }
}

#[tokio::test]
async fn views_are_logged_with_a_coarse_client_and_nothing_else_changes() {
    let app = app().await;
    app.switch(true).await;
    let (id, path) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "include_files": true}),
        )
        .await;
    let ledger = "SELECT count(*) FROM outbound_requests";
    let ai = "SELECT count(*) FROM ai_jobs";
    let jobs = "SELECT count(*) FROM jobs";
    let before = (app.count(ledger), app.count(ai), app.count(jobs));
    let changes_before = app.count("SELECT max(updated_at) FROM documents");

    let r = app.guest(&path, [10, 0, 0, 10]).await;
    assert_eq!(r.status, StatusCode::OK);
    // A HEAD request and page images are not views.
    let head = app
        .request(
            Method::HEAD,
            &path,
            None,
            None,
            [10, 0, 0, 10],
            Some(FIREFOX),
        )
        .await;
    assert_eq!(head.status, StatusCode::OK);
    if app.processed {
        let r = app
            .request(
                Method::GET,
                &format!("{path}/manual/{}", app.manual),
                None,
                None,
                [10, 0, 0, 10],
                Some("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1"),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        let r = app
            .guest(
                &format!("{path}/manual/{}/page/1", app.manual),
                [10, 0, 0, 10],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
    }
    let r = app
        .api(
            Method::GET,
            &format!("/api/share-links/{id}/views"),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let views = r.body["views"].as_array().unwrap();
    let expected = if app.processed { 2 } else { 1 };
    assert_eq!(views.len(), expected, "{}", r.text);
    assert_eq!(r.body["link"]["view_count"], expected);
    assert!(r.body["link"]["last_view_at"].as_i64().is_some());
    let last = views.last().unwrap();
    assert_eq!(last["what"], "overview");
    assert_eq!(last["browser"], "Firefox");
    assert_eq!(last["os"], "Linux");
    if app.processed {
        assert_eq!(views[0]["what"], "manual");
        assert_eq!(views[0]["browser"], "Safari");
        assert_eq!(views[0]["os"], "iOS");
    }
    // The log holds no address or user agent.
    let cols: Vec<String> = {
        let conn = app.db.connect().unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('share_link_views')")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(cols, ["id", "link_id", "at", "what", "browser", "os"]);
    // No AI, no outbound request, no job, no other change.
    assert_eq!((app.count(ledger), app.count(ai), app.count(jobs)), before);
    assert_eq!(
        app.count("SELECT max(updated_at) FROM documents"),
        changes_before
    );
}

// ------------------------------------------------ review minors ----

#[tokio::test]
async fn the_shown_address_comes_from_the_saved_base_url_or_a_trusted_proxy() {
    // Without a trusted proxy the client's Host and X-Forwarded-Host are
    // ignored (the `share` helper checks `url: null`).
    let app = app().await;
    app.switch(true).await;
    let mut body = json!({"device_id": app.dishwasher, "recipient": "Anna", "expires_in_days": 1});
    let r = app
        .api(
            Method::POST,
            "/api/share-links",
            &app.home_ed,
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.body["url"], Value::Null);
    // Saved public base URL: always that one.
    let r = app
        .api(
            Method::PUT,
            "/api/settings/public-url",
            &app.admin,
            Some(json!({"public_base_url": "https://manuals.example.org"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .api(
            Method::POST,
            "/api/share-links",
            &app.home_ed,
            Some(body.clone()),
        )
        .await;
    let secret = r.body["secret"].as_str().unwrap();
    assert_eq!(
        r.body["url"],
        format!("https://manuals.example.org/s/{secret}")
    );
    assert_eq!(r.body["public_base_url_set"], true);

    // Behind a trusted proxy (no saved address): the forwarded host.
    let app = app_with(|c| {
        c.trusted_proxies = vec![manualhive_core::config::IpNet::parse("10.9.0.0/16").unwrap()];
    })
    .await;
    app.switch(true).await;
    body["recipient"] = json!("Bo");
    let forwarded = |peer: [u8; 4]| {
        Request::builder()
            .method(Method::POST)
            .uri("/api/share-links")
            .header(header::HOST, "internal:8080")
            .header("x-forwarded-host", "house.example.net")
            .header("x-forwarded-proto", "https")
            .header(header::AUTHORIZATION, format!("Bearer {}", app.home_ed))
            .header(CSRF_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json")
            .extension(ConnectInfo(SocketAddr::from((peer, 4000))))
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    for (peer, trusted) in [([10, 9, 0, 1], true), ([192, 0, 2, 1], false)] {
        let res = app.router.clone().oneshot(forwarded(peer)).await.unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let v: Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        if trusted {
            let secret = v["secret"].as_str().unwrap();
            assert_eq!(v["url"], format!("https://house.example.net/s/{secret}"));
        } else {
            assert_eq!(v["url"], Value::Null, "untrusted peer: {v}");
        }
        assert_eq!(v["public_base_url_set"], false);
    }
}

#[tokio::test]
async fn other_methods_on_guest_addresses_get_the_same_404() {
    let app = app().await;
    app.switch(true).await;
    let (_, path) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    let (_, pass) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    let unknown = app
        .guest(&format!("/s/{}", "A".repeat(43)), [10, 3, 0, 1])
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    // Every header, name and value, is the unknown link's (no
    // `Allow` that would tell a routed address from an unrouted one).
    let header_set = |r: &Reply| -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = r
            .headers
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("?").to_owned()))
            .collect();
        v.sort();
        v
    };
    let expected = header_set(&unknown);
    assert!(!unknown.headers.contains_key(header::ALLOW));
    let mut n = 0u8;
    for p in [
        path.clone(),
        format!("{path}/manual/{}", app.manual),
        format!("{path}/manual/{}/page/1", app.manual),
        format!("{path}/manual/{}/file", app.manual),
        format!("{pass}/nameplate"),
        "/s/whatever".to_owned(),
    ] {
        for m in [
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::OPTIONS,
        ] {
            n += 1;
            // With and without a session and CSRF header: always the 404.
            for token in [None, Some(app.admin.as_str())] {
                let r = app
                    .request(m.clone(), &p, token, None, [10, 3, 1, n], Some(FIREFOX))
                    .await;
                assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {p}");
                assert_eq!(r.bytes, unknown.bytes, "{m} {p}: same body");
                assert_guest_headers(&r, &format!("{m} {p}"));
                assert_eq!(header_set(&r), expected, "{m} {p}: same headers");
            }
        }
    }
    // The links still work.
    assert_eq!(app.guest(&path, [10, 3, 2, 1]).await.status, StatusCode::OK);
}

/// A writer for the captured log.
#[derive(Clone, Default)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log of every test in this file. A process-wide subscriber, set once:
/// a scoped one (`set_default`) races with tracing's per-callsite interest
/// cache while the other tests run on other threads, and then misses events
/// (home_assistant.rs does the same).
fn captured_log() -> Captured {
    static LOG: std::sync::OnceLock<Captured> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let log = Captured::default();
        let writer = log.clone();
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        )
        .unwrap();
        log
    })
    .clone()
}

#[tokio::test(flavor = "current_thread")]
async fn the_request_log_never_holds_a_secret() {
    let log = captured_log();
    let app = app().await;
    app.switch(true).await;
    let (_, path) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician", "include_files": true}),
        )
        .await;
    let secret = path.trim_start_matches("/s/").to_owned();
    for p in [
        path.clone(),
        format!("{path}/nameplate"),
        format!("{path}/manual/{}", app.manual),
        format!("{path}/manual/999999/page/1"),
    ] {
        app.guest(&p, [10, 4, 0, 1]).await;
    }
    app.request(Method::POST, &path, None, None, [10, 4, 0, 1], None)
        .await;
    // The log holds every test of this file; none may log a link's secret.
    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(text.contains("/s/<redacted>"), "{text}");
    assert!(text.contains("/s/<redacted>/nameplate"), "{text}");
    assert!(!text.contains(&secret), "the secret was logged:\n{text}");
}

// --------------------------------------------- technician pass ----

/// A JPEG with an EXIF segment holding a GPS position marker.
fn jpeg_with_gps(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, _| {
        if x < w / 2 {
            image::Rgb([240, 240, 240])
        } else {
            image::Rgb([20, 20, 20])
        }
    });
    let mut plain = Vec::new();
    img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
        &mut plain, 90,
    ))
    .unwrap();
    // TIFF (big endian): IFD0 with GPSInfo -> IFD with GPSLatitudeRef 'N',
    // then a marker string.
    let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
    tiff.extend_from_slice(&[0, 1]);
    tiff.extend_from_slice(&[0x88, 0x25, 0, 4, 0, 0, 0, 1, 0, 0, 0, 26]);
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    tiff.extend_from_slice(&[0, 1]);
    tiff.extend_from_slice(&[0x00, 0x01, 0, 2, 0, 0, 0, 2, b'N', 0, 0, 0]);
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    tiff.extend_from_slice(b"GPSMARKERWORD");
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

impl App {
    /// Stores `bytes` and attaches them to `device` as its nameplate photo.
    fn nameplate(&self, device: i64, bytes: &[u8]) {
        use sha2::Digest;
        let sha: String = sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = manualhive_core::store::path_for(&self.state.config.store_dir(), &sha).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let conn = self.db.connect().unwrap();
        manualhive_db::warranty::add_attachment(
            &conn,
            &manualhive_db::warranty::NewAttachment {
                device_id: device,
                kind: manualhive_db::warranty::AttachmentKind::Nameplate,
                sha256: &sha,
                mime: "image/jpeg",
                filename: "plate.jpg",
                size: bytes.len() as i64,
                created_by: None,
            },
        )
        .unwrap();
    }

    /// A device-log entry.
    fn log(&self, device: i64, kind: &str, date: &str, text: &str, cost: Option<i64>, who: &str) {
        let conn = self.db.connect().unwrap();
        manualhive_db::warranty::create_log(
            &conn,
            device,
            &serde_json::from_value(json!({
                "kind": kind,
                "date": date,
                "description": text,
                "cost_cents": cost,
                "currency": cost.map(|_| "EUR"),
                "who": who,
            }))
            .unwrap(),
            None,
        )
        .unwrap();
    }

    /// Writes the technician-pass fixtures: photos and logs of the
    /// dishwasher and the oven.
    fn workshop(&self) {
        self.nameplate(self.dishwasher, &jpeg_with_gps(64, 32));
        self.nameplate(self.oven, &jpeg_with_gps(32, 32));
        self.log(
            self.dishwasher,
            "fault",
            "2026-11-02",
            "E24 <b>after</b> the power cut",
            None,
            "hanna",
        );
        self.log(
            self.dishwasher,
            "repair",
            "2026-11-20",
            "Pump replaced, paid 120 EUR",
            Some(12_000),
            "Repairshopname",
        );
        self.log(
            self.dishwasher,
            "maintenance",
            "2026-12-01",
            "Filter cleaned",
            Some(4_200),
            "Familymembername",
        );
        self.log(self.oven, "fault", "2026-10-10", "Ovenfaultword", None, "x");
    }
}

#[tokio::test]
async fn technician_passes_are_made_for_one_device_by_its_editors() {
    let app = app().await;
    app.switch(true).await;
    let post = |token: &str, body: Value| {
        let token = token.to_owned();
        let app = &app;
        async move {
            app.api(Method::POST, "/api/share-links", &token, Some(body))
                .await
        }
    };
    let pass = |extra: Value| {
        let mut b = json!({"device_id": app.dishwasher, "kind": "technician",
                           "recipient": "Bosch service", "expires_in_days": 7});
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    // Who: admins and the editors of the device's space only.
    assert_eq!(
        post(&app.home_rd, pass(json!({}))).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&app.flat_ed, pass(json!({}))).await.status,
        StatusCode::NOT_FOUND
    );
    // One device, 1 to 14 days, a bounded note; a note only on a pass.
    for (bad, what) in [
        (
            pass(json!({"device_id": null, "location_id": app.kitchen})),
            "location",
        ),
        (pass(json!({"device_id": null, "space_id": HOME})), "space"),
        (pass(json!({"expires_in_days": 15})), "15 days"),
        (pass(json!({"expires_in_days": 0})), "0 days"),
        (pass(json!({"note": "x".repeat(1001)})), "long note"),
        (pass(json!({"note": "bell \u{7}"})), "control character"),
        (
            pass(json!({"kind": "share", "note": "hello"})),
            "note on a share link",
        ),
        (
            pass(json!({"allow_download": true})),
            "download without files",
        ),
    ] {
        let r = post(&app.home_ed, bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{what}: {}", r.text);
    }
    let r = post(&app.home_ed, pass(json!({"kind": "plumber"}))).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "unknown kind");
    let r = post(
        &app.home_ed,
        pass(json!({"note": "Fault after the power cut"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.body["link"]["kind"], "technician");
    assert_eq!(r.body["link"]["note"], "Fault after the power cut");
    assert_eq!(r.body["link"]["scope"], "device");
    let day = 86_400_000;
    let l = &r.body["link"];
    assert_eq!(
        l["expires_at"].as_i64().unwrap() - l["created_at"].as_i64().unwrap(),
        7 * day
    );
    let r = post(&app.admin, pass(json!({"expires_in_days": 14}))).await;
    assert_eq!(r.status, StatusCode::CREATED);
    // Listed on the device with its kind; the list tells the limits.
    let r = app
        .api(
            Method::GET,
            &format!("/api/share-links?device={}", app.dishwasher),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.body["technician_max_days"], 14);
    assert_eq!(r.body["max_note_chars"], 1000);
    let links = r.body["links"].as_array().unwrap();
    assert_eq!(links.len(), 2);
    assert!(links.iter().all(|l| l["kind"] == "technician"));
    // Switched off: no new pass either.
    app.switch(false).await;
    assert_eq!(
        post(&app.admin, pass(json!({}))).await.status,
        StatusCode::FORBIDDEN
    );
}

/// A PNG that declares a `w` × `h` canvas and holds no pixel data: its
/// header reads fine, decoding it fails.
fn png_header_only(w: u32, h: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IEND", &[]);
    out
}

#[tokio::test]
async fn technician_passes_scrub_people_and_refuse_oversized_photos() {
    let app = app().await;
    app.switch(true).await;
    // Fault history naming the seller and household members.
    app.log(
        app.dishwasher,
        "fault",
        "2026-11-03",
        "Bought at SHOPSELLERCO, door seal",
        None,
        "x",
    );
    app.log(
        app.dishwasher,
        "fault",
        "2026-11-04",
        "Hanna saw E15 again",
        None,
        "x",
    );
    app.log(
        app.dishwasher,
        "fault",
        "2026-11-05",
        "rita: pump noisy",
        None,
        "x",
    );
    app.log(
        app.dishwasher,
        "fault",
        "2026-11-06",
        "Hannah's door hinge loose",
        None,
        "x",
    );
    let (_, pass) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    let ip = [10, 5, 9, 1];
    let r = app.guest(&pass, ip).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_absent(
        &r.text,
        &["SHOPSELLERCO", "Hanna saw", "rita:", "pump noisy"],
        "people",
    );
    assert!(
        r.text.contains("Hannah&#39;s door hinge loose")
            || r.text.contains("Hannah's door hinge loose"),
        "{}",
        r.text
    );
    assert_eq!(r.text.matches("[redacted]").count(), 3, "{}", r.text);
    // No photo at all yet.
    assert!(!r.text.contains("<img"));

    // A device photo stands in, captioned as what it is.
    let photo = jpeg_with_gps(40, 20);
    {
        use sha2::Digest;
        let sha: String = sha2::Sha256::digest(&photo)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = manualhive_core::store::path_for(&app.state.config.store_dir(), &sha).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &photo).unwrap();
        app.db
            .connect()
            .unwrap()
            .execute(
                "UPDATE devices SET photo_sha256 = ?1, photo_mime = 'image/jpeg' WHERE id = ?2",
                (&sha, app.dishwasher),
            )
            .unwrap();
    }
    let r = app.guest(&pass, ip).await;
    assert!(
        r.text.contains("<figcaption>Device photo</figcaption>"),
        "{}",
        r.text
    );
    assert!(r.text.contains("alt=\"Device photo of Dishwasher\""));
    assert!(!r.text.contains("Nameplate photo"));
    let img = app.guest(&format!("{pass}/nameplate"), ip).await;
    assert_eq!(img.status, StatusCode::OK);

    // A stored nameplate photo larger than any upload (e.g. restored from
    // another installation): judged by its header alone, never decoded.
    // Decoding this one would fail (422); refused up front it is the 404,
    // and the page shows no image at all.
    let not_found = app
        .guest(&format!("/s/{}", "B".repeat(43)), [10, 5, 9, 2])
        .await;
    app.nameplate(app.dishwasher, &png_header_only(8900, 8900));
    let r = app.guest(&pass, ip).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.text.contains("<img"), "{}", r.text);
    let img = app.guest(&format!("{pass}/nameplate"), ip).await;
    assert_eq!(img.status, StatusCode::NOT_FOUND);
    assert_eq!(img.bytes, not_found.bytes);
}

/// The device name and the location label are
/// shown, with household names taken out ("Ben's room" → "[redacted]'s
/// room"); the rest of the label stays readable.
#[tokio::test]
async fn technician_passes_take_household_names_out_of_device_and_location() {
    let app = app().await;
    app.switch(true).await;
    {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::create(&conn, "bmueller", Some("Ben Müller"), "x", Role::Editor)
            .unwrap();
        let room = locations::create(&conn, HOME, None, "Ben's room")
            .unwrap()
            .id;
        conn.execute(
            "UPDATE devices SET location_id = ?1, name = 'Dishwasher of the Müller family'
             WHERE id = ?2",
            (room, app.dishwasher),
        )
        .unwrap();
    }
    let (_, pass) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    let r = app.guest(&pass, [10, 5, 9, 7]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_absent(&r.text, &["Ben", "Müller", "bmueller"], "household names");
    assert!(
        r.text.contains("<dd>[redacted]&#39;s room</dd>")
            || r.text.contains("<dd>[redacted]'s room</dd>"),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains("<h1>Dishwasher of the [redacted] family</h1>"),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains("<title>Dishwasher of the [redacted] family"),
        "{}",
        r.text
    );
}

#[tokio::test]
async fn a_technician_pass_shows_its_device_with_serial_photo_and_fault_history() {
    let app = app().await;
    app.workshop();
    app.switch(true).await;
    let (id, pass) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician",
                   "note": "The fault started after the power cut.\n<script>alert(1)</script>"}),
        )
        .await;
    let ip = [10, 5, 0, 1];
    let r = app.guest(&pass, ip).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_guest_headers(&r, "technician pass");
    let t = &r.text;
    for shown in [
        "<h1>Dishwasher</h1>",
        "Technician pass for Anna",
        "Note from the household",
        "The fault started after the power cut.",
        "&lt;script&gt;alert(1)&lt;/script&gt;",
        "<dt>Brand</dt><dd>Bosch</dd>",
        "<dt>Model</dt><dd>SMV4HCX48E</dd>",
        "<dt>Serial number</dt><dd>FD9901SERIALX</dd>",
        "Kitchen",
        "Nameplate photo of Dishwasher",
        "/nameplate\"",
        "Fault history",
        "2026-11-02",
        "E24 &lt;b&gt;after&lt;/b&gt; the power cut",
        "Repair",
        "Filter cleaned",
        "[redacted]",
        "https://www.bosch-home.com/support/smv4",
        "Download on bosch-home.com",
    ] {
        assert!(t.contains(shown), "{shown:?} missing:\n{t}");
    }
    // Newest first.
    assert!(t.find("Filter cleaned").unwrap() < t.find("2026-11-02").unwrap());
    assert_absent(
        t,
        &[
            // Prices, people, warranty, receipts.
            "120 EUR",
            "Repairshopname",
            "Familymembername",
            "hanna",
            "42.00",
            "Shopsellerco",
            "649",
            "Kaufpreis",
            "Warrantyproviderco",
            "2031",
            "Receipttitleword",
            "Warrantytitleword",
            // Not on a pass: house essentials and household notes.
            "Rinse aid refill",
            "Kitchen water valve",
            "Use 2 tablets",
            // Another device.
            "Oven",
            "OVENSERIAL77",
            "Ovenfaultword",
            "Ovenmanualword",
            "Flat",
            "<script",
            "/manual/",
        ],
        "technician pass",
    );

    // The nameplate photo: a fresh JPEG without EXIF or GPS.
    let img = app.guest(&format!("{pass}/nameplate"), ip).await;
    assert_eq!(img.status, StatusCode::OK, "{}", img.text);
    assert_eq!(img.headers[header::CONTENT_TYPE], "image/jpeg");
    assert_guest_headers(&img, "nameplate");
    assert!(!img.bytes.windows(4).any(|w| w == b"Exif"), "EXIF kept");
    assert!(!img.bytes.windows(13).any(|w| w == b"GPSMARKERWORD"));
    let decoded = image::load_from_memory(&img.bytes).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (64, 32),
        "the dishwasher's photo"
    );
    // Not a view (only the page is).
    let r = app
        .api(
            Method::GET,
            &format!("/api/share-links/{id}/views"),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.body["views"].as_array().unwrap().len(), 1);

    // Pinned pages and manuals only with the files.
    if app.processed {
        let (_, with) = app
            .share(
                &app.home_ed,
                json!({"device_id": app.dishwasher, "kind": "technician", "include_files": true}),
            )
            .await;
        let r = app.guest(&with, ip).await;
        assert!(r.text.contains("Important pages") && r.text.contains("Filter cleaning"));
        assert!(
            r.text
                .contains(&format!("/manual/{}?from=1#page-2", app.manual))
        );
        assert!(r.text.contains("Dishwasher manual"));
        for (doc, ok) in [
            (app.manual, true),
            (app.oven_manual, false),
            (app.receipt, false),
            (app.warranty, false),
            (app.flat_manual, false),
        ] {
            let r = app.guest(&format!("{with}/manual/{doc}/page/1"), ip).await;
            assert_eq!(r.status == StatusCode::OK, ok, "{doc}");
        }
        // Without files: the pinned page is named, not linked.
        assert!(t.contains("Filter cleaning"));
    }
}

#[tokio::test]
async fn serial_and_photo_appear_only_on_a_technician_pass_and_only_for_its_device() {
    let app = app().await;
    app.workshop();
    app.switch(true).await;
    let ip = [10, 6, 0, 1];
    // Every ordinary link that includes the dishwasher, with and without
    // the files.
    let mut ordinary = Vec::new();
    for files in [false, true] {
        for body in [
            json!({"device_id": app.dishwasher}),
            json!({"location_id": app.kitchen}),
            json!({"space_id": HOME}),
        ] {
            let mut body = body;
            body["include_files"] = json!(files);
            ordinary.push(app.share(&app.admin, body).await.1);
        }
    }
    let not_found = app.guest("/s/nope", [10, 6, 9, 9]).await;
    for (i, path) in ordinary.iter().enumerate() {
        let r = app.guest(path, ip).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.text.contains("Dishwasher"));
        assert_absent(
            &r.text,
            &[
                "FD9901SERIALX",
                "OVENSERIAL77",
                "Serial number",
                "nameplate",
                "Nameplate",
                "Fault history",
                "E24",
                "Ovenfaultword",
                "Filter cleaned",
            ],
            path,
        );
        let photo = app
            .guest(&format!("{path}/nameplate"), [10, 6, 1, i as u8 + 1])
            .await;
        assert_eq!(photo.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(photo.bytes, not_found.bytes);
    }

    // The oven's pass shows the oven, never the dishwasher.
    let (_, oven) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.oven, "kind": "technician", "include_files": true}),
        )
        .await;
    let r = app.guest(&oven, ip).await;
    assert!(r.text.contains("OVENSERIAL77") && r.text.contains("Ovenfaultword"));
    assert_absent(
        &r.text,
        &[
            "FD9901SERIALX",
            "Dishwasher",
            "E24",
            "SMV4HCX48E",
            "Filter cleaned",
        ],
        "oven pass",
    );
    let img = app.guest(&format!("{oven}/nameplate"), ip).await;
    let decoded = image::load_from_memory(&img.bytes).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (32, 32),
        "the oven's photo"
    );
    if app.processed {
        let r = app
            .guest(&format!("{oven}/manual/{}/page/1", app.manual), ip)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }

    // A device without a photo: no image, the 404 at its address.
    let (_, boiler) = app
        .share(
            &app.flat_ed,
            json!({"device_id": app.flat_boiler, "kind": "technician"}),
        )
        .await;
    let r = app.guest(&boiler, ip).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.text.contains("Nameplate photo"));
    assert!(r.text.contains("Nothing is recorded in the device log."));
    assert_absent(
        &r.text,
        &["FD9901SERIALX", "OVENSERIAL77", "Dishwasher", "Oven"],
        "flat",
    );
    let r = app
        .guest(&format!("{boiler}/nameplate"), [10, 6, 2, 1])
        .await;
    assert_eq!(r.bytes, not_found.bytes);
}

#[tokio::test]
async fn expired_revoked_and_moved_passes_look_like_any_unknown_link() {
    let app = app().await;
    app.workshop();
    app.switch(true).await;
    let (expiring, a) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    let (revoking, b) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    let (_, c) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    for p in [&a, &b, &c] {
        assert_eq!(
            app.guest(&format!("{p}/nameplate"), [10, 7, 0, 1])
                .await
                .status,
            StatusCode::OK
        );
    }
    {
        let conn = app.db.connect().unwrap();
        conn.execute(
            "UPDATE share_links SET expires_at = created_at + 1 WHERE id = ?1",
            [expiring],
        )
        .unwrap();
    }
    app.api(
        Method::POST,
        &format!("/api/share-links/{revoking}/revoke"),
        &app.home_ed,
        None,
    )
    .await;
    let unknown = app
        .guest(&format!("/s/{}", "B".repeat(43)), [10, 7, 1, 1])
        .await;
    let mut n = 1;
    for p in [&a, &b] {
        for sub in ["", "/nameplate"] {
            n += 1;
            let r = app.guest(&format!("{p}{sub}"), [10, 7, 1, n]).await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{p}{sub}");
            assert_eq!(r.bytes, unknown.bytes);
            assert_guest_headers(&r, "gone pass");
        }
    }
    // Switched off, then the device moves to the flat: the pass goes.
    app.switch(false).await;
    assert_eq!(app.guest(&c, [10, 7, 2, 1]).await.bytes, unknown.bytes);
    app.switch(true).await;
    assert_eq!(app.guest(&c, [10, 7, 2, 2]).await.status, StatusCode::OK);
    let r = app
        .api(
            Method::POST,
            &format!("/api/devices/{}/space", app.dishwasher),
            &app.admin,
            Some(json!({"space_id": app.flat})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    assert_eq!(app.guest(&c, [10, 7, 2, 3]).await.bytes, unknown.bytes);
    assert_eq!(
        app.guest(&format!("{c}/nameplate"), [10, 7, 2, 4])
            .await
            .bytes,
        unknown.bytes
    );
}

/// A backup may be older than a revocation, and a
/// restored copy may run next to the original. A restore revokes every
/// share link and technician pass in it (rows and view logs stay), keeps
/// an audit record and shows admins what it revoked; switching links off
/// and on again does not revive them. The original is not touched.
#[tokio::test]
async fn a_restore_revokes_every_link_of_the_backup() {
    use manualhive_server::ownership::backup;
    let mut app = app().await;
    app.switch(true).await;
    let (later_revoked, revoked_after_backup) = app
        .share(&app.home_ed, json!({"device_id": app.dishwasher}))
        .await;
    let (_, still_active) = app
        .share(&app.home_ed, json!({"location_id": app.kitchen}))
        .await;
    let (_, pass) = app
        .share(
            &app.home_ed,
            json!({"device_id": app.dishwasher, "kind": "technician"}),
        )
        .await;
    let all = [&revoked_after_backup, &still_active, &pass];
    for path in all {
        assert_eq!(app.guest(path, [10, 6, 0, 1]).await.status, StatusCode::OK);
    }

    let tmp = tempfile::tempdir().unwrap();
    let zip = tmp.path().join("backup.zip");
    backup::create(app.dir.path(), &zip).unwrap();
    // Revoked after the backup was taken.
    let r = app
        .api(
            Method::POST,
            &format!("/api/share-links/{later_revoked}/revoke"),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        app.guest(&revoked_after_backup, [10, 6, 0, 2]).await.status,
        StatusCode::NOT_FOUND
    );

    let target = tmp.path().join("restored");
    let report = backup::restore(&zip, &target).unwrap();
    let revoked = &report.revoked_links;
    assert_eq!(
        (
            revoked.share_links,
            revoked.technician_passes,
            revoked.expired
        ),
        (2, 1, 0)
    );
    assert!(!revoked.reported);
    // The original keeps its own state.
    assert_eq!(
        app.guest(&still_active, [10, 6, 0, 3]).await.status,
        StatusCode::OK
    );
    let unknown = app
        .guest(&format!("/s/{}", "C".repeat(43)), [10, 6, 0, 4])
        .await;

    // The restored copy serves none of them.
    let db = Database::open_in_dir(&target).unwrap();
    let state = AppState::new(
        Config {
            data_dir: target.clone(),
            ..Config::default()
        },
        db.clone(),
    )
    .unwrap();
    app.router = router(state.clone());
    app.state = state;
    app.db = db;
    for (i, path) in all.into_iter().enumerate() {
        let r = app.guest(path, [10, 6, 1, i as u8]).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(r.bytes, unknown.bytes, "{path}: the one guest 404");
    }
    // Rows stay for the log, all revoked.
    assert_eq!(app.count("SELECT count(*) FROM share_links"), 3);
    assert_eq!(
        app.count("SELECT count(*) FROM share_links WHERE revoked_at IS NULL"),
        0
    );
    assert!(app.count("SELECT count(*) FROM share_link_views") >= 3);
    // The admin sees what the restore did, next to the switch.
    let r = app
        .api(Method::GET, "/api/settings/share-links", &app.admin, None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["enabled"], true);
    assert_eq!(r.body["last_restore"]["share_links"], 2, "{}", r.text);
    assert_eq!(r.body["last_restore"]["technician_passes"], 1);
    assert!(
        r.body["last_restore"].get("reported").is_none(),
        "internal field: {}",
        r.text
    );
    // Only admins dismiss the notice; the audit record stays.
    let r = app
        .api(
            Method::DELETE,
            "/api/settings/share-links/last-restore",
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let r = app
        .api(
            Method::DELETE,
            "/api/settings/share-links/last-restore",
            &app.admin,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let r = app
        .api(Method::GET, "/api/settings/share-links", &app.admin, None)
        .await;
    assert_eq!(r.body["last_restore"], Value::Null, "{}", r.text);
    // Off and on again revives nothing.
    app.switch(false).await;
    app.switch(true).await;
    for (i, path) in all.into_iter().enumerate() {
        let r = app.guest(path, [10, 6, 2, i as u8]).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
    }
    // The audit record is logged once at the next server start, then kept.
    let conn = app.db.connect().unwrap();
    let fresh = manualhive_server::sharelinks::take_restore_revocations(&conn).unwrap();
    assert_eq!(fresh.len(), 1);
    assert!(
        manualhive_server::sharelinks::take_restore_revocations(&conn)
            .unwrap()
            .is_empty()
    );
    let kept = manualhive_server::sharelinks::restore_revocations(&conn).unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].reported);
    assert!(kept[0].dismissed);
    drop(conn);

    // A restore that revokes nothing (a backup without live links, like
    // the demo's restore at every boot) records nothing.
    let zip2 = tmp.path().join("again.zip");
    backup::create(&target, &zip2).unwrap();
    let again = tmp.path().join("again");
    let report = backup::restore(&zip2, &again).unwrap();
    assert!(!report.revoked_links.revoked_any());
    let db = Database::open_in_dir(&again).unwrap();
    let conn = db.connect().unwrap();
    assert_eq!(
        manualhive_server::sharelinks::restore_revocations(&conn)
            .unwrap()
            .len(),
        1,
        "only the earlier record, copied with the backup"
    );
    assert!(
        manualhive_server::sharelinks::take_restore_revocations(&conn)
            .unwrap()
            .is_empty(),
        "no new startup warning"
    );
    assert_eq!(
        manualhive_server::sharelinks::last_restore_notice(&conn).unwrap(),
        None,
        "no new notice"
    );
}
