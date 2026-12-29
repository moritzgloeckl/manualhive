//! Error-code cards and the cross-device code index against the real
//! router and SQLite file: list/confirm/edit/hide/create/delete cards, roles
//! (readers read, never change), CSRF on cookie sessions, and
//! `GET /api/codes/{code}` grouped by device with cards before pages and
//! exact code matching (E2 never finds E24/E20).

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::pages::{self, PageInput};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, code_cards, devices, favorites};
use manualhive_ingest::codecards::extract_cards;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    db: Database,
    _dir: tempfile::TempDir,
    reader: String,
    editor: String,
    reader_id: i64,
}

fn user(db: &Database, name: &str, role: Role) -> (String, i64) {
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
    let (reader, reader_id) = user(&db, "rd", Role::Reader);
    let (editor, _) = user(&db, "ed", Role::Editor);
    App {
        router: router(state),
        reader,
        editor,
        reader_id,
        db,
        _dir: dir,
    }
}

struct Reply {
    status: StatusCode,
    body: Value,
}

/// How a request authenticates.
enum As<'a> {
    Bearer(&'a str),
    /// A session cookie; `true` adds the CSRF header the SPA sends.
    Cookie(&'a str, bool),
}

impl App {
    async fn call(&self, method: Method, path: &str, who: As<'_>, body: Option<Value>) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        req = match who {
            As::Bearer(t) => req.header(header::AUTHORIZATION, format!("Bearer {t}")),
            As::Cookie(c, csrf) => {
                let r = req.header(header::COOKIE, c);
                if csrf { r.header(CSRF_HEADER, "1") } else { r }
            }
        };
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
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
        };
        Reply { status, body }
    }

    async fn read(&self, path: &str) -> Reply {
        self.call(Method::GET, path, As::Bearer(&self.reader), None)
            .await
    }

    async fn edit(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        self.call(method, path, As::Bearer(&self.editor), body)
            .await
    }

    fn device(&self, name: &str) -> i64 {
        let conn = self.db.connect().unwrap();
        devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &devices::DeviceInput {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    /// A processed document with `pages` (text only), linked to `device`;
    /// codes and suggested cards stored as the pipeline's Analyze stage does.
    fn document(&self, sha: char, device: Option<i64>, texts: &[&str]) -> i64 {
        let conn = self.db.connect().unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: sha.to_string().repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: format!("{sha}.pdf"),
                title: None,
                doc_type: DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        documents::set_pdf_info(&conn, doc.id, texts.len() as i64, None).unwrap();
        if let Some(dev) = device {
            documents::link(&conn, dev, doc.id).unwrap();
        }
        for (i, text) in texts.iter().enumerate() {
            let page_no = i as i64 + 1;
            let id = pages::upsert(
                &conn,
                doc.id,
                &PageInput {
                    page_no,
                    text: (*text).into(),
                    lang: Some("en".into()),
                    has_text_layer: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let codes: Vec<pages::Code> = manualhive_core::extract_codes(text)
                .into_iter()
                .map(|c| pages::Code {
                    raw: c.raw,
                    normalized: c.normalized,
                })
                .collect();
            pages::set_codes(&conn, id, &codes).unwrap();
            let cards = extract_cards(text, &[], None, None);
            code_cards::set_extracted(&conn, doc.id, page_no, &cards).unwrap();
        }
        doc.id
    }

    /// A cookie session of a new editor: `mh_session=<secret>`.
    fn editor_session(&self) -> String {
        let conn = self.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, "cookie-ed", None, "x", Role::Editor).unwrap();
        let secret = "an-editor-session-secret-for-tests";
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

const DISHWASHER_TABLE: &str = "Error codes\n\
    E2 Water supply interrupted – Open the tap fully.\n\
    E15 Water protection system has triggered.\n\
    E20 Heater fault – Call customer service.\n\
    E24 Drain blocked – Clean the filters and the drain pump.";

fn codes_of(cards: &Value) -> Vec<String> {
    cards
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn cards_are_listed_confirmed_edited_hidden_created_and_deleted() {
    let app = app();
    let dish = app.device("Dishwasher");
    let doc = app.document('a', Some(dish), &["Instructions", DISHWASHER_TABLE]);

    // Readers see the suggestions found in the device's documents.
    let r = app.read(&format!("/api/devices/{dish}/codes")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(codes_of(&r.body), ["E2", "E15", "E20", "E24"]);
    let e24 = &r.body[3];
    assert_eq!(e24["meaning"], "Drain blocked");
    assert_eq!(e24["remedy"], "Clean the filters and the drain pump.");
    assert_eq!(e24["page_no"], 2);
    assert_eq!(e24["document_id"], doc);
    assert_eq!(e24["status"], "suggested");
    assert_eq!(e24["origin"], "extracted");
    assert_eq!(e24["code_key"], "E24");
    assert_eq!(e24["lang"], "en");
    let id = |code: &str| {
        r.body
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == code)
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let (e2, e20, e24) = (id("E2"), id("E20"), id("E24"));

    // Readers cannot change anything.
    for (method, path, body) in [
        (
            Method::PATCH,
            format!("/api/code-cards/{e2}"),
            Some(json!({"status": "confirmed"})),
        ),
        (Method::DELETE, format!("/api/code-cards/{e2}"), None),
        (
            Method::POST,
            format!("/api/devices/{dish}/codes"),
            Some(json!({"code": "E9"})),
        ),
    ] {
        let r = app
            .call(method.clone(), &path, As::Bearer(&app.reader), body)
            .await;
        assert_eq!(
            r.status,
            StatusCode::FORBIDDEN,
            "{method} {path}: {}",
            r.body
        );
    }

    // Confirm, edit, hide.
    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/code-cards/{e2}"),
            Some(json!({"status": "confirmed"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["status"], "confirmed");
    assert_eq!(r.body["user_edited"], false);
    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/code-cards/{e24}"),
            Some(json!({"remedy": "Rinse the filter under hot water."})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["remedy"], "Rinse the filter under hot water.");
    assert_eq!(r.body["user_edited"], true);
    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/code-cards/{e20}"),
            Some(json!({"status": "hidden"})),
        )
        .await;
    assert_eq!(r.body["status"], "hidden");
    // The page of a card found in a manual is fixed; unknown fields refused.
    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/code-cards/{e24}"),
            Some(json!({"page_no": 1})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/code-cards/{e24}"),
            Some(json!({"colour": "red"})),
        )
        .await;
    assert!(r.status.is_client_error(), "{}", r.body);
    // Suggestions cannot be deleted (they would come back): hide them.
    let r = app
        .edit(Method::DELETE, &format!("/api/code-cards/{e24}"), None)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);

    // An own card, pointing at a page of the device's document.
    let r = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dish}/codes"),
            Some(
                json!({"code": "e-31", "meaning": "Salt empty", "remedy": "Refill salt.",
                        "document_id": doc, "page_no": 2}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["code_key"], "E31");
    assert_eq!(r.body["status"], "confirmed");
    assert_eq!(r.body["origin"], "user");
    let own = r.body["id"].as_i64().unwrap();
    for bad in [
        json!({"code": ""}),
        json!({"code": "E5", "page_no": 1}),
        json!({"code": "E5", "document_id": doc, "page_no": 9}),
        json!({"code": "x".repeat(40)}),
    ] {
        let r = app
            .edit(
                Method::POST,
                &format!("/api/devices/{dish}/codes"),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
    }

    // Confirmed first, then by code; hidden ones are listed (marked).
    let r = app.read(&format!("/api/devices/{dish}/codes")).await;
    let summary: Vec<(String, String)> = r
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["code"].as_str().unwrap().to_owned(),
                c["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("E2".to_owned(), "confirmed".to_owned()),
            ("e-31".into(), "confirmed".into()),
            ("E15".into(), "suggested".into()),
            ("E24".into(), "suggested".into()),
            ("E20".into(), "hidden".into()),
        ]
    );

    let r = app
        .edit(Method::DELETE, &format!("/api/code-cards/{own}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = app
        .edit(Method::DELETE, &format!("/api/code-cards/{own}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app.read("/api/devices/999/codes").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Cookie sessions need the CSRF header for changes.
    let cookie = app.editor_session();
    let path = format!("/api/code-cards/{e2}");
    let body = json!({"meaning": "No water"});
    let r = app
        .call(
            Method::PATCH,
            &path,
            As::Cookie(&cookie, false),
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = app
        .call(Method::PATCH, &path, As::Cookie(&cookie, true), Some(body))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["meaning"], "No water");
}

#[tokio::test]
async fn the_code_index_groups_by_device_with_cards_before_pages() {
    let app = app();
    let dish = app.device("Dishwasher");
    let washer = app.device("Washing machine");
    let coffee = app.device("Coffee machine");
    // The dishwasher's table explains E24 (and E2, E20); its care page
    // mentions E24 too.
    app.document(
        'a',
        Some(dish),
        &[
            "Care: if the display shows E24, the filters are blocked.",
            DISHWASHER_TABLE,
        ],
    );
    // The washing machine only mentions E24 in prose; its table has E2.
    app.document(
        'b',
        Some(washer),
        &[
            "Unlike the dishwasher code E24, this machine reports faults as F codes.",
            "Fault messages\nE2 Door is not locked – Close the door.\nF53 Detergent fault – Call service.",
        ],
    );
    app.document('c', Some(coffee), &["Fill the water tank. Descale often."]);
    // An Inbox document (no device) mentioning E24.
    app.document('d', None, &["Scanned note: E24 again."]);

    let r = app.read("/api/codes/E24").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["key"], "E24");
    let devs = r.body["devices"].as_array().unwrap();
    let names: Vec<&str> = devs
        .iter()
        .map(|d| d["device"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Dishwasher", "Washing machine"]);
    // The dishwasher: its card (page 2), then the page that only mentions
    // the code (page 1); page 2 is not repeated as a page hit.
    let dishwasher = &devs[0];
    assert_eq!(dishwasher["cards"].as_array().unwrap().len(), 1);
    let card = &dishwasher["cards"][0];
    assert_eq!(card["code"], "E24");
    assert_eq!(card["meaning"], "Drain blocked");
    assert_eq!(card["page_no"], 2);
    assert_eq!(card["document"]["title"], "a");
    let pages: Vec<i64> = dishwasher["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["page"].as_i64().unwrap())
        .collect();
    assert_eq!(pages, [1]);
    assert_eq!(dishwasher["pages"][0]["raw"], "E24");
    // The washing machine has no card for E24, only a page.
    assert!(devs[1]["cards"].as_array().unwrap().is_empty());
    assert_eq!(devs[1]["pages"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["other_pages"].as_array().unwrap().len(), 1);

    // Exact: E2 finds the E2 cards of both appliances, never E24 or E20.
    for q in ["E2", "e2", "E02", "E-2", "E%202"] {
        let r = app.read(&format!("/api/codes/{q}")).await;
        assert_eq!(r.body["key"], "E2", "{q}");
        let devs = r.body["devices"].as_array().unwrap();
        assert_eq!(devs.len(), 2, "{q}: {}", r.body);
        for d in devs {
            for c in d["cards"].as_array().unwrap() {
                assert_eq!(c["code_key"], "E2", "{q}: {c}");
            }
            assert!(d["pages"].as_array().unwrap().is_empty(), "{q}: {d}");
        }
    }

    // Hidden cards are left out (the page hit remains).
    let conn = app.db.connect().unwrap();
    let id = code_cards::for_device(&conn, dish)
        .unwrap()
        .into_iter()
        .find(|c| c.code == "E24")
        .unwrap()
        .id;
    let r = app
        .edit(
            Method::PATCH,
            &format!("/api/code-cards/{id}"),
            Some(json!({"status": "hidden"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app.read("/api/codes/E24").await;
    let dishwasher = &r.body["devices"].as_array().unwrap()[0];
    assert!(dishwasher["cards"].as_array().unwrap().is_empty());
    assert_eq!(dishwasher["pages"].as_array().unwrap().len(), 2);

    // Best guess first: with cards on both, the reader's favorite wins.
    let r = app.read("/api/codes/E2").await;
    assert_eq!(r.body["devices"][0]["device"]["name"], "Dishwasher");
    favorites::add_favorite(
        &conn,
        app.reader_id,
        &favorites::Target {
            device_id: Some(washer),
            ..Default::default()
        },
    )
    .unwrap();
    let r = app.read("/api/codes/E2").await;
    assert_eq!(r.body["devices"][0]["device"]["name"], "Washing machine");
    assert_eq!(r.body["devices"][0]["favorite"], true);
    // A recently opened device is boosted too (+2 for the newest visit).
    let score = |body: &Value, name: &str| {
        body["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["device"]["name"] == name)
            .unwrap()["score"]
            .as_f64()
            .unwrap()
    };
    let before = score(&r.body, "Dishwasher");
    favorites::record_recent(
        &conn,
        app.reader_id,
        &favorites::Target {
            device_id: Some(dish),
            ..Default::default()
        },
    )
    .unwrap();
    let r = app.read("/api/codes/E2").await;
    assert_eq!(score(&r.body, "Dishwasher"), before + 2.0, "{}", r.body);

    // Not code-shaped: no lookup.
    for q in ["descale", "IP44", "230V"] {
        let r = app.read(&format!("/api/codes/{q}")).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.body["key"].is_null(), "{q}");
        assert!(r.body["devices"].as_array().unwrap().is_empty());
    }
    let r = app.read(&format!("/api/codes/{}", "E".repeat(80))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Signed-in users only.
    let res = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/codes/E24")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

/// The code index finds a code typed with or without its separator, and
/// short display codes in any letter case.
#[tokio::test]
async fn the_code_index_ignores_separators_and_finds_display_codes() {
    let app = app();
    let washer = app.device("Washer");
    let doc = app.document(
        'e',
        Some(washer),
        &[
            "Error codes\nF5 E1 The door is not locked – Close it firmly.\n\
             F.28 No ignition – Check the gas valve.",
            "Error messages\ndE The door is not closed.\nUE The load is out of balance.",
        ],
    );
    // What ingest stores for a table of display codes (word boxes needed,
    // see `manualhive_ingest::codecards`): the cards and their page codes.
    {
        let conn = app.db.connect().unwrap();
        let cards: Vec<code_cards::ExtractedCard> =
            [("dE", "The door is not closed"), ("UE", "Unbalanced")]
                .iter()
                .map(|(c, m)| code_cards::ExtractedCard {
                    code: (*c).into(),
                    meaning: (*m).into(),
                    remedy: String::new(),
                })
                .collect();
        code_cards::set_extracted(&conn, doc, 2, &cards).unwrap();
        let page = pages::get(&conn, doc, 2).unwrap();
        let codes: Vec<pages::Code> = ["dE", "UE"]
            .iter()
            .map(|c| pages::Code {
                raw: (*c).into(),
                normalized: manualhive_core::normalize_code(c),
            })
            .collect();
        pages::set_codes(&conn, page.id, &codes).unwrap();
    }
    let card_of = |body: &Value| -> Vec<(String, i64)> {
        body["devices"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|d| d["cards"].as_array().unwrap().clone())
            .map(|c| {
                (
                    c["code"].as_str().unwrap().to_owned(),
                    c["page_no"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    for (q, key, code, page) in [
        ("F5%20E1", "F5E1", "F5 E1", 1),
        ("F5E1", "F5E1", "F5 E1", 1),
        ("f5e1", "F5E1", "F5 E1", 1),
        ("F05-E01", "F5E1", "F5 E1", 1),
        ("F.28", "F28", "F.28", 1),
        ("F28", "F28", "F.28", 1),
        ("dE", "DE", "dE", 2),
        ("de", "DE", "dE", 2),
        ("DE", "DE", "dE", 2),
        ("ue", "UE", "UE", 2),
    ] {
        let r = app.read(&format!("/api/codes/{q}")).await;
        assert_eq!(r.status, StatusCode::OK, "{q}: {}", r.body);
        assert_eq!(r.body["key"], key, "{q}");
        assert_eq!(
            card_of(&r.body),
            [(code.to_owned(), page)],
            "{q}: {}",
            r.body
        );
    }
    // A word looked up is a key like any other: nothing carries it.
    let r = app.read("/api/codes/the").await;
    assert!(r.body["devices"].as_array().unwrap().is_empty());
}
