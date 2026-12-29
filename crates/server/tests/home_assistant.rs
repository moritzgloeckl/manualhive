//! Home Assistant coverage against the real router, a real SQLite
//! file and a local fake Home Assistant WebSocket server speaking the
//! documented handshake (`auth_required` → `auth` → `auth_ok`, then
//! `result` messages): matching, the unmatched list, creating and linking
//! devices, auth failure, unknown message shapes, the message size cap, the
//! write-only token (never in answers, the ledger or the log), the switch
//! and the roles.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

mod ha_common;
use ha_common::*;

#[tokio::test]
async fn token_is_write_only_and_the_address_needs_it_again() {
    let _ = captured_log();
    let app = app_with(None);
    let url = Fake::new().start().await;
    let r = app
        .ok(
            Method::PUT,
            "/api/settings/home-assistant",
            &app.admin,
            Some(json!({"url": url, "token": HA_TOKEN})),
        )
        .await;
    assert_eq!(r["url"], json!(url));
    assert_eq!(r["token_set"], true);
    let got = app
        .call(
            Method::GET,
            "/api/settings/home-assistant",
            &app.admin,
            None,
        )
        .await;
    assert!(!got.text.contains(HA_TOKEN), "{}", got.text);
    assert_eq!(got.json["token_set"], true);
    // Not for editors or readers.
    for t in [&app.editor, &app.reader] {
        let r = app
            .call(Method::GET, "/api/settings/home-assistant", t, None)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    // Same origin, other path: the token stays.
    app.ok(
        Method::PUT,
        "/api/settings/home-assistant",
        &app.admin,
        Some(json!({"url": format!("{url}/")})),
    )
    .await;
    // Another server: the token must be entered again.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/home-assistant",
            &app.admin,
            Some(json!({"url": "http://other-ha.lan:8123"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    assert_eq!(r.json["error"], "secret_required");
    let r = app
        .ok(
            Method::PUT,
            "/api/settings/home-assistant",
            &app.admin,
            Some(json!({"url": "http://other-ha.lan:8123", "token": ""})),
        )
        .await;
    assert_eq!(r["token_set"], false);
    let status = app
        .ok(Method::GET, "/api/integrations", &app.editor, None)
        .await;
    assert_eq!(status["home_assistant"], false);
    // The token is in no stored value but its own.
    let conn = app.db.connect().unwrap();
    let leaked: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM settings WHERE value LIKE ?1",
            [format!("%{HA_TOKEN}%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
}

/// A restored backup running next to the original gets a new
/// instance id from Manage › Home Assistant (admins only); the HA summary
/// then names the new one.
#[tokio::test]
async fn an_admin_gives_the_server_a_new_instance_id() {
    let app = app_with(None);
    let old = {
        let conn = app.db.connect().unwrap();
        manualhive_db::settings::instance_id(&conn).unwrap()
    };
    assert_eq!(old.len(), 32);
    let got = app
        .ok(
            Method::GET,
            "/api/settings/home-assistant",
            &app.admin,
            None,
        )
        .await;
    assert_eq!(got["instance_id"], json!(old));
    for t in [&app.editor, &app.reader] {
        let r = app
            .call(
                Method::POST,
                "/api/settings/home-assistant/instance-id",
                t,
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    let r = app
        .ok(
            Method::POST,
            "/api/settings/home-assistant/instance-id",
            &app.admin,
            None,
        )
        .await;
    let new = r["instance_id"].as_str().unwrap().to_owned();
    assert_eq!(new.len(), 32);
    assert!(new.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(new, old);
    let conn = app.db.connect().unwrap();
    assert_eq!(manualhive_db::settings::instance_id(&conn).unwrap(), new);
}

#[tokio::test]
async fn coverage_matches_lists_creates_and_links() {
    let log = captured_log();
    let app = app_with(None);
    let fake = Fake {
        noise: true,
        ..Fake::new()
    };
    let seen = fake.seen.clone();
    let url = fake.start().await;

    // Switch off: refused before anything leaves.
    app.ok(
        Method::PUT,
        "/api/settings/home-assistant",
        &app.admin,
        Some(json!({"url": url, "token": HA_TOKEN})),
    )
    .await;
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.json["error"], "feature_disabled");
    assert!(app.ledger().is_empty());
    app.connect(&url).await;

    let dishwasher = app.device("Dishwasher", Some("Bosch"), Some("SMV 8YCX03E"), true);
    let washer = app.device("Washer", Some("Miele"), Some("WWD 320"), false);
    let old_fridge = app.device("Old fridge", None, None, false);

    // Readers are refused.
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let cov = app
        .ok(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(cov["ha_version"], "2026.12.1");
    assert_eq!(cov["total"], 4, "{cov}");
    assert_eq!(cov["ignored"], 2);
    assert_eq!(cov["skipped"], 2);
    assert_eq!(cov["without_manual"], 3, "{cov}");
    let d = item(&cov, "ha-dishwasher");
    assert_eq!(d["device_id"], dishwasher);
    assert_eq!(d["matched"], "model");
    assert_eq!(d["manuals"], 1, "receipts do not count");
    assert_eq!(d["has_manual"], true);
    assert_eq!(d["area"], "Kitchen");
    let w = item(&cov, "ha-washer");
    assert_eq!(w["device_id"], washer);
    assert_eq!(w["name"], "Washing machine");
    assert_eq!(w["has_manual"], false);
    let f = item(&cov, "ha-fridge");
    assert_eq!(f["device_id"], Value::Null);
    assert_eq!(f["has_manual"], false);
    let odd = item(&cov, "ha-odd");
    assert_eq!(odd["manufacturer"], Value::Null);
    assert_eq!(odd["area"], Value::Null);
    // Without a manual first.
    assert_eq!(cov["devices"][3]["id"], "ha-dishwasher");

    // Create a device from the unmatched fridge: name, brand, model, area.
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-fridge/create",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let dev = &r.json["device"];
    assert_eq!(dev["name"], "Fridge");
    assert_eq!(dev["model"], "CNsfd 5723");
    assert_eq!(dev["ha_device_id"], "ha-fridge");
    assert_eq!(r.json["location_created"], "Kitchen", "{}", r.text);
    let conn = app.db.connect().unwrap();
    let brand = manualhive_db::brands::get(&conn, dev["brand_id"].as_i64().unwrap()).unwrap();
    assert_eq!(brand.name, "Liebherr");
    let loc = manualhive_db::locations::get(&conn, dev["location_id"].as_i64().unwrap()).unwrap();
    assert_eq!(loc.name, "Kitchen");
    // Twice: refused.
    let again = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-fridge/create",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.text);
    // A device that Home Assistant does not have: 404, nothing created.
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-nope/create",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/bad%20id/create",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);

    // Link the washer's HA device to another existing device instead.
    let r = app
        .ok(
            Method::POST,
            "/api/home-assistant/devices/ha-washer/link",
            &app.editor,
            Some(json!({"device_id": old_fridge})),
        )
        .await;
    assert_eq!(r["ha_device_id"], "ha-washer");
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-washer/link",
            &app.editor,
            Some(json!({"device_id": washer})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-nope/link",
            &app.editor,
            Some(json!({"device_id": washer})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Readers cannot create or link.
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-fridge/create",
            &app.reader,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let cov = app
        .ok(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    let w = item(&cov, "ha-washer");
    assert_eq!(w["device_id"], old_fridge);
    assert_eq!(w["matched"], "linked");
    let f = item(&cov, "ha-fridge");
    assert_eq!(f["matched"], "linked");

    // Unlink.
    let r = app
        .ok(
            Method::DELETE,
            &format!("/api/devices/{old_fridge}/home-assistant"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r["ha_device_id"], Value::Null);

    // Only the two list commands were ever sent: nothing written.
    let cmds = seen.lock().unwrap().clone();
    assert!(
        cmds.iter().all(|c| matches!(
            c.as_str(),
            "auth" | "config/device_registry/list" | "config/area_registry/list"
        )),
        "{cmds:?}"
    );
    // Ledger: one entry per session, the WebSocket URL, no token.
    let ledger = app.ledger();
    assert!(!ledger.is_empty());
    for e in &ledger {
        assert_eq!(e.feature, "integrations");
        assert_eq!(e.status, Some(101), "{e:?}");
        assert_eq!(
            e.url.as_deref(),
            Some(format!("{}/api/websocket", url.replace("http", "ws")).as_str())
        );
        assert!(!format!("{e:?}").contains(HA_TOKEN));
    }
    let text = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    // (The log is shared by every test of this file; none may log the
    // token.)
    assert!(
        text.contains("Home Assistant device registry read") && text.contains("2026.12.1"),
        "{text}"
    );
    assert!(!text.contains(HA_TOKEN), "token in the log");
}

/// The log of every test in this file (a process-wide subscriber: scoped
/// ones race with the callsite cache when tests run in parallel).
fn captured_log() -> Arc<Mutex<Vec<u8>>> {
    static LOG: std::sync::OnceLock<Arc<Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = log.clone();
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(move || LogWriter(sink.clone()))
                .finish(),
        )
        .unwrap();
        log
    })
    .clone()
}

#[derive(Clone)]
struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn auth_failure_is_reported_without_the_token() {
    let log = captured_log();
    let app = app_with(None);
    let url = Fake {
        token: "another-token".into(),
        // A hostile server echoing the token must not get it shown.
        invalid_message: format!("bad token {HA_TOKEN}"),
        ..Fake::new()
    }
    .start()
    .await;
    app.connect(&url).await;
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text);
    assert!(r.text.contains("auth_invalid"), "{}", r.text);
    assert!(!r.text.contains(HA_TOKEN), "{}", r.text);
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 1);
    assert!(ledger[0].error.as_deref().unwrap().contains("auth_invalid"));
    assert!(!format!("{:?}", ledger[0]).contains(HA_TOKEN));
    let text = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    assert!(!text.contains(HA_TOKEN), "token in the log");
}

#[tokio::test]
async fn a_huge_message_is_refused() {
    let _ = captured_log();
    let app = app_with(Some(64 * 1024));
    let url = Fake {
        huge: Some(200 * 1024),
        ..Fake::new()
    }
    .start()
    .await;
    app.connect(&url).await;
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text);
    assert!(r.text.contains("64 KiB"), "{}", r.text);
    // A normal registry fits.
    let url = Fake::new().start().await;
    app.ok(
        Method::PUT,
        "/api/settings/home-assistant",
        &app.admin,
        Some(json!({"url": url, "token": HA_TOKEN})),
    )
    .await;
    let cov = app
        .ok(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(cov["total"], 4);
}

#[tokio::test]
async fn unreachable_and_refused_addresses() {
    let _ = captured_log();
    let app = app_with(None);
    // Nothing listens there.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    app.connect(&format!("http://127.0.0.1:{port}")).await;
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text);
    // A cloud metadata address stays refused, even as the admin's server.
    app.ok(
        Method::PUT,
        "/api/settings/home-assistant",
        &app.admin,
        Some(json!({"url": "http://169.254.169.254", "token": HA_TOKEN})),
    )
    .await;
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    assert_eq!(r.json["error"], "blocked_url");
    // Not configured.
    app.ok(
        Method::PUT,
        "/api/settings/home-assistant",
        &app.admin,
        Some(json!({"url": "", "token": ""})),
    )
    .await;
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json["error"], "not_configured");
}

async fn coverage_reply(app: &App) -> (StatusCode, String) {
    let r = app
        .call(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    (r.status, r.text)
}

#[tokio::test]
async fn slow_silent_and_ping_flooding_servers() {
    let _ = captured_log();
    let app = app_with_timeout(None, Some(Duration::from_secs(2)));

    // Slow but within the session timeout: read.
    let url = Fake {
        delay: Some(Duration::from_millis(300)),
        ..Fake::new()
    }
    .start()
    .await;
    app.connect(&url).await;
    let (status, text) = coverage_reply(&app).await;
    assert_eq!(status, StatusCode::OK, "{text}");

    // Too slow: the whole session is bounded.
    let url = Fake {
        delay: Some(Duration::from_secs(5)),
        ..Fake::new()
    }
    .start()
    .await;
    app.connect(&url).await;
    let started = std::time::Instant::now();
    let (status, text) = coverage_reply(&app).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{text}");
    assert!(text.contains("did not answer within 2 s"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(4));

    // Never answers `auth`.
    let url = Fake {
        silent: true,
        ..Fake::new()
    }
    .start()
    .await;
    app.connect(&url).await;
    let started = std::time::Instant::now();
    let (status, text) = coverage_reply(&app).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{text}");
    assert!(started.elapsed() < Duration::from_secs(4));

    // Pings and nothing else: refused after a bounded number of frames.
    let url = Fake {
        ping_flood: true,
        ..Fake::new()
    }
    .start()
    .await;
    app.connect(&url).await;
    let (status, text) = coverage_reply(&app).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{text}");
    assert!(text.contains("too many messages"), "{text}");
    for e in app.ledger() {
        assert!(!format!("{e:?}").contains(HA_TOKEN));
    }
}

#[tokio::test]
async fn linking_never_silently_replaces_a_link() {
    let _ = captured_log();
    let app = app_with(None);
    let url = Fake::new().start().await;
    app.connect(&url).await;
    let fridge = app.device("Fridge", Some("Liebherr"), None, false);
    let path = |ha: &str| format!("/api/home-assistant/devices/{ha}/link");
    let d = app
        .ok(
            Method::POST,
            &path("ha-fridge"),
            &app.editor,
            Some(json!({"device_id": fridge})),
        )
        .await;
    assert_eq!(d["ha_device_id"], "ha-fridge");
    // Linking the same pair again is fine.
    app.ok(
        Method::POST,
        &path("ha-fridge"),
        &app.editor,
        Some(json!({"device_id": fridge})),
    )
    .await;
    // Another HA device for the same device: 409, the link is kept.
    let r = app
        .call(
            Method::POST,
            &path("ha-odd"),
            &app.editor,
            Some(json!({"device_id": fridge})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert!(r.text.contains("already linked"), "{}", r.text);
    let conn = app.db.connect().unwrap();
    assert_eq!(
        manualhive_db::devices::get(&conn, fridge)
            .unwrap()
            .ha_device_id
            .as_deref(),
        Some("ha-fridge")
    );
    // Asked for explicitly: replaced.
    let d = app
        .ok(
            Method::POST,
            &path("ha-odd"),
            &app.editor,
            Some(json!({"device_id": fridge, "replace": true})),
        )
        .await;
    assert_eq!(d["ha_device_id"], "ha-odd");
    // A second device cannot take an HA device that is already linked.
    let other = app.device("Other", None, None, false);
    let r = app
        .call(
            Method::POST,
            &path("ha-odd"),
            &app.editor,
            Some(json!({"device_id": other, "replace": true})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
}

/// A Home Assistant device already
/// linked to a device of a space the caller cannot see is not named:
/// creating or linking answers 409 `stored_elsewhere` without the id.
#[tokio::test]
async fn a_home_assistant_device_of_another_space_is_not_named() {
    let _ = captured_log();
    let app = app_with(None);
    let url = Fake::new().start().await;
    app.connect(&url).await;
    let fridge = app.device("Fridge", Some("Liebherr"), None, false);
    let hanna = {
        let conn = app.db.connect().unwrap();
        let flat = manualhive_db::spaces::create(&conn, "Holiday flat")
            .unwrap()
            .id;
        conn.execute(
            "UPDATE devices SET space_id = ?1 WHERE id = ?2",
            (flat, fridge),
        )
        .unwrap();
        manualhive_db::integrations::set_device_ha(&conn, fridge, Some("ha-fridge")).unwrap();
        token(&app.db, "hanna", manualhive_core::Role::Editor)
    };
    let kettle = app.device("Kettle", None, None, false);
    for (path, body) in [
        ("/api/home-assistant/devices/ha-fridge/create", json!({})),
        (
            "/api/home-assistant/devices/ha-fridge/link",
            json!({"device_id": kettle}),
        ),
    ] {
        let r = app.call(Method::POST, path, &hanna, Some(body)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{path}: {}", r.text);
        assert_eq!(r.json["error"], "stored_elsewhere", "{}", r.text);
        assert!(!r.text.contains(&fridge.to_string()), "{}", r.text);
    }
    // Admins see every space: the device is named.
    let r = app
        .call(
            Method::POST,
            "/api/home-assistant/devices/ha-fridge/create",
            &app.admin,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert!(r.text.contains(&format!("device {fridge}")), "{}", r.text);
}
