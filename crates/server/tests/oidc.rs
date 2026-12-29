//! OIDC sign-in against an in-test fake identity provider on
//! localhost (discovery, JWKS, token endpoint) and the real router with a
//! real SQLite file: the happy path signs in; a wrong nonce, audience,
//! issuer, an expired token, an unknown key, `alg: none`, an HMAC token, a
//! state or PKCE mismatch and a browser without the binding cookie are all
//! refused; a JWKS rotation is picked up (and refetching is rate-limited);
//! linking by verified e-mail, auto-provisioning with group roles, the
//! write-only client secret and the admin lockout rule.

mod signin_common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use manualhive_core::Role;
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use signin_common::{App, Req, Res, app};

const CLIENT_ID: &str = "manualhive";
const SECRET: &str = "s3cret-value&more";

/// A 2048-bit RSA key for tests only (PKCS#1 DER, base64). Not a secret.
pub const RSA_TEST_KEY_DER_B64: &str = concat!(
    "MIIEowIBAAKCAQEA7CeM3flc3c4NHRsuSFYrehKzY4zvybQdVg1exAArVkclTKMYE+2WXZHoRI9kh4sjSjVK66tlXD0uQRKy",
    "rI7VGUxj87zDLqQSt6d1sj3umV/MBgMnlOatoIFp5y4LoOZJu9wesUlOXdpNjwRi+V6N9joVTZ2olALMighi9VFMuaTID/Gi",
    "0rDA+7kAdX++bj3LOU5n/n7TzlNj0uptU8i/pVHHmj8Ku77fvcr48PpW55jgJyJxm+XNZ7VYDgFQJTL/WIBTs8jPTzVCPf1Y",
    "qMBZRqeLROFEXkVLvUGmzXL0KGNBWpP569hEFCXxJP4iIeOAU23dlhnT+YDGsa3240Zt7wIDAQABAoIBAFUQng5rP4dqLJEa",
    "dF58I6cSS2oFn25hoduYb1Vc1j962zWy3f53q51C7I6dtFGazfhyH+2qTJWgOCQajx/XR22Ydbybdxc65L8g5CVzZ5n5xu03",
    "f6+ENHDHjRVIIcowicjQroGf7UmjVCK7Kse2xp42J+xQaSP/qhvij3rccS3BO16Q2/71ufuuy6E+QwMdSzWIADeid8ve5ZwY",
    "Vp+2+asrNP3gVcOPoBuxh6VmICftOtz9Z03s+FLNW8v2WxjS0k1r2VVazotx/0YkYGAO/p5iTvhnMxEzzxU6S8bIzfX6Fgxf",
    "oKbOaOu+7NaoKax5EJtrFfkOUG0lZkSClK30+IkCgYEA+xAMSqflFoVKxkfWX8Sk8R5137DbdBv6GDTxv4ljsAZoZM3uo/zK",
    "BqiKPmk4AxUBHz6V2T+d94zazGRXjtlCP1cQkOwx2KVSbPuIup9hdDUmdewOflSH9YnWAXGJfRMaXFBj2OuGG4sT7++EUm58",
    "di7orrjVgJ+zjQe3aWG6KS0CgYEA8MxyxNbacnru7yWKWjvktvt113sk3v5ZPGcW2cCpNoGy2TdgLwH1crAwPeBkPJ2J4Az4",
    "3GIA3jJTqIxfBBLTH0fNntQq4Uw37kwkqwBoycp/Nt6g6uHmMdm+z3Sb3dWuyXJys5E7Wxm2Zacc1EfwXAAm6OrcylbzlnK+",
    "8QHI7QsCgYACfHkysBDztSQ1bHayAheED8IpEe5KaxCB9txCAlFLZ/TWsrdfRlyVzkt4LMCSPz4AmjUPrrKYxftQtNmtH3ep",
    "euo+FSi1NYXocGE9P+DOLsyPtGO8WofyJYhKAV7UL0E+ksk6V7K/SRRMdvm/ezqeTP6e5FOw72PuzJnDYGVgjQKBgDSNejLJ",
    "bU101Paua757udPRl4tandZpDlKncQ4/BO8XaVAMzNoVhFruZujqMxYjj7atPhbi8KuNskJjuEzsStVV12NljKI0/zPrvEjx",
    "wuzfW9o+xkHc4V9Z1VHzchz9CLOAXdYgySJ9vxf6W8lclfGOOu+0alFinrDkBBYXPKG3AoGBAKX86UdaiPTaBTFL3tESOgn6",
    "ovnAzOXZkqEy+FkG8oY1G1DYx/3EZiowYC2m/SApKkuVthyUdxE4o6uDy2TaQo5k6AKMhDvHfeZUC509laqO7lNJJ2oC+DIl",
    "RLVGox9Ob9GT1jfH6OdcmU4A60pFPOZ/ajq2eWEtd7vmAcADgSqP",
);

// ------------------------------------------------------------ fake IdP --

enum Signer {
    Es(EcdsaKeyPair),
    Rs(RsaKeyPair),
}

struct Key {
    kid: String,
    alg: &'static str,
    signer: Signer,
    jwk: Value,
}

fn es_key(kid: &str) -> Key {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let kp =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let p = kp.public_key().as_ref().to_vec();
    Key {
        kid: kid.into(),
        alg: "ES256",
        jwk: json!({"kty": "EC", "crv": "P-256", "kid": kid, "use": "sig", "alg": "ES256",
                    "x": URL_SAFE_NO_PAD.encode(&p[1..33]), "y": URL_SAFE_NO_PAD.encode(&p[33..65])}),
        signer: Signer::Es(kp),
    }
}

fn rs_key(kid: &str) -> Key {
    let der = STANDARD.decode(RSA_TEST_KEY_DER_B64).unwrap();
    let kp = RsaKeyPair::from_der(&der).unwrap();
    let c = ring::rsa::PublicKeyComponents::<Vec<u8>>::from(kp.public());
    let (n, e) = (c.n, c.e);
    Key {
        kid: kid.into(),
        alg: "RS256",
        jwk: json!({"kty": "RSA", "kid": kid, "use": "sig",
                    "n": URL_SAFE_NO_PAD.encode(n), "e": URL_SAFE_NO_PAD.encode(e)}),
        signer: Signer::Rs(kp),
    }
}

/// How the next ID token deviates from a correct one.
#[derive(Default, Clone)]
struct Tweak {
    nonce: Option<String>,
    aud: Option<Value>,
    azp: Option<String>,
    exp_offset: Option<i64>,
    iss: Option<String>,
    /// `none`, `HS256`: header alg (the token is not properly signed).
    alg: Option<String>,
    /// The `kid` put in the header (the token is still signed with the
    /// current key).
    kid: Option<String>,
}

/// Who signs in at the provider.
#[derive(Clone)]
struct Person {
    sub: String,
    email: Option<String>,
    email_verified: Value,
    name: Option<String>,
    preferred_username: Option<String>,
    groups: Vec<String>,
}

fn person(sub: &str) -> Person {
    Person {
        sub: sub.into(),
        email: None,
        email_verified: Value::Bool(false),
        name: None,
        preferred_username: None,
        groups: Vec::new(),
    }
}

struct Code {
    challenge: String,
    nonce: String,
    redirect_uri: String,
    who: Person,
}

struct Idp {
    base: String,
    keys: Vec<Key>,
    published: Vec<String>,
    signing: String,
    codes: HashMap<String, Code>,
    tweak: Tweak,
    jwks_requests: usize,
    discovery_requests: usize,
    token_auth: Vec<String>,
    /// Discovery answers 503 (an outage).
    down: bool,
    /// Discovery and JWKS answer after this long.
    delay: Duration,
}

type Shared = Arc<Mutex<Idp>>;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn id_token(idp: &Idp, code: &Code) -> String {
    let t = &idp.tweak;
    let key = idp.keys.iter().find(|k| k.kid == idp.signing).unwrap();
    let alg = t.alg.clone().unwrap_or_else(|| key.alg.to_owned());
    let header =
        json!({"alg": alg, "kid": t.kid.clone().unwrap_or_else(|| key.kid.clone()), "typ": "JWT"});
    let n = now();
    let mut claims = json!({
        "iss": t.iss.clone().unwrap_or_else(|| idp.base.clone()),
        "aud": t.aud.clone().unwrap_or_else(|| json!(CLIENT_ID)),
        "sub": code.who.sub,
        "exp": n + 300 + t.exp_offset.unwrap_or(0),
        "iat": n + t.exp_offset.unwrap_or(0).min(0),
        "nonce": t.nonce.clone().unwrap_or_else(|| code.nonce.clone()),
        "email_verified": code.who.email_verified,
        "groups": code.who.groups,
    });
    for (k, v) in [
        ("email", &code.who.email),
        ("name", &code.who.name),
        ("preferred_username", &code.who.preferred_username),
        ("azp", &t.azp),
    ] {
        if let Some(v) = v {
            claims[k] = json!(v);
        }
    }
    let input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let sig = match (alg.as_str(), &key.signer) {
        ("none", _) => Vec::new(),
        ("HS256", _) => b"not-really-an-hmac".to_vec(),
        (_, Signer::Es(kp)) => kp
            .sign(&SystemRandom::new(), input.as_bytes())
            .unwrap()
            .as_ref()
            .to_vec(),
        (_, Signer::Rs(kp)) => {
            let mut sig = vec![0u8; kp.public().modulus_len()];
            kp.sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .unwrap();
            sig
        }
    };
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
}

async fn discovery(State(idp): State<Shared>) -> axum::response::Response {
    let delay = {
        let mut g = idp.lock().unwrap();
        g.discovery_requests += 1;
        g.delay
    };
    tokio::time::sleep(delay).await;
    let g = idp.lock().unwrap();
    if g.down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let b = g.base.clone();
    Json(json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/authorize"),
        "token_endpoint": format!("{b}/token"),
        "jwks_uri": format!("{b}/jwks"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
    }))
    .into_response()
}

async fn jwks(State(idp): State<Shared>) -> Json<Value> {
    let delay = {
        let mut g = idp.lock().unwrap();
        g.jwks_requests += 1;
        g.delay
    };
    tokio::time::sleep(delay).await;
    let g = idp.lock().unwrap();
    let keys: Vec<Value> = g
        .keys
        .iter()
        .filter(|k| g.published.contains(&k.kid))
        .map(|k| k.jwk.clone())
        .collect();
    // A symmetric key in the set must never be used.
    let mut keys = keys;
    keys.push(json!({"kty": "oct", "kid": "hmac", "k": URL_SAFE_NO_PAD.encode(b"secret")}));
    Json(json!({ "keys": keys }))
}

async fn token(
    State(idp): State<Shared>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, Json<Value>) {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let mut g = idp.lock().unwrap();
    let basic = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    g.token_auth.push(basic.clone());
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let want = format!(
        "Basic {}",
        STANDARD.encode(format!("{}:{}", enc(CLIENT_ID), enc(SECRET)))
    );
    let posted = form.get("client_secret").map(String::as_str) == Some(SECRET)
        && form.get("client_id").map(String::as_str) == Some(CLIENT_ID);
    if basic != want && !posted {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid_client"})),
        );
    }
    if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        );
    }
    let Some(code) = form.get("code").and_then(|c| g.codes.remove(c)) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        );
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    if challenge != code.challenge || form.get("redirect_uri") != Some(&code.redirect_uri) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        );
    }
    let tok = id_token(&g, &code);
    (
        StatusCode::OK,
        Json(
            json!({"access_token": "at", "token_type": "Bearer", "expires_in": 300, "id_token": tok}),
        ),
    )
}

async fn start_idp(keys: Vec<Key>) -> Shared {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let signing = keys[0].kid.clone();
    let published = keys.iter().map(|k| k.kid.clone()).collect();
    let idp = Arc::new(Mutex::new(Idp {
        base: format!("http://{addr}"),
        keys,
        published,
        signing,
        codes: HashMap::new(),
        tweak: Tweak::default(),
        jwks_requests: 0,
        discovery_requests: 0,
        token_auth: Vec::new(),
        down: false,
        delay: Duration::ZERO,
    }));
    let app = axum::Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/token", post(token))
        .with_state(idp.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    idp
}

// --------------------------------------------------------------- helpers --

struct Setup {
    app: App,
    idp: Shared,
    admin: String,
    issuer: String,
}

async fn setup_with(keys: Vec<Key>, oidc: Value) -> Setup {
    let app = app();
    let idp = start_idp(keys).await;
    let issuer = idp.lock().unwrap().base.clone();
    let (_, admin) = app.user("boss", Role::Admin);
    app.set_public_url("https://manuals.example");
    let mut cfg = json!({
        "enabled": true, "name": "Pocket ID", "issuer": issuer, "client_id": CLIENT_ID,
    });
    for (k, v) in oidc.as_object().unwrap() {
        cfg[k] = v.clone();
    }
    let r = app
        .put_sign_in(&admin, json!({"oidc": cfg, "client_secret": SECRET}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    Setup {
        app,
        idp,
        admin,
        issuer,
    }
}

async fn setup(oidc: Value) -> Setup {
    setup_with(vec![es_key("k1")], oidc).await
}

/// The query parameters of a URL.
fn params(url: &str) -> HashMap<String, String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// A started sign-in: (state, binding cookie, authorize parameters).
async fn start(s: &Setup, path: &str) -> (String, String, HashMap<String, String>) {
    let r = s.app.send(Req::get(path)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.json);
    let loc = r.location();
    assert!(
        loc.starts_with(&format!("{}/authorize?", s.issuer)),
        "{loc}"
    );
    let p = params(&loc);
    let binding = r.cookie("mh_oidc").expect("binding cookie");
    let set = r.set_cookie("mh_oidc").unwrap();
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Lax"),
        "{set}"
    );
    // No Path: the browser scopes it to the request's directory, which
    // follows any path prefix (HA ingress).
    assert!(!set.contains("Path="), "{set}");
    (p["state"].clone(), binding, p)
}

/// The provider authenticates `who` and sends the browser back.
async fn finish(
    s: &Setup,
    state: &str,
    binding: Option<&str>,
    p: &HashMap<String, String>,
    who: Person,
) -> Res {
    let code = format!("code-{}", rand_hex());
    s.idp.lock().unwrap().codes.insert(
        code.clone(),
        Code {
            challenge: p["code_challenge"].clone(),
            nonce: p["nonce"].clone(),
            redirect_uri: p["redirect_uri"].clone(),
            who,
        },
    );
    let mut req = Req::get(format!("/api/auth/oidc/callback?code={code}&state={state}"));
    if let Some(b) = binding {
        req = req.cookie(&format!("mh_oidc={b}"));
    }
    s.app.send(req).await
}

async fn sign_in(s: &Setup, who: Person) -> Res {
    let (state, binding, p) = start(s, "/api/auth/oidc/start?next=/device/7").await;
    finish(s, &state, Some(&binding), &p, who).await
}

fn rand_hex() -> String {
    manualhive_server::auth::random_hex(8)
}

/// The error code a refused sign-in redirected with.
fn refused(r: &Res) -> String {
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.cookie("mh_session").is_none(), "no session on a refusal");
    let loc = r.location();
    assert!(loc.starts_with("../../../login?sign_in_error="), "{loc}");
    loc.rsplit('=').next().unwrap().to_owned()
}

fn alice() -> Person {
    Person {
        email: Some("alice@example.com".into()),
        email_verified: Value::Bool(true),
        name: Some("Alice".into()),
        ..person("alice-sub")
    }
}

// ----------------------------------------------------------------- tests --

#[tokio::test]
async fn happy_path_links_by_verified_email_and_signs_in() {
    let s = setup(json!({"link_by_email": true})).await;
    let (alice_id, alice_token) = s.app.user("alice", Role::Editor);
    let r = s
        .app
        .send(
            Req::get(format!("/api/users/{alice_id}"))
                .method(Method::PATCH)
                .bearer(&s.admin)
                .json(json!({"email": "Alice@Example.com"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let _ = alice_token;

    // The login page offers the provider.
    let m = s.app.send(Req::get("/api/auth/methods")).await;
    assert_eq!(m.json["oidc"]["name"], "Pocket ID");

    let (state, binding, p) = start(&s, "/api/auth/oidc/start?next=/device/7").await;
    assert_eq!(p["response_type"], "code");
    assert_eq!(p["client_id"], CLIENT_ID);
    assert_eq!(p["code_challenge_method"], "S256");
    assert_eq!(
        p["redirect_uri"],
        "https://manuals.example/api/auth/oidc/callback"
    );
    assert_eq!(p["scope"], "openid profile email");
    assert!(p["nonce"].len() >= 40 && state.len() >= 40);
    let r = finish(&s, &state, Some(&binding), &p, alice()).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.json);
    assert_eq!(r.location(), "../../../device/7");
    let session = r.cookie("mh_session").expect("signed in");
    assert!(
        r.set_cookie("mh_oidc").unwrap().contains("Max-Age=0"),
        "binding cleared"
    );
    let (st, me) = s.app.me(&session).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me["user"]["username"], "alice");
    assert_eq!(me["user"]["role"], "editor");
    // The client secret went by HTTP Basic, never in the URL.
    assert!(s.idp.lock().unwrap().token_auth[0].starts_with("Basic "));

    // The second sign-in finds the link by (issuer, subject), even with
    // another e-mail address now.
    let r = sign_in(
        &s,
        Person {
            email: Some("new@example.com".into()),
            ..alice()
        },
    )
    .await;
    let session = r.cookie("mh_session").expect("signed in again");
    assert_eq!(s.app.me(&session).await.1["user"]["username"], "alice");
    let ids = s
        .app
        .send(Req::get("/api/me/identities").session(&session))
        .await;
    assert_eq!(ids.json.as_array().unwrap().len(), 1);
    assert_eq!(ids.json[0]["subject"], "alice-sub");

    // Every request is in the outbound ledger, without the secret.
    let ledger = s
        .app
        .send(Req::get("/api/outbound?feature=sign_in").bearer(&s.admin))
        .await;
    let text = ledger.json.to_string();
    assert!(text.contains("sign_in"), "{text}");
    assert!(!text.contains(SECRET) && !text.contains("s3cret"), "{text}");
}

#[tokio::test]
async fn unverified_email_and_unknown_people_are_not_linked() {
    let s = setup(json!({"link_by_email": true})).await;
    let (alice_id, _) = s.app.user("alice", Role::Editor);
    let conn = s.app.db.connect().unwrap();
    manualhive_db::users::set_email(&conn, alice_id, Some("alice@example.com")).unwrap();
    let mut p = alice();
    p.email_verified = json!("true");
    assert_eq!(
        refused(&sign_in(&s, p).await),
        "not_linked",
        "only a JSON true counts"
    );
    let mut p = alice();
    p.email_verified = json!(false);
    assert_eq!(refused(&sign_in(&s, p).await), "not_linked");
    assert_eq!(
        refused(&sign_in(&s, person("stranger")).await),
        "not_linked"
    );

    // Without the admin's permission, even a verified address links nothing.
    let r = s
        .app
        .put_sign_in(
            &s.admin,
            json!({"oidc": {"enabled": true, "name": "Pocket ID", "issuer": s.issuer,
                            "client_id": CLIENT_ID}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(refused(&sign_in(&s, alice()).await), "not_linked");
}

#[tokio::test]
async fn tampered_tokens_are_refused() {
    let s = setup(json!({"auto_provision": true})).await;
    let cases: Vec<(&str, Tweak)> = vec![
        (
            "wrong_nonce",
            Tweak {
                nonce: Some("someone-elses".into()),
                ..Tweak::default()
            },
        ),
        (
            "wrong_audience",
            Tweak {
                aud: Some(json!("other-client")),
                ..Tweak::default()
            },
        ),
        (
            "wrong_audience",
            Tweak {
                aud: Some(json!([CLIENT_ID, "other"])),
                ..Tweak::default()
            },
        ),
        (
            "wrong_audience",
            Tweak {
                azp: Some("other".into()),
                ..Tweak::default()
            },
        ),
        (
            "expired",
            Tweak {
                exp_offset: Some(-3600),
                ..Tweak::default()
            },
        ),
        (
            "unknown_kid",
            Tweak {
                kid: Some("nope".into()),
                ..Tweak::default()
            },
        ),
        (
            "alg_not_allowed",
            Tweak {
                alg: Some("none".into()),
                ..Tweak::default()
            },
        ),
        (
            "alg_not_allowed",
            Tweak {
                alg: Some("HS256".into()),
                kid: Some("hmac".into()),
                ..Tweak::default()
            },
        ),
        (
            "wrong_issuer",
            Tweak {
                iss: Some("https://evil.example".into()),
                ..Tweak::default()
            },
        ),
    ];
    for (code, tweak) in cases {
        s.idp.lock().unwrap().tweak = tweak;
        assert_eq!(refused(&sign_in(&s, person("eve")).await), code);
    }
    // Several audiences are fine with azp = our client.
    s.idp.lock().unwrap().tweak = Tweak {
        aud: Some(json!([CLIENT_ID, "other"])),
        azp: Some(CLIENT_ID.into()),
        ..Tweak::default()
    };
    let r = sign_in(&s, person("eve")).await;
    assert!(r.cookie("mh_session").is_some(), "{}", r.location());
    // Nobody was created by the refused attempts.
    let conn = s.app.db.connect().unwrap();
    assert_eq!(manualhive_db::users::count(&conn).unwrap(), 2);
}

#[tokio::test]
async fn state_binding_and_pkce_are_checked() {
    let s = setup(json!({"auto_provision": true})).await;
    // Unknown state.
    let (_, binding, p) = start(&s, "/api/auth/oidc/start").await;
    let r = finish(&s, "forged-state", Some(&binding), &p, person("eve")).await;
    assert_eq!(refused(&r), "state_mismatch");
    // A callback without this browser's binding cookie (someone else's
    // sign-in link), or with another one.
    let (state, _, p) = start(&s, "/api/auth/oidc/start").await;
    assert_eq!(
        refused(&finish(&s, &state, None, &p, person("eve")).await),
        "state_mismatch"
    );
    let (state, _, p) = start(&s, "/api/auth/oidc/start").await;
    let (_, other, _) = start(&s, "/api/auth/oidc/start").await;
    assert_eq!(
        refused(&finish(&s, &state, Some(&other), &p, person("eve")).await),
        "state_mismatch"
    );
    // A state works once.
    let (state, binding, p) = start(&s, "/api/auth/oidc/start").await;
    let r = finish(&s, &state, Some(&binding), &p, person("eve")).await;
    assert!(r.cookie("mh_session").is_some());
    let r = finish(&s, &state, Some(&binding), &p, person("eve")).await;
    assert_eq!(refused(&r), "state_mismatch");
    // PKCE: the provider saw another challenge than our verifier's.
    let (state, binding, mut p) = start(&s, "/api/auth/oidc/start").await;
    p.insert(
        "code_challenge".into(),
        URL_SAFE_NO_PAD.encode(Sha256::digest(b"other")),
    );
    assert_eq!(
        refused(&finish(&s, &state, Some(&binding), &p, person("eve")).await),
        "token_failed"
    );
    // The provider reports an error (the user cancelled).
    let (state, binding, _) = start(&s, "/api/auth/oidc/start").await;
    let r = s
        .app
        .send(
            Req::get(format!(
                "/api/auth/oidc/callback?error=access_denied&state={state}"
            ))
            .cookie(&format!("mh_oidc={binding}")),
        )
        .await;
    assert_eq!(refused(&r), "provider_error");
    // An off-site `next` is replaced by the app root.
    let (state, binding, p) = start(&s, "/api/auth/oidc/start?next=//evil.example/x").await;
    let r = finish(&s, &state, Some(&binding), &p, person("eve")).await;
    assert_eq!(r.location(), "../../../");
}

#[tokio::test]
async fn jwks_rotation_is_picked_up_and_refetching_is_rate_limited() {
    let s = setup_with(
        vec![rs_key("r1"), es_key("k2"), es_key("k3")],
        json!({"auto_provision": true}),
    )
    .await;
    {
        let mut g = s.idp.lock().unwrap();
        g.published = vec!["r1".into()];
    }
    // RS256 with the first key.
    let r = sign_in(&s, person("eve")).await;
    assert!(r.cookie("mh_session").is_some(), "{}", r.location());
    assert_eq!(s.idp.lock().unwrap().jwks_requests, 1);

    // The provider rotates to k2: the unknown kid triggers one refetch.
    s.app.state.oidc.set_min_jwks_refresh(Duration::ZERO);
    {
        let mut g = s.idp.lock().unwrap();
        g.published = vec!["k2".into()];
        g.signing = "k2".into();
    }
    let r = sign_in(&s, person("eve")).await;
    assert!(r.cookie("mh_session").is_some(), "{}", r.location());
    assert_eq!(s.idp.lock().unwrap().jwks_requests, 2);
    // Known key now: no further fetch.
    let r = sign_in(&s, person("eve")).await;
    assert!(r.cookie("mh_session").is_some());
    assert_eq!(s.idp.lock().unwrap().jwks_requests, 2);

    // Refetching is rate-limited: within the gap an unknown key is refused
    // without asking the provider again.
    s.app
        .state
        .oidc
        .set_min_jwks_refresh(Duration::from_secs(3600));
    {
        let mut g = s.idp.lock().unwrap();
        g.published = vec!["k3".into()];
        g.signing = "k3".into();
    }
    assert_eq!(refused(&sign_in(&s, person("eve")).await), "unknown_kid");
    assert_eq!(s.idp.lock().unwrap().jwks_requests, 2);
}

#[tokio::test]
async fn auto_provisioning_uses_the_default_role_and_group_mapping() {
    let s = setup(json!({"auto_provision": true, "default_role": "reader",
                         "group_roles": [{"group": "family", "role": "editor"},
                                         {"group": "admins", "role": "admin"}]}))
    .await;
    let mut bob = person("bob-sub");
    bob.preferred_username = Some("bob".into());
    bob.name = Some("Bob B.".into());
    let r = sign_in(&s, bob.clone()).await;
    let session = r.cookie("mh_session").unwrap();
    let me = s.app.me(&session).await.1;
    assert_eq!(me["user"]["username"], "bob");
    assert_eq!(me["user"]["display_name"], "Bob B.");
    assert_eq!(me["user"]["role"], "reader");
    // A matching group raises the role on the next sign-in.
    bob.groups = vec!["family".into()];
    let r = sign_in(&s, bob.clone()).await;
    assert_eq!(
        s.app.me(&r.cookie("mh_session").unwrap()).await.1["user"]["role"],
        "editor"
    );
    // A new person whose preferred name is taken gets a free one; the
    // highest matching group wins.
    let mut other = person("bob-2-sub");
    other.preferred_username = Some("BOB".into());
    other.groups = vec!["family".into(), "admins".into()];
    let r = sign_in(&s, other).await;
    let me = s.app.me(&r.cookie("mh_session").unwrap()).await.1;
    assert_eq!(me["user"]["username"], "BOB-2");
    assert_eq!(me["user"]["role"], "admin");
    // Created accounts have no password.
    let conn = s.app.db.connect().unwrap();
    let id = me["user"]["id"].as_i64().unwrap();
    assert!(!manualhive_db::users::has_password(&conn, id).unwrap());
    // A disabled account is refused.
    let off = manualhive_db::users::UserUpdate {
        disabled: Some(true),
        ..Default::default()
    };
    manualhive_db::users::update(&conn, id, &off).unwrap();
    let mut other = person("bob-2-sub");
    other.groups = vec![];
    assert_eq!(refused(&sign_in(&s, other).await), "account_disabled");
}

/// A person provisioned as a reader who a group mapping
/// later makes an editor writes in their space (the membership follows
/// the role); mapped back to reader, they read again.
#[tokio::test]
async fn a_group_promotion_lets_a_reader_write_in_their_space() {
    let s = setup(json!({"auto_provision": true, "default_role": "reader",
                         "group_roles": [{"group": "family", "role": "editor"},
                                         {"group": "guests", "role": "reader"}]}))
    .await;
    let mut pete = person("pete-sub");
    pete.preferred_username = Some("pete".into());
    let add = |session: &str, name: &str| {
        Req::post("/api/devices", json!({"name": name}))
            .session(session)
            .csrf()
    };
    let r = sign_in(&s, pete.clone()).await;
    let session = r.cookie("mh_session").unwrap();
    let r = s.app.send(add(&session, "Kettle")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.json);
    pete.groups = vec!["family".into()];
    let r = sign_in(&s, pete.clone()).await;
    let session = r.cookie("mh_session").unwrap();
    assert_eq!(s.app.me(&session).await.1["user"]["role"], "editor");
    let r = s.app.send(add(&session, "Kettle")).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);
    pete.groups = vec!["guests".into()];
    let r = sign_in(&s, pete).await;
    let session = r.cookie("mh_session").unwrap();
    let r = s.app.send(add(&session, "Toaster")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.json);
}

/// A group mapping that would demote the only admin who can
/// sign in is not applied (the sign-in goes on with the old role); once
/// another admin can sign in, it is.
#[tokio::test]
async fn group_demotion_never_locks_the_admins_out() {
    let s = setup(json!({"group_roles": [{"group": "family", "role": "editor"}]})).await;
    let conn = s.app.db.connect().unwrap();
    // The password admin of the setup is disabled: the only admin with a
    // way in is the one who signs in through the provider.
    let (root, _) = s.app.external_user("root", Role::Admin);
    manualhive_db::identities::link(&conn, root, &s.issuer, "root-sub", None).unwrap();
    let boss = manualhive_db::users::by_username(&conn, "boss")
        .unwrap()
        .unwrap();
    let off = manualhive_db::users::UserUpdate {
        disabled: Some(true),
        ..Default::default()
    };
    manualhive_db::users::update(&conn, boss.id, &off).unwrap();
    let mut who = person("root-sub");
    who.groups = vec!["family".into()];
    let r = sign_in(&s, who.clone()).await;
    let me = s.app.me(&r.cookie("mh_session").unwrap()).await.1;
    assert_eq!(
        me["user"]["role"], "admin",
        "the demotion was skipped: {me}"
    );
    assert_eq!(
        manualhive_db::users::get(&conn, root).unwrap().role,
        Role::Admin
    );
    // With another admin able to sign in, the mapping applies.
    let on = manualhive_db::users::UserUpdate {
        disabled: Some(false),
        ..Default::default()
    };
    manualhive_db::users::update(&conn, boss.id, &on).unwrap();
    let r = sign_in(&s, who).await;
    let me = s.app.me(&r.cookie("mh_session").unwrap()).await.1;
    assert_eq!(me["user"]["role"], "editor", "{me}");
}

#[tokio::test]
async fn off_by_default_and_needs_a_public_url() {
    let app = app();
    let (_, admin) = app.user("boss", Role::Admin);
    let v = app
        .send(Req::get("/api/settings/sign-in").bearer(&admin))
        .await;
    assert_eq!(v.status, StatusCode::OK);
    assert_eq!(v.json["oidc"]["enabled"], false);
    assert_eq!(v.json["oidc"]["auto_provision"], false);
    assert_eq!(v.json["trusted_header"]["enabled"], false);
    assert_eq!(v.json["password"]["non_admins"], true);
    assert_eq!(
        app.send(Req::get("/api/auth/methods")).await.json["oidc"],
        Value::Null
    );
    let r = app.send(Req::get("/api/auth/oidc/start")).await;
    assert_eq!(r.location(), "../../../login?sign_in_error=oidc_off");
    // Enabling needs the public address (redirect URI).
    let r = app
        .put_sign_in(
            &admin,
            json!({"oidc": {"enabled": true, "name": "X", "issuer": "https://id.example",
                            "client_id": "c"}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json["error"], "no_public_url");
    // Non-admins cannot read or change the settings.
    let (_, editor) = app.user("ed", Role::Editor);
    let r = app
        .send(Req::get("/api/settings/sign-in").bearer(&editor))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Unsafe requests need CSRF protection when not Bearer-authenticated.
    let r = app
        .send(Req::post("/api/settings/sign-in/test", json!({})))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "csrf");
}

#[tokio::test]
async fn client_secret_is_write_only() {
    let s = setup(json!({})).await;
    let v = s
        .app
        .send(Req::get("/api/settings/sign-in").bearer(&s.admin))
        .await;
    assert_eq!(v.json["has_client_secret"], true);
    assert_eq!(
        v.json["redirect_uri"],
        "https://manuals.example/api/auth/oidc/callback"
    );
    assert!(!v.json.to_string().contains("s3cret"), "{}", v.json);
    // Saving without it keeps it.
    let cfg =
        json!({"enabled": true, "name": "Pocket ID", "issuer": s.issuer, "client_id": CLIENT_ID});
    let r = s.app.put_sign_in(&s.admin, json!({ "oidc": cfg })).await;
    assert_eq!(r.json["has_client_secret"], true, "{}", r.json);
    // Moving the issuer to another server needs it again.
    let moved = json!({"enabled": true, "name": "Pocket ID", "issuer": "https://id.example",
                       "client_id": CLIENT_ID});
    let r = s.app.put_sign_in(&s.admin, json!({ "oidc": moved })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json["error"], "secret_required");
    // The test button reports what discovery found.
    let t = s
        .app
        .send(Req::post("/api/settings/sign-in/test", json!({})).bearer(&s.admin))
        .await;
    assert_eq!(t.status, StatusCode::OK, "{}", t.json);
    assert_eq!(t.json["ok"], true, "{}", t.json);
    assert_eq!(
        t.json["keys"], 1,
        "the oct key is not counted as usable? {}",
        t.json
    );
    let bad = s
        .app
        .send(
            Req::post(
                "/api/settings/sign-in/test",
                json!({"issuer": "http://127.0.0.1:9/nothing"}),
            )
            .bearer(&s.admin),
        )
        .await;
    assert_eq!(bad.json["ok"], false);
    assert!(!bad.json.to_string().contains("s3cret"));
    // Clearing removes it; the public client then sends client_id only.
    let r = s
        .app
        .put_sign_in(&s.admin, json!({ "oidc": cfg, "client_secret": "" }))
        .await;
    assert_eq!(r.json["has_client_secret"], false);
}

#[tokio::test]
async fn admins_cannot_lock_themselves_out() {
    let app = app();
    app.set_public_url("https://manuals.example");
    // The only admin has no password (created through OIDC).
    let (admin_id, admin) = app.external_user("root", Role::Admin);
    let cfg = json!({"enabled": true, "name": "IdP", "issuer": "https://id.example",
                     "client_id": "c"});
    // Nobody had a way in before (API token only), so this change takes
    // none away: it is allowed, otherwise the admin could never repair it.
    let r = app.put_sign_in(&admin, json!({ "oidc": cfg })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let conn = app.db.connect().unwrap();
    manualhive_db::identities::link(&conn, admin_id, "https://id.example", "root", None).unwrap();
    let r = app.put_sign_in(&admin, json!({ "oidc": cfg })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    // Switching OIDC off would leave no way in.
    let r = app.put_sign_in(&admin, json!({})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json["error"], "would_lock_out");
    // With a password the admin always has a way in.
    let hash = manualhive_server::auth::hash_password("correct horse battery").unwrap();
    let upd = manualhive_db::users::UserUpdate {
        password_hash: Some(&hash),
        ..Default::default()
    };
    manualhive_db::users::update(&conn, admin_id, &upd).unwrap();
    let r = app.put_sign_in(&admin, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
}

#[tokio::test]
async fn password_sign_in_can_be_switched_off_for_non_admins() {
    let app = app();
    let (_, admin) = app.user("boss", Role::Admin);
    app.user("rd", Role::Reader);
    let login = |u: &str| {
        Req::post(
            "/api/auth/login",
            json!({"username": u, "password": "correct horse battery"}),
        )
        .csrf()
    };
    assert_eq!(app.send(login("rd")).await.status, StatusCode::OK);
    let r = app
        .put_sign_in(&admin, json!({"password": {"non_admins": false}}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let r = app.send(login("rd")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "password_login_disabled");
    assert!(r.cookie("mh_session").is_none());
    assert_eq!(
        app.send(login("boss")).await.status,
        StatusCode::OK,
        "admins always can"
    );
    assert_eq!(
        app.send(Req::get("/api/auth/methods")).await.json["password_non_admins"],
        false
    );
}

#[tokio::test]
async fn an_account_links_its_provider_sign_in() {
    let s = setup(json!({})).await;
    let r = s
        .app
        .send(
            Req::post(
                "/api/auth/login",
                json!({"username": "boss", "password": "correct horse battery"}),
            )
            .csrf(),
        )
        .await;
    let session = r.cookie("mh_session").unwrap();
    // Linking is a CSRF-protected POST from a signed-in browser.
    let r = s
        .app
        .send(Req::post("/api/auth/oidc/link", json!({})))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "CSRF header missing");
    let r = s
        .app
        .send(Req::post("/api/auth/oidc/link", json!({})).csrf())
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = s
        .app
        .send(Req::post("/api/auth/oidc/link", json!({})).session(&session))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "CSRF header missing");
    // A bearer token is no browser session.
    let r = s
        .app
        .send(Req::post("/api/auth/oidc/link", json!({})).bearer(&s.admin))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // The old GET form no longer links: it is an ordinary sign-in start.
    let r = s
        .app
        .send(Req::get("/api/auth/oidc/start?link=1").session(&session))
        .await;
    let p = params(&r.location());
    let binding = r.cookie("mh_oidc").unwrap();
    let r = finish(&s, &p["state"], Some(&binding), &p, person("boss-at-idp")).await;
    assert_eq!(refused(&r), "not_linked");
    let r = s
        .app
        .send(
            Req::post("/api/auth/oidc/link", json!({}))
                .session(&session)
                .csrf(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let p = params(r.json["url"].as_str().unwrap());
    let binding = r.cookie("mh_oidc").unwrap();
    let r = finish(&s, &p["state"], Some(&binding), &p, person("boss-at-idp")).await;
    assert_eq!(r.location(), "../../../account?linked=1");
    assert!(
        r.cookie("mh_session").is_none(),
        "linking does not sign in anew"
    );
    // Now the provider signs the admin in.
    let r = sign_in(&s, person("boss-at-idp")).await;
    let me = s.app.me(&r.cookie("mh_session").unwrap()).await.1;
    assert_eq!(me["user"]["username"], "boss");
    // Unlinking.
    let ids = s
        .app
        .send(Req::get("/api/me/identities").session(&session))
        .await;
    let id = ids.json[0]["id"].as_i64().unwrap();
    let r = s
        .app
        .send(
            Req::get(format!("/api/me/identities/{id}"))
                .method(Method::DELETE)
                .session(&session)
                .csrf(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        refused(&sign_in(&s, person("boss-at-idp")).await),
        "not_linked"
    );
}

#[tokio::test]
async fn concurrent_starts_share_one_discovery_and_one_jwks_fetch() {
    let s = setup(json!({})).await;
    s.idp.lock().unwrap().delay = Duration::from_millis(300);
    let starts = (0..50).map(|i| {
        s.app
            .send(Req::get("/api/auth/oidc/start").from(&format!("192.168.7.{}", i + 1)))
    });
    let results = futures_util::future::join_all(starts).await;
    for r in &results {
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        assert!(r.location().starts_with(&s.issuer), "{}", r.location());
    }
    let g = s.idp.lock().unwrap();
    assert_eq!(g.discovery_requests, 1);
    assert_eq!(g.jwks_requests, 1);
}

#[tokio::test]
async fn an_outage_is_fetched_once_and_backs_off() {
    let s = setup(json!({})).await;
    {
        let mut g = s.idp.lock().unwrap();
        g.down = true;
        g.delay = Duration::from_millis(200);
    }
    let starts = (0..20).map(|i| {
        s.app
            .send(Req::get("/api/auth/oidc/start").from(&format!("192.168.8.{}", i + 1)))
    });
    for r in futures_util::future::join_all(starts).await {
        assert_eq!(
            r.location(),
            "../../../login?sign_in_error=provider_unreachable"
        );
    }
    assert_eq!(s.idp.lock().unwrap().discovery_requests, 1);
    // Within the backoff nothing is sent, even after the provider is back.
    s.idp.lock().unwrap().down = false;
    let r = s.app.send(Req::get("/api/auth/oidc/start")).await;
    assert_eq!(
        r.location(),
        "../../../login?sign_in_error=provider_unreachable"
    );
    assert_eq!(s.idp.lock().unwrap().discovery_requests, 1);
    assert_eq!(s.idp.lock().unwrap().jwks_requests, 0);
}

#[tokio::test]
async fn rediscovery_does_not_bypass_the_jwks_limit() {
    let s = setup(json!({})).await;
    let r = s.app.send(Req::get("/api/auth/oidc/start")).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    // Settings saved again: the provider is discovered anew, but the keys
    // fetched a moment ago are reused.
    for _ in 0..3 {
        s.app.state.oidc.forget_provider();
        let r = s.app.send(Req::get("/api/auth/oidc/start")).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
    }
    let r = s
        .app
        .send(Req::post("/api/settings/sign-in/test", json!({})).bearer(&s.admin))
        .await;
    assert_eq!(r.json["ok"], true, "{}", r.json);
    let g = s.idp.lock().unwrap();
    assert_eq!(g.discovery_requests, 5);
    assert_eq!(g.jwks_requests, 1);
}

#[tokio::test]
async fn admins_are_never_linked_by_email() {
    let s = setup(json!({"link_by_email": true, "auto_provision": true})).await;
    let r = s
        .app
        .send(
            Req::get("/api/users/1")
                .method(Method::PATCH)
                .bearer(&s.admin)
                .json(json!({"email": "boss@example.com"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    let mut who = person("boss-at-idp");
    who.email = Some("boss@example.com".into());
    who.email_verified = Value::Bool(true);
    assert_eq!(refused(&sign_in(&s, who).await), "not_linked");
    let users = s.app.send(Req::get("/api/users").bearer(&s.admin)).await;
    assert_eq!(users.json.as_array().unwrap().len(), 1, "no account made");
}

#[tokio::test]
async fn anonymous_starts_are_rate_limited_per_address() {
    let s = setup(json!({})).await;
    for _ in 0..manualhive_server::signin::STARTS_PER_WINDOW {
        let r = s.app.send(Req::get("/api/auth/oidc/start")).await;
        assert!(r.location().starts_with(&s.issuer));
    }
    let r = s.app.send(Req::get("/api/auth/oidc/start")).await;
    assert_eq!(r.location(), "../../../login?sign_in_error=rate_limited");
    // Passkey challenges share the budget.
    let r = s
        .app
        .send(Req::post("/api/auth/passkey/options", json!({})).csrf())
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    // Another address is not affected.
    let r = s
        .app
        .send(Req::get("/api/auth/oidc/start").from("192.168.1.99"))
        .await;
    assert!(r.location().starts_with(&s.issuer));
}

#[tokio::test]
async fn works_under_a_path_prefix() {
    // HA ingress / a reverse proxy serves the app under /manuals; the
    // proxy strips the prefix before Manual Hive sees the request.
    let s = setup(json!({"auto_provision": true})).await;
    s.app.set_public_url("https://manuals.example/manuals");
    s.app.state.oidc.forget_provider();
    let v = s
        .app
        .send(Req::get("/api/settings/sign-in").bearer(&s.admin))
        .await;
    assert_eq!(
        v.json["redirect_uri"],
        "https://manuals.example/manuals/api/auth/oidc/callback"
    );
    let (state, binding, p) = start(&s, "/api/auth/oidc/start?next=/device/7").await;
    assert_eq!(
        p["redirect_uri"],
        "https://manuals.example/manuals/api/auth/oidc/callback"
    );
    let r = finish(&s, &state, Some(&binding), &p, person("pat")).await;
    // Relative: <prefix>/api/auth/oidc/callback -> <prefix>/device/7.
    assert_eq!(r.location(), "../../../device/7");
    let session = r.set_cookie("mh_session").unwrap();
    assert!(session.contains("Path=/;"), "{session}");
    // The binding cookie is cleared on the same (default) path.
    let clear = r.set_cookie("mh_oidc").unwrap();
    assert!(
        clear.contains("Max-Age=0") && !clear.contains("Path="),
        "{clear}"
    );
}
