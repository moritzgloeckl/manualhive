//! Every route reachable without a signed-in session is listed, in
//! the code ([`OUTSIDE`]) and in SECURITY.md's outside-facing route table,
//! and every other route refuses a request without credentials.
//!
//! A new route documented as public (or for MCP / Home Assistant tokens)
//! fails `the_outside_facing_routes_are_exactly_the_listed_ones` until it
//! is added to [`OUTSIDE`] and to SECURITY.md; a route that forgets its
//! auth extractor fails `every_other_route_needs_credentials`.

use std::collections::BTreeSet;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_server::api::spec::Access;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, route_table, router};
use tower::ServiceExt;

/// The documented operations open without a session: `(method, path)`.
/// Keep in step with the table in SECURITY.md ("Outside-facing routes").
const OUTSIDE: &[(&str, &str)] = &[
    // Health, API description, first-run setup.
    ("GET", "/api/health"),
    ("GET", "/api/openapi.json"),
    ("GET", "/api/setup"),
    ("POST", "/api/setup"),
    // Sign-in.
    ("POST", "/api/auth/login"),
    ("POST", "/api/auth/logout"),
    ("GET", "/api/auth/methods"),
    ("GET", "/api/auth/oidc/start"),
    ("GET", "/api/auth/oidc/callback"),
    ("POST", "/api/auth/passkey/options"),
    ("POST", "/api/auth/passkey"),
    // Home Assistant tokens (scope `home-assistant`).
    ("GET", "/api/ha/summary"),
    ("POST", "/api/tasks/{id}/done"),
    // PWA share target (parks files only for a signed-in editor).
    ("GET", "/share"),
    ("POST", "/share"),
    // MCP (scope `mcp` tokens, off by default).
    ("POST", "/mcp"),
    // One-time upload addresses (the ticket authorizes).
    ("PUT", "/mcp/upload/{ticket}"),
    ("POST", "/mcp/upload/{ticket}"),
    // The PDF folder over WebDAV (scope `webdav` tokens, off by default).
    ("GET", "/dav"),
    ("GET", "/dav/"),
    ("GET", "/dav/{*path}"),
    // Share links and technician passes (the secret authorizes).
    ("GET", "/s/{secret}"),
    ("GET", "/s/{secret}/manual/{doc}"),
    ("GET", "/s/{secret}/manual/{doc}/page/{page}"),
    ("GET", "/s/{secret}/manual/{doc}/file"),
    ("GET", "/s/{secret}/nameplate"),
    // Sticker links.
    ("GET", "/go/{id}"),
    ("GET", "/go/{id}/"),
];

const SECURITY_MD: &str = include_str!("../../../SECURITY.md");

/// The documented operations a request without a session may reach.
fn documented_outside() -> BTreeSet<(String, String)> {
    route_table()
        .into_iter()
        .flat_map(|d| {
            d.ops
                .iter()
                .filter(|op| {
                    matches!(op.access, Access::Public | Access::McpToken) || op.home_assistant
                })
                .map(|op| (op.method.as_str().to_owned(), d.path.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn the_outside_facing_routes_are_exactly_the_listed_ones() {
    let listed: BTreeSet<(String, String)> = OUTSIDE
        .iter()
        .map(|(m, p)| ((*m).to_owned(), (*p).to_owned()))
        .collect();
    assert_eq!(listed.len(), OUTSIDE.len(), "duplicates in OUTSIDE");
    let documented = documented_outside();
    let new: Vec<_> = documented.difference(&listed).collect();
    assert!(
        new.is_empty(),
        "outside-facing routes not listed in OUTSIDE and SECURITY.md: {new:#?}"
    );
    let stale: Vec<_> = listed.difference(&documented).collect();
    assert!(
        stale.is_empty(),
        "listed but not outside-facing: {stale:#?}"
    );
}

#[test]
fn security_md_lists_every_outside_facing_route() {
    let start = SECURITY_MD
        .find("### Outside-facing routes")
        .expect("SECURITY.md has an outside-facing route table");
    let section = &SECURITY_MD[start..];
    let section = &section[..section[4..].find("\n## ").map_or(section.len(), |i| i + 4)];
    for (method, path) in OUTSIDE {
        assert!(
            section.contains(&format!("`{method} {path}`")),
            "SECURITY.md's table lacks `{method} {path}`"
        );
    }
    // The routes that are not in the route table are named too.
    for other in [
        "/api/hassio_ingress",
        "TRUSTED_PROXIES",
        "Static assets",
        "LAN_READS",
    ] {
        assert!(section.contains(other), "SECURITY.md's table lacks {other}");
    }
}

fn app() -> (Router, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let conn = db.connect().unwrap();
    // An installation in use: an admin exists (no setup mode), and the
    // features with their own switch are on, so their routes are probed
    // past the switch.
    let user = manualhive_db::users::create(&conn, "admin", None, "x", Role::Admin).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    manualhive_db::settings::set(&conn, "mcp", &serde_json::json!({"enabled": true})).unwrap();
    (router(AppState::new(config, db.clone()).unwrap()), dir)
}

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

/// Every documented operation that is not outside-facing answers a
/// request without credentials (but with the CSRF header and a JSON body,
/// so neither the CSRF guard nor body parsing answers first) with 401,
/// never with data.
#[tokio::test]
async fn every_other_route_needs_credentials() {
    let (router, _dir) = app();
    let outside = documented_outside();
    let mut wrong = Vec::new();
    let mut probed = 0;
    for route in route_table() {
        for op in &route.ops {
            if outside.contains(&(op.method.as_str().to_owned(), route.path.clone())) {
                continue;
            }
            let req = Request::builder()
                .method(op.method.clone())
                .uri(concrete(&route.path))
                .header(CSRF_HEADER, "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let status = router.clone().oneshot(req).await.unwrap().status();
            probed += 1;
            if status != StatusCode::UNAUTHORIZED {
                wrong.push(format!("{} {}: {status}", op.method, route.path));
            }
        }
    }
    assert!(probed > 200, "{probed} operations probed");
    assert!(wrong.is_empty(), "answered without credentials: {wrong:#?}");
}
