//! Household synonyms and "My language only" against the real router,
//! a real SQLite file and a real Tantivy index: synonym CRUD with roles and
//! CSRF, the per-user language preference, search with it
//! (`hidden_other_languages`, `all_languages`) and the per-document language
//! map.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::{Database, settings};
use manualhive_search::fixtures::{self, Corpus};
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
    corpus: Corpus,
}

enum As<'a> {
    Anonymous,
    Bearer(&'a str),
    /// A session cookie; `true` adds the CSRF header the SPA sends.
    Cookie(&'a str, bool),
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
    let conn = db.connect().unwrap();
    settings::set(&conn, settings::LANGUAGES, &["en", "deu", "fr"]).unwrap();
    // The corpus starts without the built-in groups.
    let corpus = fixtures::insert_corpus(&conn);
    state.search.sync().unwrap();
    App {
        router: router(state.clone()),
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        db,
        _dir: dir,
        corpus,
    }
}

impl App {
    async fn call(
        &self,
        method: Method,
        path: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        req = match who {
            As::Anonymous => req.header(CSRF_HEADER, "1"),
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
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
        };
        (status, json)
    }

    fn session(&self, name: &str, role: Role) -> String {
        let conn = self.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
        let secret = format!("a-session-secret-for-{name}");
        manualhive_db::sessions::create(
            &conn,
            &hash_token(&secret),
            u.id,
            manualhive_db::now_ms() + 3_600_000,
            None,
        )
        .unwrap();
        format!("mh_session={secret}")
    }

    async fn pages(&self, who: &str, query: &str) -> (Vec<(i64, i64)>, Value) {
        let (status, body) = self
            .call(
                Method::GET,
                &format!("/api/search?{query}"),
                As::Bearer(who),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let pages = body["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["document"]["id"].as_i64().unwrap(),
                    h["page"].as_i64().unwrap(),
                )
            })
            .collect();
        (pages, body)
    }
}

#[tokio::test]
async fn synonym_crud_with_roles_and_csrf() {
    let app = app();
    let (status, list) = app
        .call(Method::GET, "/api/synonyms", As::Bearer(&app.reader), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));
    let (status, _) = app
        .call(Method::GET, "/api/synonyms", As::Anonymous, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let body = json!({"terms": ["descale", "entkalken"]});
    let (status, _) = app
        .call(
            Method::POST,
            "/api/synonyms",
            As::Bearer(&app.reader),
            Some(body.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "readers never change");
    let (status, g) = app
        .call(
            Method::POST,
            "/api/synonyms",
            As::Bearer(&app.editor),
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{g}");
    assert_eq!(g["terms"], json!(["descale", "entkalken"]));
    assert_eq!(g["builtin"], json!(false));
    let id = g["id"].as_i64().unwrap();

    // Codes cannot have synonyms; too few words are refused.
    for bad in [
        json!({"terms": ["descale", "E24"]}),
        json!({"terms": ["x"]}),
    ] {
        let (status, err) = app
            .call(
                Method::POST,
                "/api/synonyms",
                As::Bearer(&app.editor),
                Some(bad),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    }

    let path = format!("/api/synonyms/{id}");
    let change = json!({"terms": ["descale", "entkalken", "détartrer"]});
    let (status, _) = app
        .call(
            Method::PUT,
            &path,
            As::Bearer(&app.reader),
            Some(change.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Cookie sessions need the CSRF header for changes.
    let cookie = app.session("cookie-ed", Role::Editor);
    let (status, _) = app
        .call(
            Method::PUT,
            &path,
            As::Cookie(&cookie, false),
            Some(change.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, g) = app
        .call(Method::PUT, &path, As::Cookie(&cookie, true), Some(change))
        .await;
    assert_eq!(status, StatusCode::OK, "{g}");
    assert_eq!(g["terms"].as_array().unwrap().len(), 3);

    let (status, _) = app
        .call(Method::DELETE, &path, As::Bearer(&app.reader), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .call(Method::DELETE, &path, As::Bearer(&app.editor), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app
        .call(Method::DELETE, &path, As::Bearer(&app.editor), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn synonyms_expand_search_until_deleted() {
    let app = app();
    let c = app.corpus;
    let (pages, _) = app.pages(&app.reader, "q=descale").await;
    assert_eq!(pages, vec![(c.dishwasher_doc, 3)]);
    let (_, g) = app
        .call(
            Method::POST,
            "/api/synonyms",
            As::Bearer(&app.editor),
            Some(json!({"terms": ["descale", "entkalken"]})),
        )
        .await;
    let (pages, body) = app.pages(&app.reader, "q=descale").await;
    assert_eq!(pages, vec![(c.dishwasher_doc, 3), (c.coffee_doc, 1)]);
    assert_eq!(body["hits"][1]["source"], "synonym");
    assert!(
        !body["hits"][1]["snippet"]["highlights"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let id = g["id"].as_i64().unwrap();
    app.call(
        Method::DELETE,
        &format!("/api/synonyms/{id}"),
        As::Bearer(&app.editor),
        None,
    )
    .await;
    let (pages, _) = app.pages(&app.reader, "q=descale").await;
    assert_eq!(pages, vec![(c.dishwasher_doc, 3)]);
}

#[tokio::test]
async fn language_preference_filters_search_per_user() {
    let app = app();
    let c = app.corpus;
    app.call(
        Method::POST,
        "/api/synonyms",
        As::Bearer(&app.editor),
        Some(json!({"terms": ["descale", "entkalken", "détartrer"]})),
    )
    .await;
    let set = |lang: Value| {
        app.call(
            Method::PUT,
            "/api/me/preferences",
            As::Bearer(&app.reader),
            Some(json!({ "language_only": lang })),
        )
    };
    // Only household languages; 3-letter codes are stored as pages carry them.
    let (status, err) = set(json!("it")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    let (status, user) = set(json!("deu")).await;
    assert_eq!(status, StatusCode::OK, "{user}");
    assert_eq!(user["language_only"], "de");
    let (_, me) = app
        .call(Method::GET, "/api/me", As::Bearer(&app.reader), None)
        .await;
    assert_eq!(me["user"]["language_only"], "de");

    let (pages, body) = app.pages(&app.reader, "q=descale").await;
    assert_eq!(pages, vec![(c.coffee_doc, 1)]);
    assert_eq!(body["total"], 1);
    assert_eq!(body["hidden_other_languages"], 2);
    assert_eq!(body["language_only"], "de");
    // One request may show everything; another user is not affected.
    let (pages, body) = app.pages(&app.reader, "q=descale&all_languages=true").await;
    assert_eq!(pages.len(), 3);
    assert_eq!(body["hidden_other_languages"], 0);
    assert_eq!(body["language_only"], Value::Null);
    let (pages, _) = app.pages(&app.editor, "q=descale").await;
    assert_eq!(pages.len(), 3);
    // In-document search skips other-language pages too.
    let (pages, body) = app
        .pages(
            &app.reader,
            &format!("q=descale&document={}", c.dishwasher_doc),
        )
        .await;
    assert!(pages.is_empty());
    assert_eq!(body["hidden_other_languages"], 1);
    let (status, best) = app
        .call(
            Method::GET,
            "/api/search/best?q=descale",
            As::Bearer(&app.reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(best["hits"].as_array().unwrap().len(), 1);
    assert_eq!(best["hidden_other_languages"], 2);

    // Cleared: all languages again.
    let (status, user) = set(Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(user["language_only"], Value::Null);
    let (pages, _) = app.pages(&app.reader, "q=descale").await;
    assert_eq!(pages.len(), 3);
    // Unknown fields are refused; anonymous users have no preferences.
    let (status, _) = app
        .call(
            Method::PUT,
            "/api/me/preferences",
            As::Bearer(&app.reader),
            Some(json!({"language": "en"})),
        )
        .await;
    assert!(status.is_client_error());
    let (status, _) = app
        .call(
            Method::PUT,
            "/api/me/preferences",
            As::Anonymous,
            Some(json!({"language_only": "en"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Removing a household language clears the "My language only"
/// preferences that named it, so search stops filtering by a language that
/// is no longer an option; other preferences stay.
#[tokio::test]
async fn removing_a_household_language_clears_preferences_for_it() {
    let app = &app();
    let admin = token(&app.db, "ad", Role::Admin);
    let set = |who: &str, lang: &str| {
        let who = who.to_owned();
        let lang = lang.to_owned();
        async move {
            app.call(
                Method::PUT,
                "/api/me/preferences",
                As::Bearer(&who),
                Some(json!({ "language_only": lang })),
            )
            .await
        }
    };
    assert_eq!(set(&app.reader, "de").await.0, StatusCode::OK);
    assert_eq!(set(&app.editor, "fr").await.0, StatusCode::OK);
    let (pages, _) = app.pages(&app.reader, "q=descale").await;
    assert!(pages.len() <= 1, "{pages:?}");

    // German ("deu") is removed.
    let (status, body) = app
        .call(
            Method::PUT,
            "/api/settings/languages",
            As::Bearer(&admin),
            Some(json!({"languages": ["en", "fr"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, me) = app
        .call(Method::GET, "/api/me", As::Bearer(&app.reader), None)
        .await;
    assert_eq!(me["user"]["language_only"], Value::Null);
    let (_, me) = app
        .call(Method::GET, "/api/me", As::Bearer(&app.editor), None)
        .await;
    assert_eq!(
        me["user"]["language_only"], "fr",
        "kept: still a household language"
    );
    let (_, body) = app.pages(&app.reader, "q=descale").await;
    assert_eq!(body["language_only"], Value::Null);
    assert_eq!(body["hidden_other_languages"], 0);

    // A 3-letter household code keeps the matching 2-letter preference.
    let (status, _) = app
        .call(
            Method::PUT,
            "/api/settings/languages",
            As::Bearer(&admin),
            Some(json!({"languages": ["eng", "fra"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, me) = app
        .call(Method::GET, "/api/me", As::Bearer(&app.editor), None)
        .await;
    assert_eq!(me["user"]["language_only"], "fr");
}

#[tokio::test]
async fn documents_carry_their_language_map() {
    let app = app();
    let c = app.corpus;
    let (status, doc) = app
        .call(
            Method::GET,
            &format!("/api/documents/{}", c.french_doc),
            As::Bearer(&app.reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        doc["language_map"],
        json!([{"lang": "fr", "from": 1, "to": 3}])
    );
}
