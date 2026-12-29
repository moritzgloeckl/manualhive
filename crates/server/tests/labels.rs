//! QR sticker labels against the real router and SQLite file: label
//! CRUD and roles, re-pointing, `/go/<code>` redirects (relative, so they
//! work under an Ingress prefix), the public base URL setting, and the
//! sticker PDF, which is opened with PDFium, checked for the code text and
//! scanned with rqrr. The PDF test skips without PDFium unless
//! MANUALHIVE_REQUIRE_PDFIUM=1 (CI).

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, devices, pins};
use manualhive_ingest::pdf;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::router;
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    db: Database,
    _dir: tempfile::TempDir,
    reader: String,
    editor: String,
    admin: String,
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
    fn location(&self) -> &str {
        self.headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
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
    let state = manualhive_server::AppState::new(config, db.clone()).unwrap();
    App {
        router: router(state),
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        admin: token(&db, "ad", Role::Admin),
        db,
        _dir: dir,
    }
}

impl App {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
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
        self.call(Method::GET, path, Some(&self.reader), None, &[])
            .await
    }

    async fn edit(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        self.call(method, path, Some(&self.editor), body, &[]).await
    }

    /// A device with a linked 3-page document and a pinned page 2.
    fn library(&self) -> (i64, i64, i64) {
        self.library_of("Dishwasher", 'd')
    }

    /// Like [`library`](Self::library) with a device name and a distinct
    /// document hash character.
    fn library_of(&self, name: &str, sha: char) -> (i64, i64, i64) {
        let conn = self.db.connect().unwrap();
        let dev = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &devices::DeviceInput {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: sha.to_string().repeat(64),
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
        let pin = pins::create(
            &conn,
            dev.id,
            &pins::PinInput {
                document_id: doc.id,
                page_no: 2,
                title: "Error codes".into(),
            },
            None,
        )
        .unwrap();
        (dev.id, doc.id, pin.id)
    }
}

#[tokio::test]
async fn labels_resolve_and_repoint() {
    let app = app();
    let (dev, doc, pin) = app.library();

    // Readers may not create; editors may.
    let r = app
        .call(
            Method::POST,
            "/api/labels",
            Some(&app.reader),
            Some(json!({ "device_id": dev })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .edit(
            Method::POST,
            "/api/labels",
            Some(json!({ "device_id": dev })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
    let device_label = r.json();
    let code = device_label["id"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 4);
    assert!(!code.contains(['I', 'L', 'O', 'U']));
    assert_eq!(device_label["target"], "device");
    assert_eq!(device_label["device_name"], "Dishwasher");

    let r = app
        .edit(Method::POST, "/api/labels", Some(json!({ "pin_id": pin })))
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let page_label = r.json();
    assert_eq!(page_label["target"], "page");
    assert_eq!(page_label["document_id"], doc);
    assert_eq!(page_label["page_no"], 2);
    assert_eq!(page_label["pin_title"], "Error codes");
    let page_code = page_label["id"].as_str().unwrap().to_owned();
    assert_ne!(code, page_code);

    // /go needs no sign-in; it redirects (relative, uncached) into the app.
    let r = app
        .call(Method::GET, &format!("/go/{code}"), None, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), format!("../device/{dev}"));
    assert_eq!(r.headers[header::CACHE_CONTROL], "no-store");
    // Any spelling of the code works; a trailing slash goes one more level up.
    let lower = code.to_lowercase();
    let r = app
        .call(Method::GET, &format!("/go/{lower}/"), None, None, &[])
        .await;
    assert_eq!(r.location(), format!("../../device/{dev}"));
    let r = app
        .call(Method::GET, &format!("/go/{page_code}"), None, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), format!("../view/{doc}#page=2"));
    // Unknown and malformed codes go to the landing page.
    let r = app.call(Method::GET, "/go/ZZZZZZ", None, None, &[]).await;
    assert_eq!(r.location(), "../label/ZZZZZZ");
    let r = app
        .call(Method::GET, "/go/%3Cscript%3E", None, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "../label/script");

    // Re-point the device label at the pinned page: /go follows.
    let r = app
        .edit(
            Method::PUT,
            &format!("/api/labels/{lower}"),
            Some(json!({ "pin_id": pin, "caption": "Dishwasher errors" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json()["caption"], "Dishwasher errors");
    let r = app
        .call(Method::GET, &format!("/go/{code}"), None, None, &[])
        .await;
    assert_eq!(r.location(), format!("../view/{doc}#page=2"));

    // Listing (all, per device) and lookup.
    assert_eq!(
        app.get("/api/labels")
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mine = app.get(&format!("/api/labels?device={dev}")).await.json();
    assert_eq!(mine.as_array().unwrap().len(), 2);
    assert_eq!(
        app.get(&format!("/api/labels/{code}")).await.json()["target"],
        "page"
    );
    assert_eq!(
        app.get("/api/labels/ZZZZ").await.status,
        StatusCode::NOT_FOUND
    );

    // Unassign, then the landing page.
    let r = app
        .edit(Method::PUT, &format!("/api/labels/{code}"), Some(json!({})))
        .await;
    assert_eq!(r.json()["target"], Value::Null);
    let r = app
        .call(Method::GET, &format!("/go/{code}"), None, None, &[])
        .await;
    assert_eq!(r.location(), format!("../label/{code}"));
    // Both targets at once, unknown targets, and changing the code are refused.
    for body in [
        json!({ "device_id": dev, "pin_id": pin }),
        json!({ "id": "ABCD" }),
    ] {
        let r = app
            .edit(Method::PUT, &format!("/api/labels/{code}"), Some(body))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let r = app
        .edit(
            Method::PUT,
            &format!("/api/labels/{code}"),
            Some(json!({ "device_id": 9999 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A printed code whose label was deleted can be claimed again.
    let r = app
        .edit(Method::DELETE, &format!("/api/labels/{code}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = app
        .edit(
            Method::POST,
            "/api/labels",
            Some(json!({ "id": lower, "device_id": dev })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.json()["id"], code);
    let r = app
        .edit(Method::POST, "/api/labels", Some(json!({ "id": code })))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
}

impl App {
    /// A new label on a pinned page; returns its code.
    async fn page_label(&self, pin: i64) -> String {
        let r = self
            .edit(Method::POST, "/api/labels", Some(json!({ "pin_id": pin })))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
        assert_eq!(r.json()["target"], "page");
        r.json()["id"].as_str().unwrap().to_owned()
    }

    async fn pin(&self, dev: i64, doc: i64, page: i64) -> i64 {
        let r = self
            .edit(
                Method::POST,
                &format!("/api/devices/{dev}/pins"),
                Some(json!({ "document_id": doc, "page_no": page, "title": "Filter" })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json());
        r.json()["id"].as_i64().unwrap()
    }

    async fn go(&self, code: &str) -> String {
        let r = self
            .call(Method::GET, &format!("/go/{code}"), None, None, &[])
            .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        r.location().to_owned()
    }

    async fn assert_on_device(&self, code: &str, dev: i64) {
        let l = self.get(&format!("/api/labels/{code}")).await.json();
        assert_eq!(l["target"], "device", "{l}");
        assert_eq!(
            (l["device_id"].as_i64(), &l["pin_id"]),
            (Some(dev), &Value::Null)
        );
        assert_eq!(self.go(code).await, format!("../device/{dev}"));
    }
}

/// A sticker never becomes a dead end. A label on a pinned page falls
/// back to the pin's device when the pin goes, whichever way it goes; only
/// deleting the device unassigns it.
#[tokio::test]
async fn page_labels_fall_back_to_the_device() {
    let app = app();
    let (dev, doc, pin) = app.library();

    // The pin is deleted.
    let a = app.page_label(pin).await;
    assert_eq!(app.go(&a).await, format!("../view/{doc}#page=2"));
    let r = app
        .edit(Method::DELETE, &format!("/api/pins/{pin}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    app.assert_on_device(&a, dev).await;

    // The document is unlinked from the device (its pins there go with it).
    let pin = app.pin(dev, doc, 3).await;
    let b = app.page_label(pin).await;
    let r = app
        .edit(
            Method::DELETE,
            &format!("/api/devices/{dev}/documents/{doc}"),
            None,
        )
        .await;
    assert!(r.status.is_success(), "{}", r.status);
    let pins = app.get(&format!("/api/devices/{dev}/pins")).await.json();
    assert!(pins.as_array().is_some_and(Vec::is_empty), "{pins} {pin}");
    app.assert_on_device(&b, dev).await;

    // The document is deleted.
    let (oven, oven_doc, oven_pin) = app.library_of("Oven", 'e');
    let c = app.page_label(oven_pin).await;
    let r = app
        .edit(Method::DELETE, &format!("/api/documents/{oven_doc}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    app.assert_on_device(&c, oven).await;
    let caption = app.get(&format!("/api/labels/{c}")).await.json();
    assert_eq!(caption["device_name"], "Oven");

    // The device is deleted: its labels (also those that were on its pins)
    // are unassigned and /go shows the landing page.
    let (dryer, _, dryer_pin) = app.library_of("Dryer", 'f');
    let d = app.page_label(dryer_pin).await;
    for (device, codes) in [(dryer, vec![&d]), (dev, vec![&a, &b])] {
        let r = app
            .edit(Method::DELETE, &format!("/api/devices/{device}"), None)
            .await;
        assert!(r.status.is_success(), "{}", r.status);
        for code in codes {
            let l = app.get(&format!("/api/labels/{code}")).await.json();
            assert_eq!(l["target"], Value::Null, "{l}");
            assert_eq!(l["device_id"], Value::Null);
            assert_eq!(app.go(code).await, format!("../label/{code}"));
        }
    }
    app.assert_on_device(&c, oven).await;
}

#[tokio::test]
async fn public_base_url_setting() {
    let app = app();
    let get = |token: String, headers: Vec<(&'static str, &'static str)>| {
        let app = &app;
        async move {
            app.call(
                Method::GET,
                "/api/settings/public-url",
                Some(&token),
                None,
                &headers,
            )
            .await
        }
    };
    assert_eq!(
        get(app.reader.clone(), vec![]).await.status,
        StatusCode::FORBIDDEN
    );
    let r = get(app.editor.clone(), vec![("host", "nas.local:8080")]).await;
    assert_eq!(
        r.json(),
        json!({ "public_base_url": null, "suggested": "http://nas.local:8080", "ingress": false })
    );
    let r = get(
        app.editor.clone(),
        vec![
            ("host", "ha.local:8123"),
            ("x-ingress-path", "/api/hassio_ingress/abc"),
        ],
    )
    .await;
    assert_eq!(r.json()["ingress"], true);
    assert_eq!(r.json()["suggested"], Value::Null);

    // Only admins save it; it is normalized and validated.
    let put = |token: String, v: Value| {
        let app = &app;
        async move {
            app.call(
                Method::PUT,
                "/api/settings/public-url",
                Some(&token),
                Some(json!({ "public_base_url": v })),
                &[],
            )
            .await
        }
    };
    assert_eq!(
        put(app.editor.clone(), json!("https://m.example.com"))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let r = put(app.admin.clone(), json!("https://M.example.com/manuals/")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    assert_eq!(r.json()["public_base_url"], "https://m.example.com/manuals");
    for ingress in [
        "http://ha.local:8123/api/hassio_ingress/xyz",
        "http://ha:8123/api/hassio_ingress",
        "http://ha:8123/api/hassio_ingress/",
        "http://ha:8123/proxy/api/HASSIO_INGRESS/abc",
    ] {
        let r = put(app.admin.clone(), json!(ingress)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{ingress}");
        assert!(r.json()["message"].as_str().unwrap().contains("Ingress"));
    }
    // Only the path segment counts, not a look-alike name.
    let r = put(
        app.admin.clone(),
        json!("http://ha:8123/api/hassio_ingress_docs"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json());
    let r = put(app.admin.clone(), Value::Null).await;
    assert_eq!(r.json()["public_base_url"], Value::Null);
}

/// Decodes every QR code in a grayscale render; sorted.
fn decode_all(img: &image::GrayImage) -> Vec<String> {
    let mut prepared = rqrr::PreparedImage::prepare(img.clone());
    let mut out: Vec<String> = prepared
        .detect_grids()
        .into_iter()
        .filter_map(|g| g.decode().ok().map(|(_, content)| content))
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn sticker_pdf_scans_to_the_public_url() {
    let app = app();
    let (dev, _, pin) = app.library();
    let a = app
        .edit(
            Method::POST,
            "/api/labels",
            Some(json!({ "device_id": dev })),
        )
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = app
        .edit(Method::POST, "/api/labels", Some(json!({ "pin_id": pin })))
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sheet = format!("/api/labels/sheet.pdf?ids={a},{b}&start=4");

    // No public address yet: refused with a hint; readers may not print.
    let r = app.edit(Method::GET, &sheet, None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.json()["message"]
            .as_str()
            .unwrap()
            .contains("public address")
    );
    assert_eq!(app.get(&sheet).await.status, StatusCode::FORBIDDEN);
    for bad in [
        format!("/api/labels/sheet.pdf?ids={a}&layout=letter"),
        format!("/api/labels/sheet.pdf?ids={a}&start=22"),
        "/api/labels/sheet.pdf?ids=".to_owned(),
        "/api/labels/sheet.pdf?ids=IOU!".to_owned(),
    ] {
        let r = app.edit(Method::GET, &bad, None).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = app
        .edit(
            Method::GET,
            "/api/labels/sheet.pdf?ids=ZZZZ&base_url=https://x.example",
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let r = app
        .call(
            Method::PUT,
            "/api/settings/public-url",
            Some(&app.admin),
            Some(json!({ "public_base_url": "https://manuals.example.net" })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app.edit(Method::GET, &sheet, None).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.bytes)
    );
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/pdf");
    assert!(r.bytes.starts_with(b"%PDF-"));
    // A one-off address (confirmed in the print dialog) overrides the saved one.
    let roll = app
        .edit(
            Method::GET,
            &format!(
                "/api/labels/sheet.pdf?ids={b}&layout=brother-ql-62&base_url=http://nas.local:8080/"
            ),
            None,
        )
        .await;
    assert_eq!(roll.status, StatusCode::OK);

    if !pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
        }
        eprintln!("SKIPPED PDF checks: PDFium not found");
        return;
    }
    let engine = pdf::engine().unwrap();
    {
        let doc = engine.open_bytes(r.bytes.clone()).unwrap();
        assert_eq!(doc.page_count(), 1);
        let text = doc.extract_page(0).unwrap().text;
        assert!(text.contains(&a) && text.contains(&b), "{text}");
        assert!(text.contains("Dishwasher"), "{text}");
        assert!(text.contains("Error"), "{text}");
        let img = doc.render_gray(0, 200.0).unwrap();
        assert_eq!(decode_all(&img), {
            let mut v = vec![
                format!("https://manuals.example.net/go/{a}"),
                format!("https://manuals.example.net/go/{b}"),
            ];
            v.sort();
            v
        });
    }
    let doc = engine.open_bytes(roll.bytes).unwrap();
    let img = doc.render_gray(0, 300.0).unwrap();
    assert_eq!(decode_all(&img), [format!("http://nas.local:8080/go/{b}")]);
}
