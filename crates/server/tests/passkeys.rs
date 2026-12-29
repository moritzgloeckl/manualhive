//! Passkeys end to end through the real router and the real
//! `webauthn-rs` verification, with a small software authenticator:
//! ECDSA P-256 keys (ring), hand-encoded CBOR, "none" attestation, a
//! signature counter and user verification.

mod signin_common;

use axum::http::{Method, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use manualhive_core::Role;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use signin_common::{App, Req, app};

const ORIGIN: &str = "https://manuals.example";

// ------------------------------------------------------------- CBOR --

fn cbor_head(out: &mut Vec<u8>, major: u8, n: u64) {
    let m = major << 5;
    match n {
        0..=23 => out.push(m | n as u8),
        24..=0xff => out.extend([m | 24, n as u8]),
        0x100..=0xffff => {
            out.push(m | 25);
            out.extend((n as u16).to_be_bytes());
        }
        _ => {
            out.push(m | 26);
            out.extend((n as u32).to_be_bytes());
        }
    }
}

enum C<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    Text(&'a str),
    Map(Vec<(C<'a>, C<'a>)>),
}

fn cbor(v: &C, out: &mut Vec<u8>) {
    match v {
        C::Int(i) if *i >= 0 => cbor_head(out, 0, *i as u64),
        C::Int(i) => cbor_head(out, 1, (-1 - *i) as u64),
        C::Bytes(b) => {
            cbor_head(out, 2, b.len() as u64);
            out.extend_from_slice(b);
        }
        C::Text(t) => {
            cbor_head(out, 3, t.len() as u64);
            out.extend_from_slice(t.as_bytes());
        }
        C::Map(entries) => {
            cbor_head(out, 5, entries.len() as u64);
            for (k, v) in entries {
                cbor(k, out);
                cbor(v, out);
            }
        }
    }
}

// ---------------------------------------------- software authenticator --

/// One discoverable credential on a software authenticator. `Clone` makes
/// a cloned authenticator (same key, same counter).
#[derive(Clone)]
struct Authenticator {
    pkcs8: Vec<u8>,
    cred_id: Vec<u8>,
    user_handle: Vec<u8>,
    counter: u32,
    origin: String,
}

impl Authenticator {
    fn key(&self) -> EcdsaKeyPair {
        EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_ASN1_SIGNING,
            &self.pkcs8,
            &SystemRandom::new(),
        )
        .unwrap()
    }

    fn client_data(&self, kind: &str, challenge: &str) -> Vec<u8> {
        json!({
            "type": kind,
            "challenge": challenge,
            "origin": self.origin,
            "crossOrigin": false,
        })
        .to_string()
        .into_bytes()
    }

    /// `navigator.credentials.create()` for the server's options.
    fn create(options: &Value) -> (Authenticator, Value) {
        let pk = &options["publicKey"];
        let rp_id = pk["rp"]["id"].as_str().unwrap();
        assert_eq!(rp_id, "manuals.example");
        assert!(
            pk["pubKeyCredParams"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["alg"] == -7),
            "ES256 is offered"
        );
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .unwrap()
            .as_ref()
            .to_vec();
        let mut cred_id = vec![0u8; 32];
        getrandom::fill(&mut cred_id).unwrap();
        let auth = Authenticator {
            pkcs8,
            cred_id,
            user_handle: B64.decode(pk["user"]["id"].as_str().unwrap()).unwrap(),
            counter: 1,
            origin: ORIGIN.into(),
        };
        let point = auth.key().public_key().as_ref().to_vec();
        assert_eq!(point.len(), 65);
        let mut cose = Vec::new();
        cbor(
            &C::Map(vec![
                (C::Int(1), C::Int(2)),
                (C::Int(3), C::Int(-7)),
                (C::Int(-1), C::Int(1)),
                (C::Int(-2), C::Bytes(&point[1..33])),
                (C::Int(-3), C::Bytes(&point[33..])),
            ]),
            &mut cose,
        );
        let mut auth_data = digest(&SHA256, rp_id.as_bytes()).as_ref().to_vec();
        auth_data.push(0x01 | 0x04 | 0x40); // UP, UV, AT
        auth_data.extend(auth.counter.to_be_bytes());
        auth_data.extend([0u8; 16]); // AAGUID
        auth_data.extend((auth.cred_id.len() as u16).to_be_bytes());
        auth_data.extend(&auth.cred_id);
        auth_data.extend(cose);
        let mut att = Vec::new();
        cbor(
            &C::Map(vec![
                (C::Text("fmt"), C::Text("none")),
                (C::Text("attStmt"), C::Map(vec![])),
                (C::Text("authData"), C::Bytes(&auth_data)),
            ]),
            &mut att,
        );
        let client_data = auth.client_data("webauthn.create", pk["challenge"].as_str().unwrap());
        let id = B64.encode(&auth.cred_id);
        let credential = json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "attestationObject": B64.encode(att),
                "clientDataJSON": B64.encode(client_data),
            },
            "clientExtensionResults": {},
        });
        (auth, credential)
    }

    /// `navigator.credentials.get()`: signs the challenge with the next
    /// counter value.
    fn get(&mut self, options: &Value) -> Value {
        let pk = &options["publicKey"];
        let rp_id = pk["rpId"].as_str().unwrap();
        let allowed = pk["allowCredentials"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !allowed.is_empty() {
            let mine = B64.encode(&self.cred_id);
            assert!(
                allowed.iter().any(|c| c["id"] == mine.as_str()),
                "this credential is allowed: {allowed:?}"
            );
        }
        self.counter += 1;
        let mut auth_data = digest(&SHA256, rp_id.as_bytes()).as_ref().to_vec();
        auth_data.push(0x01 | 0x04); // UP, UV
        auth_data.extend(self.counter.to_be_bytes());
        let client_data = self.client_data("webauthn.get", pk["challenge"].as_str().unwrap());
        let mut signed = auth_data.clone();
        signed.extend(digest(&SHA256, &client_data).as_ref());
        let sig = self
            .key()
            .sign(&SystemRandom::new(), &signed)
            .unwrap()
            .as_ref()
            .to_vec();
        let id = B64.encode(&self.cred_id);
        json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "authenticatorData": B64.encode(auth_data),
                "clientDataJSON": B64.encode(client_data),
                "signature": B64.encode(sig),
                "userHandle": B64.encode(&self.user_handle),
            },
            "clientExtensionResults": {},
        })
    }
}

// ------------------------------------------------------------ helpers --

fn setup() -> App {
    let app = app();
    app.set_public_url(ORIGIN);
    app
}

/// Registers a passkey for the bearer of `token`.
async fn register(
    app: &App,
    token: &str,
    name: &str,
    reader_device: bool,
) -> (Authenticator, Value) {
    let r = app
        .send(
            Req::post(
                "/api/me/passkeys/options",
                json!({"name": name, "reader_device": reader_device}),
            )
            .bearer(token),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let (auth, credential) = Authenticator::create(&r.json["options"]);
    let r = app
        .send(
            Req::post(
                "/api/me/passkeys",
                json!({"ceremony": r.json["ceremony"], "credential": credential}),
            )
            .bearer(token),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);
    (auth, r.json)
}

/// A sign-in challenge (with or without a username).
async fn challenge(app: &App, username: Option<&str>) -> Value {
    let body = match username {
        Some(u) => json!({"username": u}),
        None => json!({}),
    };
    let r = app
        .send(Req::post("/api/auth/passkey/options", body).csrf())
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    r.json
}

async fn sign_in(app: &App, ch: &Value, credential: Value) -> signin_common::Res {
    app.send(
        Req::post(
            "/api/auth/passkey",
            json!({"ceremony": ch["ceremony"], "credential": credential}),
        )
        .csrf(),
    )
    .await
}

// -------------------------------------------------------------- tests --

#[tokio::test]
async fn passkeys_need_a_public_address() {
    let app = app();
    let (_, token) = app.user("alice", Role::Admin);
    let r = app
        .send(Req::post("/api/me/passkeys/options", json!({"name": "Phone"})).bearer(&token))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json["error"], "no_public_url");
    let r = app
        .send(Req::post("/api/auth/passkey/options", json!({})).csrf())
        .await;
    assert_eq!(r.json["error"], "no_public_url");
    let m = app.send(Req::get("/api/auth/methods")).await;
    assert_eq!(m.json["passkeys"], false, "{}", m.json);
}

#[tokio::test]
async fn register_sign_in_rename_and_delete() {
    let app = setup();
    let (_, token) = app.user("alice", Role::Admin);
    let (mut auth, info) = register(&app, &token, "Phone", false).await;
    assert_eq!(info["name"], "Phone");
    assert_eq!(info["reader_device"], false);
    let m = app.send(Req::get("/api/auth/methods")).await;
    assert_eq!(m.json["passkeys"], true, "{}", m.json);

    // The username flow lists the user's credential.
    let ch = challenge(&app, Some("alice")).await;
    assert_eq!(
        ch["options"]["publicKey"]["allowCredentials"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let r = sign_in(&app, &ch, auth.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["user"]["username"], "alice");
    let session = r.cookie("mh_session").expect("a session");
    let me = app.me(&session).await;
    assert_eq!(me.0, StatusCode::OK);
    assert_eq!(me.1["user"]["role"], "admin");

    // The username-less (discoverable) flow.
    let ch = challenge(&app, None).await;
    let allowed = &ch["options"]["publicKey"]["allowCredentials"];
    assert!(allowed.is_null() || allowed.as_array().unwrap().is_empty());
    let r = sign_in(&app, &ch, auth.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);

    // A ceremony is used once.
    let ch = challenge(&app, None).await;
    let cred = auth.get(&ch["options"]);
    assert_eq!(
        sign_in(&app, &ch, cred.clone()).await.status,
        StatusCode::OK
    );
    let again = sign_in(&app, &ch, cred).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(again.json["error"], "ceremony_expired");

    // An unknown username gets the same username-less challenge.
    let ch = challenge(&app, Some("nobody")).await;
    let allowed = &ch["options"]["publicKey"]["allowCredentials"];
    assert!(allowed.is_null() || allowed.as_array().unwrap().is_empty());

    // Listed, renamed (from a full session, with the CSRF header), used.
    let list = app
        .send(Req::get("/api/me/passkeys").session(&session))
        .await;
    assert_eq!(list.json.as_array().unwrap().len(), 1);
    assert!(list.json[0]["last_used_at"].is_number(), "{}", list.json);
    let id = list.json[0]["id"].as_i64().unwrap();
    let path = format!("/api/me/passkeys/{id}");
    let no_csrf = app
        .send(
            Req::get(&path)
                .method(Method::PATCH)
                .session(&session)
                .json(json!({"name": "Old phone"})),
        )
        .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    let renamed = app
        .send(
            Req::get(&path)
                .method(Method::PATCH)
                .session(&session)
                .csrf()
                .json(json!({"name": "Old phone"})),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.json);
    assert_eq!(renamed.json["name"], "Old phone");
    let bad = app
        .send(
            Req::get(&path)
                .method(Method::PATCH)
                .bearer(&token)
                .json(json!({"name": "  "})),
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    // Another user cannot touch it.
    let (_, bob) = app.user("bob", Role::Editor);
    let r = app
        .send(Req::get(&path).method(Method::DELETE).bearer(&bob))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Deleted (alice still has her password); it no longer signs in.
    let r = app
        .send(Req::get(&path).method(Method::DELETE).bearer(&token))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, auth.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json["error"], "passkey_rejected");
}

#[tokio::test]
async fn several_passkeys_per_user() {
    let app = setup();
    let (_, token) = app.user("alice", Role::Editor);
    let (mut a, _) = register(&app, &token, "Phone", false).await;
    let (mut b, _) = register(&app, &token, "Laptop", false).await;
    let list = app.send(Req::get("/api/me/passkeys").bearer(&token)).await;
    let names: Vec<_> = list
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    let ch = challenge(&app, Some("alice")).await;
    assert_eq!(
        ch["options"]["publicKey"]["allowCredentials"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        sign_in(&app, &ch, a.get(&ch["options"])).await.status,
        StatusCode::OK
    );
    let ch = challenge(&app, None).await;
    assert_eq!(
        sign_in(&app, &ch, b.get(&ch["options"])).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn counter_regression_wrong_origin_and_foreign_handles_are_refused() {
    let app = setup();
    let (_, token) = app.user("alice", Role::Editor);
    let (mut auth, _) = register(&app, &token, "Phone", false).await;
    // A copy taken now still holds counter 1.
    let stale = auth.clone();

    let ch = challenge(&app, None).await;
    assert_eq!(
        sign_in(&app, &ch, auth.get(&ch["options"])).await.status,
        StatusCode::OK
    );
    // The clone signs with the counter value the server has already seen.
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, stale.clone().get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.json);
    assert_eq!(r.json["error"], "passkey_rejected");
    // Same with the username flow.
    let ch = challenge(&app, Some("alice")).await;
    let r = sign_in(&app, &ch, stale.clone().get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.json);
    // The real authenticator still works.
    let ch = challenge(&app, Some("alice")).await;
    assert_eq!(
        sign_in(&app, &ch, auth.get(&ch["options"])).await.status,
        StatusCode::OK
    );

    // A different origin (phishing site) is refused.
    let mut phished = auth.clone();
    phished.origin = "https://manuals.example.evil".into();
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, phished.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // A tampered signature is refused.
    let ch = challenge(&app, None).await;
    let mut cred = auth.get(&ch["options"]);
    let mut sig = B64
        .decode(cred["response"]["signature"].as_str().unwrap())
        .unwrap();
    let last = sig.len() - 1;
    sig[last] ^= 1;
    cred["response"]["signature"] = B64.encode(sig).into();
    assert_eq!(
        sign_in(&app, &ch, cred).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Alice's credential presented with Bob's user handle is refused.
    let (_, bob) = app.user("bob", Role::Reader);
    let (bob_auth, _) = register(&app, &bob, "Bob's phone", false).await;
    let mut mixed = auth.clone();
    mixed.user_handle = bob_auth.user_handle.clone();
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, mixed.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // A disabled account cannot sign in with its passkey.
    let conn = app.db.connect().unwrap();
    conn.execute("UPDATE users SET disabled = 1 WHERE username = 'alice'", [])
        .unwrap();
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, auth.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn reader_device_passkeys_sign_in_as_a_long_lived_reader() {
    let app = setup();
    let (_, token) = app.user("alice", Role::Admin);
    let (mut tablet, info) = register(&app, &token, "Kitchen tablet", true).await;
    assert_eq!(info["reader_device"], true);

    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, tablet.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["user"]["role"], "reader");
    let cookie = r.set_cookie("mh_session").unwrap();
    assert!(cookie.contains("Max-Age=31536000"), "{cookie}");
    let session = r.cookie("mh_session").unwrap();

    // Reads like a reader.
    let me = app.me(&session).await;
    assert_eq!(me.0, StatusCode::OK);
    assert_eq!(me.1["user"]["role"], "reader");
    assert_eq!(me.1["auth"]["reader_device"], true, "{}", me.1);
    let docs = app.send(Req::get("/api/documents").session(&session)).await;
    assert_eq!(docs.status, StatusCode::OK);
    // Not an admin, not an editor.
    let r = app
        .send(Req::get("/api/settings/sign-in").session(&session))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Cannot manage the account.
    let r = app
        .send(
            Req::post("/api/me/passkeys/options", json!({"name": "x"}))
                .session(&session)
                .csrf(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "full_sign_in_required");
    let r = app
        .send(
            Req::get("/api/me/password")
                .method(Method::PUT)
                .json(json!({"current_password": "correct horse battery", "new_password": "another long one"}))
                .session(&session)
            .csrf(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.json);

    // Deleting the passkey ends the device's sessions.
    let list = app.send(Req::get("/api/me/passkeys").bearer(&token)).await;
    let id = list.json[0]["id"].as_i64().unwrap();
    let r = app
        .send(
            Req::get(format!("/api/me/passkeys/{id}"))
                .method(Method::DELETE)
                .bearer(&token),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(app.me(&session).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_last_way_in_cannot_be_deleted() {
    let app = setup();
    let (_, token) = app.external_user("carol", Role::Reader);
    let (_, _) = register(&app, &token, "Phone", false).await;
    let list = app.send(Req::get("/api/me/passkeys").bearer(&token)).await;
    let id = list.json[0]["id"].as_i64().unwrap();
    let path = format!("/api/me/passkeys/{id}");
    let r = app
        .send(Req::get(&path).method(Method::DELETE).bearer(&token))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json["error"], "last_sign_in_method");
    // With a second passkey the first can go.
    register(&app, &token, "Laptop", false).await;
    let r = app
        .send(Req::get(&path).method(Method::DELETE).bearer(&token))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn passkey_routes_need_a_signed_in_user_and_csrf() {
    let app = setup();
    let r = app.send(Req::get("/api/me/passkeys")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = app
        .send(Req::post("/api/me/passkeys/options", json!({"name": "x"})))
        .await;
    assert!(
        r.status == StatusCode::FORBIDDEN || r.status == StatusCode::UNAUTHORIZED,
        "{}",
        r.status
    );
    // The public sign-in POSTs still need the CSRF header from a browser.
    let r = app
        .send(Req::post("/api/auth/passkey/options", json!({})))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Every new route is in the OpenAPI document.
    let spec = app.send(Req::get("/api/openapi.json")).await;
    let paths = &spec.json["paths"];
    for p in [
        "/api/auth/methods",
        "/api/auth/oidc/start",
        "/api/auth/oidc/callback",
        "/api/auth/passkey/options",
        "/api/auth/passkey",
        "/api/me/passkeys",
        "/api/me/passkeys/options",
        "/api/me/passkeys/{id}",
        "/api/me/identities",
        "/api/me/identities/{id}",
        "/api/settings/sign-in",
        "/api/settings/sign-in/test",
    ] {
        assert!(paths.get(p).is_some(), "{p} is documented");
    }
}

#[tokio::test]
async fn works_under_a_path_prefix() {
    // HA ingress: the relying party is the host; the origin has no path.
    let app = app();
    app.set_public_url("https://manuals.example/manuals");
    let (_, token) = app.user("alice", Role::Editor);
    let (mut phone, info) = register(&app, &token, "Phone", false).await;
    assert_eq!(info["name"], "Phone");
    let ch = challenge(&app, None).await;
    assert_eq!(ch["options"]["publicKey"]["rpId"], "manuals.example");
    let r = sign_in(&app, &ch, phone.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let cookie = r.set_cookie("mh_session").unwrap();
    assert!(cookie.contains("Path=/;"), "{cookie}");
}

#[tokio::test]
async fn a_passkey_of_another_address_is_not_offered_or_accepted() {
    let app = setup();
    let (id, token) = app.user("alice", Role::Editor);
    let (mut phone, _) = register(&app, &token, "Phone", false).await;
    // As if registered while the public URL pointed at another host.
    let conn = app.db.connect().unwrap();
    conn.execute(
        "UPDATE passkeys SET rp_id = 'old.example' WHERE user_id = ?1",
        [id],
    )
    .unwrap();
    let ch = challenge(&app, Some("alice")).await;
    let allowed = ch["options"]["publicKey"]["allowCredentials"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(allowed.is_empty(), "{allowed:?}");
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, phone.get(&ch["options"])).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.json);
    assert!(r.cookie("mh_session").is_none());
}

#[tokio::test]
async fn passkey_challenges_are_rate_limited_per_address() {
    let app = setup();
    for _ in 0..manualhive_server::signin::STARTS_PER_WINDOW {
        challenge(&app, None).await;
    }
    let r = app
        .send(Req::post("/api/auth/passkey/options", json!({})).csrf())
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.json);
    assert_eq!(r.json["error"], "rate_limited");
    assert!(r.headers.get("retry-after").is_some());
    let r = app
        .send(
            Req::post("/api/auth/passkey/options", json!({}))
                .csrf()
                .from("192.168.1.77"),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}

#[tokio::test]
async fn a_reader_device_cookie_is_renewed_as_the_session_slides() {
    let app = setup();
    let (_, token) = app.user("alice", Role::Admin);
    let (mut tablet, _) = register(&app, &token, "Kitchen tablet", true).await;
    let ch = challenge(&app, None).await;
    let r = sign_in(&app, &ch, tablet.get(&ch["options"])).await;
    let session = r.cookie("mh_session").unwrap();
    // Used again right away: no new cookie (renewal is throttled).
    let r = app.send(Req::get("/api/me").session(&session)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.set_cookie("mh_session").is_none());
    // Two days later the session slides and the cookie's Max-Age with it.
    let conn = app.db.connect().unwrap();
    conn.execute(
        "UPDATE sessions SET last_seen_at = last_seen_at - 2 * 86400000",
        [],
    )
    .unwrap();
    let r = app.send(Req::get("/api/documents").session(&session)).await;
    assert_eq!(r.status, StatusCode::OK);
    let cookie = r.set_cookie("mh_session").expect("renewed cookie");
    assert!(
        cookie.contains("Max-Age=31536000") && cookie.contains("HttpOnly"),
        "{cookie}"
    );
    assert_eq!(r.cookie("mh_session").unwrap(), session, "same session");
    let r = app.send(Req::get("/api/me").session(&session)).await;
    assert!(r.set_cookie("mh_session").is_none());
    // Normal sessions are not touched by this.
    let r = app
        .send(
            Req::post(
                "/api/auth/login",
                json!({"username": "alice", "password": "correct horse battery"}),
            )
            .csrf(),
        )
        .await;
    let normal = r.cookie("mh_session").unwrap();
    conn.execute(
        "UPDATE sessions SET last_seen_at = last_seen_at - 2 * 86400000",
        [],
    )
    .unwrap();
    let r = app.send(Req::get("/api/me").session(&normal)).await;
    assert!(r.set_cookie("mh_session").is_none());
}
