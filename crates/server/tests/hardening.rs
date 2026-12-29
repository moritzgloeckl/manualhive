//! M14 hardening against the real router: the OpenAPI document covers the
//! router's real routes and methods, security headers, body limits and the
//! admin backup download.

use std::collections::{BTreeMap, BTreeSet};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, assets, route_table, router};
use serde_json::Value;
use tower::ServiceExt;

struct App {
    router: Router,
    _dir: tempfile::TempDir,
    admin: String,
    reader: String,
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
    // The MCP endpoint answers 404 while it is off; switched on, it
    // is probed like every other route.
    manualhive_db::settings::set(
        &db.connect().unwrap(),
        "mcp",
        &serde_json::json!({"enabled": true}),
    )
    .unwrap();
    // So does the WebDAV folder.
    manualhive_db::settings::set(
        &db.connect().unwrap(),
        "pdf_folder",
        &serde_json::json!({"dav_enabled": true}),
    )
    .unwrap();
    App {
        router: router(AppState::new(config, db.clone()).unwrap()),
        admin: token(&db, "admin", Role::Admin),
        reader: token(&db, "reader", Role::Reader),
        _dir: dir,
    }
}

impl App {
    async fn send(&self, req: Request<Body>) -> Response {
        self.router.clone().oneshot(req).await.unwrap()
    }

    async fn call(&self, method: Method, path: &str, token: Option<&str>) -> Response {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }
}

async fn body_bytes(res: Response) -> Vec<u8> {
    res.into_body().collect().await.unwrap().to_bytes().to_vec()
}

async fn json(res: Response) -> Value {
    let bytes = body_bytes(res).await;
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
}

const METHODS: [Method; 5] = [
    Method::GET,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
];

/// A concrete request path for a route pattern (`{id}` → `1`).
fn concrete(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            if seg.starts_with('{') && seg.ends_with('}') {
                "1"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn openapi_documents_exactly_the_routes_and_methods_the_router_serves() {
    let app = app();
    // Public, JSON, with every route of the server.
    let res = app.call(Method::GET, "/api/openapi.json", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let doc = json(res).await;
    assert!(doc["openapi"].as_str().unwrap().starts_with("3."));
    let paths = doc["paths"].as_object().unwrap();

    let table = route_table();
    assert!(table.len() > 50, "the table holds the real routes");
    assert!(
        paths.len() >= table.len(),
        "{} OpenAPI paths for {} routes",
        paths.len(),
        table.len()
    );
    let documented: BTreeMap<String, BTreeSet<String>> = paths
        .iter()
        .map(|(p, item)| {
            let methods = item
                .as_object()
                .unwrap()
                .keys()
                .filter(|k| METHODS.iter().any(|m| m.as_str().eq_ignore_ascii_case(k)))
                .map(|k| k.to_ascii_uppercase())
                .collect();
            (p.clone(), methods)
        })
        .collect();
    assert_eq!(
        documented.keys().cloned().collect::<BTreeSet<_>>(),
        table
            .iter()
            .map(|r| r.path.clone())
            .collect::<BTreeSet<_>>(),
        "OpenAPI paths are the router's paths"
    );

    // Ask the real router which methods each path answers: anything but
    // 405 means a handler is registered (unsafe requests without a CSRF
    // header are refused by the guard, which only runs on matched routes).
    let mut mismatches = Vec::new();
    for route in &table {
        let path = concrete(&route.path);
        let mut served = BTreeSet::new();
        // Share-link guest pages (`/s/...`) answer an unknown link, and any
        // method but GET and HEAD, with the same guest 404 as an unrouted
        // address, by design (no 405 that would tell the route exists):
        // only GET is documented, and every method gets the guest headers.
        // The guest routes themselves are tested in `share_links.rs`.
        if path.starts_with("/s/") {
            // The full header set equals an unrouted /s address's (no `Allow` on a routed one).
            let names = |res: &axum::response::Response| -> Vec<(String, String)> {
                let mut v: Vec<(String, String)> = res
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
                    .collect();
                v.sort();
                v
            };
            for m in METHODS {
                let res = app.call(m.clone(), &path, None).await;
                assert_eq!(res.status(), StatusCode::NOT_FOUND, "{m} {path}");
                let unrouted = app.call(m.clone(), "/s/not/a/route/at/all", None).await;
                assert_eq!(names(&res), names(&unrouted), "{m} {path}: headers");
                let robots = res
                    .headers()
                    .get("x-robots-tag")
                    .map(|v| v.to_str().unwrap().to_owned())
                    .unwrap_or_default();
                assert!(robots.contains("noindex"), "{m} {path}: guest headers");
            }
            let get: BTreeSet<String> = ["GET".to_owned()].into();
            if documented[&route.path] != get {
                mismatches.push(format!(
                    "{}: OpenAPI {:?}, guest routes document GET only",
                    route.path, documented[&route.path]
                ));
            }
            continue;
        }
        for m in METHODS {
            let res = app.call(m.clone(), &path, None).await;
            // An unknown upload ticket is a 404 by design; the handler's
            // `no-store` tells it from an unrouted path.
            let unknown_ticket = path.starts_with("/mcp/upload/")
                && res
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .is_some_and(|v| v == "no-store");
            assert!(
                res.status() != StatusCode::NOT_FOUND || unknown_ticket,
                "{m} {path}: not routed"
            );
            if res.status() != StatusCode::METHOD_NOT_ALLOWED {
                served.insert(m.as_str().to_owned());
            }
        }
        if served != documented[&route.path] {
            mismatches.push(format!(
                "{}: router {served:?}, OpenAPI {:?}",
                route.path, documented[&route.path]
            ));
        }
        for op in &route.ops {
            assert!(!op.summary.is_empty(), "{} {}", op.method, route.path);
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");

    // Path parameters, error schema and security schemes are declared.
    let device = &doc["paths"]["/api/devices/{id}"]["get"];
    assert_eq!(device["parameters"][0]["name"], "id");
    assert_eq!(device["parameters"][0]["in"], "path");
    assert!(device["security"].is_array());
    assert!(doc["components"]["schemas"]["Error"].is_object());
    assert_eq!(
        doc["components"]["securitySchemes"]["session"]["name"],
        "mh_session"
    );
    assert!(doc["paths"]["/api/health"]["get"]["security"].is_null());
    // The device photo is served as JPEG or PNG.
    let photo = &doc["paths"]["/api/devices/{id}/photo"]["get"]["responses"]["200"]["content"];
    assert!(photo["image/jpeg"].is_object(), "{photo}");
    assert!(photo["image/png"].is_object(), "{photo}");
}

/// Every method a documented path does not document
/// answers 405 (the route guard checks methods as well as paths), under
/// `/api` with the JSON error; the guest pages under `/s` answer their 404
/// instead (tested above and in `share_links.rs`).
#[tokio::test]
async fn undocumented_methods_on_documented_paths_answer_405() {
    let app = app();
    let mut checked = 0;
    for route in route_table() {
        if route.path.starts_with("/s/") {
            continue;
        }
        let path = concrete(&route.path);
        for m in METHODS {
            if route.ops.iter().any(|op| op.method == m) {
                continue;
            }
            let res = app.call(m.clone(), &path, Some(&app.admin)).await;
            assert_eq!(
                res.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{m} {path} is not documented"
            );
            if path.starts_with("/api/") {
                let body = json(res).await;
                assert_eq!(body["error"], "method_not_allowed", "{m} {path}");
            }
            checked += 1;
        }
    }
    assert!(checked > 300, "{checked} undocumented methods probed");
}

fn header_str(res: &Response, name: header::HeaderName) -> &str {
    res.headers()
        .get(&name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .to_str()
        .unwrap()
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let app = app();
    for (path, api) in [
        ("/api/health", true),
        ("/api/no-such-endpoint", true),
        ("/api/devices", true), // 401
        ("/go/ABCD", true),
        ("/", false),
        ("/view/12", false),
        ("/_app/immutable/missing.js", false),
        ("/pdfjs/cmaps/missing.bcmap", false),
    ] {
        let res = app.call(Method::GET, path, None).await;
        assert_eq!(
            header_str(&res, header::X_CONTENT_TYPE_OPTIONS),
            "nosniff",
            "{path}"
        );
        assert_eq!(header_str(&res, header::REFERRER_POLICY), "same-origin");
        assert_eq!(header_str(&res, header::X_FRAME_OPTIONS), "SAMEORIGIN");
        let csp = header_str(&res, header::CONTENT_SECURITY_POLICY).to_owned();
        assert!(csp.contains("frame-ancestors 'self'"), "{path}: {csp}");
        assert!(!csp.contains("'unsafe-eval'"), "{path}: {csp}");
        if api {
            assert!(csp.starts_with("default-src 'none'"), "{path}: {csp}");
        } else {
            assert!(csp.contains("script-src 'self'"), "{path}: {csp}");
            assert!(csp.contains("object-src 'none'"), "{path}: {csp}");
        }
    }
    // Build files are never answered with the SPA shell.
    let res = app
        .call(Method::GET, "/pdfjs/cmaps/missing.bcmap", None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // The SPA shell (at any depth) allows exactly its own inline scripts.
    for path in ["/", "/view/12", "/manage/devices/3"] {
        let res = app.call(Method::GET, path, None).await;
        assert_eq!(res.status(), StatusCode::OK);
        let csp = header_str(&res, header::CONTENT_SECURITY_POLICY).to_owned();
        let html = String::from_utf8(body_bytes(res).await).unwrap();
        let hashes = assets::inline_script_hashes(&html);
        if assets::ui_available() {
            assert!(!hashes.is_empty(), "the shell has its bootstrap script");
        }
        for h in hashes {
            assert!(csp.contains(&h), "{path}: {h} not in {csp}");
        }
    }
}

#[tokio::test]
async fn request_bodies_are_limited_everywhere() {
    let app = app();
    let big = |n: usize| format!("{{\"name\":\"{}\"}}", "x".repeat(n));
    for (method, path, size, limit_kib) in [
        (Method::POST, "/api/tokens", 2 * 1024 * 1024, 1024),
        (Method::POST, "/api/locations", 2 * 1024 * 1024, 1024),
        (Method::POST, "/api/users", 64 * 1024, 16),
        (Method::POST, "/api/auth/login", 64 * 1024, 16),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", app.admin))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(big(size)))
            .unwrap();
        let res = app.send(req).await;
        assert_eq!(
            res.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{path} over {limit_kib} KiB"
        );
        assert_eq!(json(res).await["error"], "payload_too_large");
    }
}

#[tokio::test]
async fn admins_can_create_and_download_a_backup() {
    let app = app();
    // Readers and anonymous callers cannot; a cookie-less anonymous POST is
    // stopped by the CSRF guard first.
    let res = app
        .call(Method::POST, "/api/backup", Some(&app.reader))
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = app.call(Method::POST, "/api/backup", None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(json(res).await["error"], "csrf");

    let res = app
        .call(Method::POST, "/api/backup", Some(&app.admin))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let created = json(res).await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 32);
    let filename = created["filename"].as_str().unwrap();
    assert!(filename.starts_with("manualhive-backup-") && filename.ends_with(".zip"));
    assert_eq!(created["manifest"]["format"], "manualhive-backup");

    let path = format!("/api/backup/{id}");
    let res = app.call(Method::GET, &path, Some(&app.reader)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = app.call(Method::GET, &path, None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let res = app.call(Method::GET, &path, Some(&app.admin)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(header_str(&res, header::CONTENT_TYPE), "application/zip");
    assert_eq!(header_str(&res, header::CACHE_CONTROL), "no-store");
    assert!(header_str(&res, header::CONTENT_DISPOSITION).starts_with("attachment;"));
    let len: u64 = header_str(&res, header::CONTENT_LENGTH).parse().unwrap();
    let bytes = body_bytes(res).await;
    assert_eq!(bytes.len() as u64, len);
    assert_eq!(created["bytes"].as_u64().unwrap(), len);
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert!(zip.by_name("manifest.json").is_ok());
    assert!(zip.by_name("manualhive.db").is_ok());

    // A new backup replaces the old one; bad ids are plain 404s.
    let res = app
        .call(Method::POST, "/api/backup", Some(&app.admin))
        .await;
    let second = json(res).await["id"].as_str().unwrap().to_owned();
    assert_ne!(second, id);
    for bad in [
        path.as_str(),
        "/api/backup/..%2Fmanualhive.db",
        "/api/backup/xyz",
    ] {
        let res = app.call(Method::GET, bad, Some(&app.admin)).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{bad}");
    }
    let res = app
        .call(
            Method::GET,
            &format!("/api/backup/{second}"),
            Some(&app.admin),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

/// Routes are only built by the `Routes` tables (which also feed the
/// OpenAPI document) and the one place that assembles them: a `Router`
/// created anywhere else in the server's code could serve undocumented
/// routes. Test modules (after `#[cfg(test)]`) are exempt.
#[tokio::test]
async fn routes_only_come_from_the_route_table() {
    fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(files.len() > 10);
    let allowed = ["lib.rs", "api/spec.rs"];
    let mut offenders = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&file).unwrap();
        let code = text.split("#[cfg(test)]").next().unwrap();
        for needle in [
            "Router::new(",
            "Router::default(",
            "Router::<",
            "<Router",
            ".route_service(",
            ".nest_service(",
            "MethodRouter",
        ] {
            if code.contains(needle) && !allowed.contains(&rel.as_str()) {
                offenders.push(format!("{rel}: {needle}"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "build routes through api::spec::Routes: {offenders:?}"
    );
    // lib.rs assembles the router: every route goes in before
    // the `documented_only` guard, which refuses any route that is in no
    // table; after it come only the state and the two outermost layers.
    let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();
    let body = lib
        .split("pub fn router_with(")
        .nth(1)
        .expect("router_with in lib.rs")
        .split("\n}\n")
        .next()
        .unwrap();
    let code: String = body
        .lines()
        .map(|l| l.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let (before, after) = code
        .split_once("documented_only,")
        .expect("router_with applies documented_only");
    for needle in [
        ".route",
        ".merge(",
        ".nest",
        ".fallback",
        "_service(",
        "Router::",
    ] {
        assert!(!after.contains(needle), "{needle} after the route guard");
    }
    let after: String = after.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(
        after,
        "))\
         .with_state(state)\
         .layer(axum::middleware::from_fn(http::security_headers))\
         .layer(axum::middleware::from_fn(http::log_requests))",
        "only the state and the two outermost layers follow the route guard"
    );
    assert_eq!(
        before.matches(".route").count(),
        0,
        "a route outside the tables"
    );
    assert_eq!(before.matches(".merge(").count(), 1, "only the root table");
    assert_eq!(before.matches(".nest").count(), 1, "only /api");
    assert_eq!(
        before.matches(".fallback").count(),
        1,
        "only the SPA fallback"
    );
    assert_eq!(before.matches(".layer(").count(), 1, "only the route guard");
    // And what is not in the table is not served.
    let app = app();
    for path in ["/api/admin", "/api/debug", "/api/routes"] {
        let res = app.call(Method::GET, path, Some(&app.admin)).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
}
