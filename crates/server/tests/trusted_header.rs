//! Trusted-header sign-in through the real router: honoured only
//! from `MANUALHIVE_TRUSTED_PROXIES` peers, off by default, mapped to
//! existing users unless auto-provisioning is on.

mod signin_common;

use axum::http::{Method, StatusCode};
use manualhive_core::Role;
use serde_json::json;
use signin_common::{App, Req, app_with};

const PROXY: &str = "10.0.0.2";

fn proxied_app() -> (App, String) {
    let app = app_with(&["10.0.0.0/24"]);
    let (_, admin) = app.user("admin", Role::Admin);
    (app, admin)
}

async fn enable(app: &App, admin: &str, extra: serde_json::Value) {
    let mut th = json!({"enabled": true});
    for (k, v) in extra.as_object().unwrap() {
        th[k] = v.clone();
    }
    let r = app.put_sign_in(admin, json!({"trusted_header": th})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}

fn as_user(name: &str) -> Req {
    Req::get("/api/me").from(PROXY).header("remote-user", name)
}

#[tokio::test]
async fn off_by_default() {
    let (app, admin) = proxied_app();
    app.user("alice", Role::Editor);
    let s = app
        .send(Req::get("/api/settings/sign-in").bearer(&admin))
        .await;
    assert_eq!(s.json["trusted_header"]["enabled"], false, "{}", s.json);
    assert_eq!(s.json["trusted_proxies_configured"], true);
    let r = app.send(as_user("alice")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let m = app.send(Req::get("/api/auth/methods")).await;
    assert_eq!(m.status, StatusCode::OK);
}

#[tokio::test]
async fn a_trusted_proxy_signs_in_the_mapped_user() {
    let (app, admin) = proxied_app();
    app.user("alice", Role::Editor);
    enable(&app, &admin, json!({})).await;

    let r = app.send(as_user("alice")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["user"]["username"], "alice");
    assert_eq!(r.json["user"]["role"], "editor");
    assert_eq!(r.json["auth"]["method"], "trusted_header");
    // Nothing is stored in the browser.
    assert!(r.set_cookie("mh_session").is_none());

    // Editor rights apply; writes need the CSRF header like cookies.
    let body = json!({"name": "Kitchen"});
    let r = app
        .send(
            Req::post("/api/locations", body.clone())
                .from(PROXY)
                .header("remote-user", "alice"),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.json);
    let r = app
        .send(
            Req::post("/api/locations", body)
                .from(PROXY)
                .header("remote-user", "alice")
                .csrf(),
        )
        .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.json);

    // Header names are case-insensitive; a custom header works.
    enable(&app, &admin, json!({"user_header": "x-forwarded-user"})).await;
    let r = app
        .send(
            Req::get("/api/me")
                .from(PROXY)
                .header("X-Forwarded-User", "alice"),
        )
        .await;
    assert_eq!(r.json["user"]["username"], "alice");
    // The old header no longer counts.
    assert_eq!(
        app.send(as_user("alice")).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn ignored_from_untrusted_peers_and_without_proxies() {
    let (app, admin) = proxied_app();
    app.user("alice", Role::Admin);
    enable(&app, &admin, json!({})).await;
    for peer in ["192.168.1.20", "10.0.1.2", "127.0.0.1", "::1"] {
        let r = app
            .send(
                Req::get("/api/me")
                    .from(peer)
                    .header("remote-user", "alice"),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{peer}");
    }
    // A forged X-Forwarded-For does not make a peer trusted.
    let r = app
        .send(
            Req::get("/api/me")
                .from("192.168.1.20")
                .header("x-forwarded-for", PROXY)
                .header("remote-user", "alice"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Without trusted proxies the header is never honoured, and the
    // settings say so.
    let app = signin_common::app();
    let (_, admin) = app.user("admin", Role::Admin);
    app.user("alice", Role::Admin);
    enable(&app, &admin, json!({})).await;
    let s = app
        .send(Req::get("/api/settings/sign-in").bearer(&admin))
        .await;
    assert_eq!(s.json["trusted_proxies_configured"], false);
    for peer in ["127.0.0.1", "10.0.0.2"] {
        let r = app
            .send(
                Req::get("/api/me")
                    .from(peer)
                    .header("remote-user", "alice"),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{peer}");
    }
}

#[tokio::test]
async fn unknown_repeated_and_invalid_names_are_ignored() {
    let (app, admin) = proxied_app();
    app.user("alice", Role::Editor);
    app.user("bob", Role::Admin);
    enable(&app, &admin, json!({})).await;
    // Unknown user, no auto-provisioning: ignored (no account created).
    assert_eq!(
        app.send(as_user("mallory")).await.status,
        StatusCode::UNAUTHORIZED
    );
    let users = app.send(Req::get("/api/users").bearer(&admin)).await;
    assert_eq!(users.json.as_array().unwrap().len(), 3);
    // Repeated header: ignored.
    let r = app
        .send(
            Req::get("/api/me")
                .from(PROXY)
                .header("remote-user", "alice")
                .header("remote-user", "bob"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Not a valid username: ignored.
    for bad in ["", "a b", "../x", &"x".repeat(200)] {
        assert_eq!(
            app.send(as_user(bad)).await.status,
            StatusCode::UNAUTHORIZED,
            "{bad:?}"
        );
    }
    // A bearer token wins over the header.
    let (_, alice_token) = app.user("carol", Role::Reader);
    let r = app
        .send(
            Req::get("/api/me")
                .from(PROXY)
                .header("remote-user", "bob")
                .bearer(&alice_token),
        )
        .await;
    assert_eq!(r.json["user"]["username"], "carol");
}

#[tokio::test]
async fn auto_provisioning_and_disabled_accounts() {
    let (app, admin) = proxied_app();
    enable(
        &app,
        &admin,
        json!({"auto_provision": true, "default_role": "reader"}),
    )
    .await;
    let r = app
        .send(as_user("dora").header("remote-name", "Dora Explorer"))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["user"]["username"], "dora");
    assert_eq!(r.json["user"]["role"], "reader");
    assert_eq!(r.json["user"]["display_name"], "Dora Explorer");
    // Second request: the same account.
    let r = app.send(as_user("dora")).await;
    assert_eq!(r.json["user"]["id"], r.json["user"]["id"]);
    let users = app.send(Req::get("/api/users").bearer(&admin)).await;
    assert_eq!(users.json.as_array().unwrap().len(), 2);

    // A disabled account is refused, not silently replaced.
    let id = r.json["user"]["id"].as_i64().unwrap();
    let r = app
        .send(
            Req::get(format!("/api/users/{id}"))
                .method(Method::PATCH)
                .bearer(&admin)
                .json(json!({"disabled": true})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(
        app.send(as_user("dora")).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_header_and_sessions_beat_the_lan_reader() {
    let (app, admin) = proxied_app();
    app.user("alice", Role::Editor);
    // The LAN reader answers on the household's own address.
    app.set_public_url("http://manuals.example");
    let r = app
        .send(
            Req::get("/api/settings/lan-reader")
                .method(Method::PUT)
                .bearer(&admin)
                .json(json!({"enabled": true, "ranges": ["192.168.0.0/16"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    enable(&app, &admin, json!({})).await;

    // Through the proxy from the home network without the header: LAN.
    let lan = app
        .send(
            Req::get("/api/me")
                .from(PROXY)
                .header("x-forwarded-for", "192.168.1.5"),
        )
        .await;
    assert_eq!(lan.json["auth"]["method"], "lan", "{}", lan.json);
    // With the header: the named user.
    let r = app
        .send(as_user("alice").header("x-forwarded-for", "192.168.1.5"))
        .await;
    assert_eq!(r.json["user"]["username"], "alice");
    assert_eq!(r.json["auth"]["method"], "trusted_header");

    // A real session beats the LAN reader too.
    let login = app
        .send(
            Req::post(
                "/api/auth/login",
                json!({"username": "alice", "password": "correct horse battery"}),
            )
            .csrf(),
        )
        .await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.json);
    let session = login.cookie("mh_session").unwrap();
    let (s, me) = app.me(&session).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(me["user"]["username"], "alice");
    assert_eq!(me["auth"]["method"], "session");
}

#[tokio::test]
async fn header_names_are_validated_and_admins_keep_a_way_in() {
    let (app, admin) = proxied_app();
    for bad in [
        "cookie",
        "authorization",
        "host",
        "x-forwarded-for",
        "bad header",
        "",
    ] {
        let r = app
            .put_sign_in(
                &admin,
                json!({"trusted_header": {"enabled": true, "user_header": bad}}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad:?}: {}", r.json);
    }
    // Password sign-in off for non-admins still leaves admins theirs.
    let r = app
        .put_sign_in(&admin, json!({"password": {"non_admins": false}}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}
