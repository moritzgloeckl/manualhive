//! Home Assistant Ingress sign-in through the real router: the
//! add-on option turns on the trusted-header mode for the Supervisor proxy
//! (172.30.32.2) and Home Assistant's `X-Remote-User-Name` header. Off by
//! default; mapped to existing accounts; auto-provisioning only when asked
//! (never the first account); turning it off respects the lock-out guard
//! and leaves a hand-made trusted-header setup alone.

mod signin_common;

use axum::http::StatusCode;
use manualhive_core::Role;
use manualhive_core::config::IpNet;
use manualhive_server::signin::ha_ingress::{self, Outcome};
use serde_json::json;
use signin_common::{App, Req, app_with};

const SUPERVISOR: &str = "172.30.32.2";

fn as_ha(name: &str) -> Req {
    Req::get("/api/me")
        .from(SUPERVISOR)
        .header("X-Remote-User-Id", "8f2c0a")
        .header("X-Remote-User-Name", name)
        .header("X-Remote-User-Display-Name", "Paul Example")
}

fn apply(app: &App, want: Option<bool>, provision: bool) -> Outcome {
    let mut conn = app.db.connect().unwrap();
    ha_ingress::apply(
        &mut conn,
        want,
        provision,
        &app.state.config.trusted_proxies,
    )
    .unwrap()
}

#[tokio::test]
async fn off_by_default_then_signs_in_the_ha_user() {
    let app = app_with(&[SUPERVISOR]);
    let (_, admin) = app.user("admin", Role::Admin);
    app.user("paul", Role::Editor);

    // Off by default: the headers mean nothing.
    assert_eq!(
        app.send(as_ha("paul")).await.status,
        StatusCode::UNAUTHORIZED
    );
    // No option given: nothing changes.
    assert_eq!(apply(&app, None, false), Outcome::Unchanged);
    assert_eq!(
        app.send(as_ha("paul")).await.status,
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        apply(&app, Some(true), false),
        Outcome::Enabled {
            auto_provision: false
        }
    );
    assert_eq!(apply(&app, Some(true), false), Outcome::Unchanged);
    let r = app.send(as_ha("paul")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["user"]["username"], "paul");
    assert_eq!(
        r.json["user"]["role"], "editor",
        "the account keeps its role"
    );
    assert_eq!(r.json["auth"]["method"], "trusted_header");
    assert!(r.set_cookie("mh_session").is_none());

    // The settings show it (admins can see what the add-on did).
    let s = app
        .send(Req::get("/api/settings/sign-in").bearer(&admin))
        .await;
    assert_eq!(s.json["trusted_header"]["enabled"], true);
    assert_eq!(
        s.json["trusted_header"]["user_header"],
        "x-remote-user-name"
    );
    assert_eq!(
        s.json["trusted_header"]["name_header"],
        "x-remote-user-display-name"
    );

    // Unknown Home Assistant users are ignored without auto-provisioning.
    assert_eq!(
        app.send(as_ha("guest")).await.status,
        StatusCode::UNAUTHORIZED
    );
    // Only from the Supervisor: another add-on on the same network, or a
    // forged forwarding header, gets nothing.
    for peer in ["172.30.32.5", "172.30.33.1", "192.168.1.20"] {
        let r = app
            .send(
                Req::get("/api/me")
                    .from(peer)
                    .header("x-forwarded-for", SUPERVISOR)
                    .header("X-Remote-User-Name", "paul"),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{peer}");
    }
    // Writes need the CSRF header as for cookies.
    let r = app
        .send(
            Req::post("/api/locations", json!({"name": "Garage"}))
                .from(SUPERVISOR)
                .header("X-Remote-User-Name", "paul"),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .send(
            Req::post("/api/locations", json!({"name": "Garage"}))
                .from(SUPERVISOR)
                .header("X-Remote-User-Name", "paul")
                .csrf(),
        )
        .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.json);

    // Auto-provisioning when the option says so: the default role.
    assert_eq!(
        apply(&app, Some(true), true),
        Outcome::Enabled {
            auto_provision: true
        }
    );
    let r = app.send(as_ha("guest")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["user"]["role"], "reader");
    assert_eq!(r.json["user"]["display_name"], "Paul Example");

    // Off again.
    assert_eq!(apply(&app, Some(false), false), Outcome::Disabled);
    assert_eq!(
        app.send(as_ha("paul")).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(apply(&app, Some(false), false), Outcome::Unchanged);
}

#[tokio::test]
async fn needs_the_supervisor_as_trusted_proxy() {
    let app = app_with(&[]);
    app.user("admin", Role::Admin);
    assert_eq!(apply(&app, Some(true), false), Outcome::NoTrustedProxy);
    let app = app_with(&["10.0.0.0/24"]);
    app.user("admin", Role::Admin);
    assert_eq!(apply(&app, Some(true), false), Outcome::NoTrustedProxy);
    // The add-on network as a whole also covers it.
    let app = app_with(&["172.30.32.0/23"]);
    app.user("admin", Role::Admin);
    assert!(matches!(
        apply(&app, Some(true), false),
        Outcome::Enabled { .. }
    ));
    assert!(IpNet::parse("172.30.32.0/23").is_some());
}

#[tokio::test]
async fn turning_it_off_never_locks_the_admins_out() {
    let app = app_with(&[SUPERVISOR]);
    // The only admin signs in through Home Assistant (no password).
    app.external_user("paul", Role::Admin);
    assert!(matches!(
        apply(&app, Some(true), false),
        Outcome::Enabled { .. }
    ));
    let r = app.send(as_ha("paul")).await;
    assert_eq!(r.json["user"]["role"], "admin");
    assert_eq!(apply(&app, Some(false), false), Outcome::KeptOn);
    assert_eq!(app.send(as_ha("paul")).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_hand_made_trusted_header_setup_is_left_alone() {
    let app = app_with(&[SUPERVISOR]);
    let (_, admin) = app.user("admin", Role::Admin);
    app.user("paul", Role::Editor);
    let r = app
        .put_sign_in(
            &admin,
            json!({"trusted_header": {"enabled": true, "user_header": "remote-user"}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(apply(&app, Some(false), false), Outcome::Unchanged);
    let r = app
        .send(
            Req::get("/api/me")
                .from(SUPERVISOR)
                .header("remote-user", "paul"),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn the_first_account_is_never_provisioned() {
    let app = app_with(&[SUPERVISOR]);
    assert!(matches!(
        apply(&app, Some(true), true),
        Outcome::Enabled { .. }
    ));
    let r = app.send(as_ha("paul")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let setup = app.send(Req::get("/api/setup")).await;
    assert_eq!(setup.json["needs_setup"], true, "{}", setup.json);
}

/// Recovery actions stay as an audit record after the startup
/// warning, and admins can read them (readers cannot).
#[tokio::test]
async fn recovery_actions_are_an_admin_readable_audit_record() {
    let app = app_with(&[]);
    let (_, admin) = app.user("admin", Role::Admin);
    let (_, reader) = app.user("rd", Role::Reader);
    let r = app
        .send(Req::get("/api/settings/sign-in/recovery").bearer(&admin))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json, json!([]));

    manualhive_server::signin::recovery::reset_password(&app.db, "admin").unwrap();
    manualhive_server::signin::recovery::enable_password_login(&app.db).unwrap();
    // The startup report marks them reported but keeps them.
    let fresh =
        manualhive_server::signin::recovery::take_notices(&mut app.db.connect().unwrap()).unwrap();
    assert_eq!(fresh.len(), 2);
    let r = app
        .send(Req::get("/api/settings/sign-in/recovery").bearer(&admin))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let list = r.json.as_array().unwrap();
    assert_eq!(list.len(), 2, "{}", r.json);
    // Newest first.
    assert_eq!(list[1]["username"], "admin");
    assert!(
        list.iter()
            .all(|n| n["reported"] == true && n["at"].is_string())
    );
    assert!(!r.json.to_string().contains("password\":"), "{}", r.json);

    let r = app
        .send(Req::get("/api/settings/sign-in/recovery").bearer(&reader))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app.send(Req::get("/api/settings/sign-in/recovery")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}
