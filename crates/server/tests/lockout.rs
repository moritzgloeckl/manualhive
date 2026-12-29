//! The admin lock-out guard: every change that can take away an
//! admin's last way in is refused with 409 inside the same transaction:
//! sign-in settings, passkey deletion, unlinking an identity, the public
//! URL (passkey relying party, OIDC redirect URI), the outbound `sign_in`
//! switch and user role changes / disabling / deletion. Only ways in that
//! actually work count: an identity of the configured, enabled provider, a
//! passkey of the current relying party, the trusted header only behind a
//! configured proxy.

mod signin_common;

use axum::http::{Method, StatusCode};
use manualhive_core::Role;
use serde_json::{Value, json};
use signin_common::{App, Req, app, app_with};

const ISSUER: &str = "https://id.example";

fn oidc() -> Value {
    json!({"enabled": true, "name": "IdP", "issuer": ISSUER, "client_id": "c"})
}

fn passkey(app: &App, user_id: i64, rp_id: &str) -> i64 {
    let conn = app.db.connect().unwrap();
    manualhive_db::passkeys::create(
        &conn,
        user_id,
        "Key",
        &manualhive_server::auth::random_hex(16),
        "{}",
        false,
        rp_id,
    )
    .unwrap()
    .id
}

fn identity(app: &App, user_id: i64, issuer: &str) -> i64 {
    let conn = app.db.connect().unwrap();
    manualhive_db::identities::link(&conn, user_id, issuer, "root", None)
        .unwrap()
        .id
}

/// The only admin, without a password, and OIDC switched on.
async fn setup() -> (App, i64, String) {
    let app = app();
    app.set_public_url("https://manuals.example");
    let (id, token) = app.external_user("root", Role::Admin);
    let r = app.put_sign_in(&token, json!({"oidc": oidc()})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    (app, id, token)
}

fn conflict(r: &signin_common::Res) {
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
    let code = r.json["error"].as_str().unwrap();
    assert!(
        code == "would_lock_out" || code == "last_sign_in_method",
        "{code}"
    );
}

#[tokio::test]
async fn switching_oidc_off_then_deleting_the_last_passkey_is_refused() {
    // The reviewer's reproduction: one passkey and one identity.
    let (app, id, token) = setup().await;
    let key = passkey(&app, id, "manuals.example");
    identity(&app, id, ISSUER);
    // OIDC off: the passkey still works, so this is fine ...
    let r = app.put_sign_in(&token, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    // ... but the identity no longer counts, so the passkey is the last way in.
    let r = app
        .send(
            Req::get(format!("/api/me/passkeys/{key}"))
                .method(Method::DELETE)
                .bearer(&token),
        )
        .await;
    conflict(&r);
    assert_eq!(
        manualhive_db::passkeys::count_for_rp(&app.db.connect().unwrap(), id, "manuals.example")
            .unwrap(),
        1,
        "rolled back"
    );
}

#[tokio::test]
async fn unlinking_the_last_identity_is_refused() {
    let (app, id, token) = setup().await;
    let ident = identity(&app, id, ISSUER);
    let r = app
        .send(
            Req::get(format!("/api/me/identities/{ident}"))
                .method(Method::DELETE)
                .bearer(&token),
        )
        .await;
    conflict(&r);
    // With a passkey as well, unlinking is fine.
    passkey(&app, id, "manuals.example");
    let r = app
        .send(
            Req::get(format!("/api/me/identities/{ident}"))
                .method(Method::DELETE)
                .bearer(&token),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.json);
}

#[tokio::test]
async fn an_identity_of_another_issuer_does_not_count() {
    let (app, id, token) = setup().await;
    identity(&app, id, ISSUER);
    let mut other = oidc();
    other["issuer"] = json!("https://other.example");
    let r = app.put_sign_in(&token, json!({"oidc": other})).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
    assert_eq!(r.json["error"], "would_lock_out");
    let r = app.put_sign_in(&token, json!({})).await;
    assert_eq!(r.json["error"], "would_lock_out");
}

#[tokio::test]
async fn moving_the_public_url_to_another_host_is_refused_for_a_passkey_only_admin() {
    let (app, id, token) = setup().await;
    passkey(&app, id, "manuals.example");
    let put = |url: Value| {
        Req::get("/api/settings/public-url")
            .method(Method::PUT)
            .bearer(&token)
            .json(json!({ "public_base_url": url }))
    };
    for url in [json!("https://elsewhere.example"), Value::Null] {
        let r = app.send(put(url)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
        assert_eq!(r.json["error"], "would_lock_out");
    }
    // Same host under a prefix keeps the relying party.
    let r = app
        .send(put(json!("https://manuals.example/manuals")))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}

#[tokio::test]
async fn a_passkey_of_another_relying_party_does_not_count() {
    let (app, id, token) = setup().await;
    passkey(&app, id, "old.example");
    identity(&app, id, ISSUER);
    let r = app.put_sign_in(&token, json!({})).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
}

#[tokio::test]
async fn switching_outbound_sign_in_off_is_refused_for_an_identity_only_admin() {
    let (app, id, token) = setup().await;
    identity(&app, id, ISSUER);
    let put = |on: bool| {
        Req::get("/api/settings/outbound")
            .method(Method::PUT)
            .bearer(&token)
            .json(json!({"features": {"sign_in": on}}))
    };
    let r = app.send(put(false)).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
    assert_eq!(r.json["error"], "would_lock_out");
    passkey(&app, id, "manuals.example");
    let r = app.send(put(false)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}

#[tokio::test]
async fn demoting_disabling_or_deleting_the_only_admin_with_a_way_in_is_refused() {
    let (app, _, token) = setup().await;
    // A second admin who can actually sign in (a passkey); `root` cannot.
    let (other, _) = app.external_user("keeper", Role::Admin);
    passkey(&app, other, "manuals.example");
    let patch = |body: Value| {
        Req::get(format!("/api/users/{other}"))
            .method(Method::PATCH)
            .bearer(&token)
            .json(body)
    };
    for body in [json!({"role": "editor"}), json!({"disabled": true})] {
        let r = app.send(patch(body)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
        assert_eq!(r.json["error"], "would_lock_out");
    }
    let r = app
        .send(
            Req::get(format!("/api/users/{other}"))
                .method(Method::DELETE)
                .bearer(&token),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
    // Harmless edits still work.
    let r = app.send(patch(json!({"display_name": "Keeper"}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}

#[tokio::test]
async fn the_trusted_header_counts_only_behind_a_configured_proxy() {
    let header_on = json!({"trusted_header": {"enabled": true}});
    // Without trusted proxies the header is ignored, so it is no way in.
    let (app, id, token) = setup().await;
    identity(&app, id, ISSUER);
    let r = app.put_sign_in(&token, header_on.clone()).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);

    // Behind a configured proxy it is a way in.
    let app = app_with(&["10.0.0.0/8"]);
    app.set_public_url("https://manuals.example");
    let (id, token) = app.external_user("root", Role::Admin);
    let r = app.put_sign_in(&token, json!({"oidc": oidc()})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    identity(&app, id, ISSUER);
    let r = app.put_sign_in(&token, header_on).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    // Now the header is the only way in: switching it off is refused.
    let r = app.put_sign_in(&token, json!({})).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.json);
}
