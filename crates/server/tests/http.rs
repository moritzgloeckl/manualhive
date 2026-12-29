//! Requests against the real axum router (no network).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::Config;
use manualhive_db::Database;
use manualhive_server::{AppState, assets, router};
use tower::ServiceExt;

struct Reply {
    status: StatusCode,
    content_type: String,
    cache: String,
    body: String,
}

async fn request(method: Method, path: &str) -> Reply {
    let data = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: data.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let app = router(AppState::new(config, db).unwrap());
    let res = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let header = |name| {
        res.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    let content_type = header(header::CONTENT_TYPE);
    let cache = header(header::CACHE_CONTROL);
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        content_type,
        cache,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn get(path: &str) -> Reply {
    request(Method::GET, path).await
}

#[tokio::test]
async fn health_reports_ok_and_version() {
    let r = get("/api/health").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.content_type.starts_with("application/json"));
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["version"], manualhive_core::VERSION);
    assert_eq!(v["name"], "manualhive");
}

#[tokio::test]
async fn unknown_api_paths_are_json_404() {
    for path in ["/api/nope", "/api/nope/deeper", "/api", "/api/"] {
        let r = get(path).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        assert!(r.content_type.starts_with("application/json"), "{path}");
        let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["error"], "not_found", "{path}");
    }
}

#[tokio::test]
async fn root_serves_spa_shell() {
    let r = get("/").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.content_type.starts_with("text/html"));
    assert_eq!(r.cache, "no-cache");
    if assets::ui_available() {
        assert!(
            r.body.contains("\"./_app/"),
            "relative asset paths expected"
        );
        assert!(!r.body.contains("\"/_app/"), "no absolute asset paths");
    } else {
        assert_eq!(r.body, assets::MISSING_UI_HTML);
    }
    assert_eq!(get("/index.html").await.body, r.body);
}

#[tokio::test]
async fn client_routes_fall_back_to_spa_with_adjusted_paths() {
    let root = get("/").await.body;
    let deep = get("/some/client/route").await;
    assert_eq!(deep.status, StatusCode::OK);
    assert!(deep.content_type.starts_with("text/html"));
    if assets::ui_available() {
        assert!(deep.body.contains("\"../../_app/"));
        assert!(deep.body.contains("new URL(\"../../\", location)"));
        assert!(!deep.body.contains("\"./_app/"));
        // Undoing the rewrite yields exactly the root shell.
        assert_eq!(assets::rewrite_relative(&root, "../../"), deep.body);
    } else {
        assert_eq!(deep.body, root);
    }
    // One level deep keeps document-relative paths.
    assert_eq!(get("/settings").await.body, root);
}

#[tokio::test]
async fn embedded_assets_are_served_with_types_and_caching() {
    if !assets::ui_available() {
        eprintln!("skipping: web UI not embedded");
        return;
    }
    let root = get("/").await.body;
    let start = root.find("./_app/immutable/").expect("asset reference") + 2;
    let end = start + root[start..].find('"').unwrap();
    let asset = &root[start..end];
    let r = get(&format!("/{asset}")).await;
    assert_eq!(r.status, StatusCode::OK, "{asset}");
    assert!(r.content_type.contains("javascript"), "{}", r.content_type);
    assert!(r.cache.contains("immutable"));

    // Missing build artifacts are 404, never the HTML shell.
    let r = get("/_app/immutable/missing.js").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn non_get_on_spa_is_405() {
    let r = request(Method::POST, "/some/route").await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    let r = request(Method::HEAD, "/").await;
    assert_eq!(r.status, StatusCode::OK);
}
