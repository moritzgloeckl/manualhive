//! Sign-in methods beyond the password: the login page's list of
//! methods, OIDC start/callback, passkey sign-in, the user's own passkeys
//! and linked sign-ins, and Manage › Sign-in (admins).
//!
//! Every redirect from the OIDC endpoints is relative (`../../../…`), so it
//! works behind a path prefix; errors land on the login page (or Account,
//! when linking) as `?sign_in_error=<code>`.

use std::time::Duration;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_core::domain::Role;
use manualhive_db::rusqlite::Connection;
use manualhive_db::users::User;
use manualhive_db::{identities, now_ms, outbound, passkeys, sessions, settings, users};
use serde::{Deserialize, Serialize};
use webauthn_rs::prelude::{Passkey, PublicKeyCredential, RegisterPublicKeyCredential};

use super::session::SessionResponse;
use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{self, AdminUser, AuthVia, ClientIp, CurrentUser};
use crate::signin::oidc::{self, BINDING_COOKIE, CALLBACK_PATH, Ctx, FlowError};
use crate::signin::passkey::{self as pk, LoginState, READER_DEVICE_TTL};
use crate::signin::{self, GroupRole, SignInSettings};

/// From `/api/auth/oidc/<x>` back to the app root.
const UP: &str = "../../..";

fn public_url(conn: &Connection) -> Result<Option<String>, ApiError> {
    Ok(settings::get::<String>(
        conn,
        super::labels::PUBLIC_BASE_URL,
    )?)
}

/// The OIDC redirect URI for a public base URL.
pub fn redirect_uri(public: &str) -> String {
    format!("{}{CALLBACK_PATH}", public.trim_end_matches('/'))
}

// --------------------------------------------------------------- methods --

#[derive(Debug, Serialize)]
pub struct OidcMethod {
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct Methods {
    /// Password sign-in is offered (always; non-admins may be refused).
    pub password: bool,
    /// Whether non-admins may sign in with a password.
    pub password_non_admins: bool,
    /// The OIDC provider, when sign-in with it is available.
    pub oidc: Option<OidcMethod>,
    /// Passkeys can be used (a public address is set).
    pub passkeys: bool,
    /// The only origin passkeys work on (the public address's origin).
    pub passkey_origin: Option<String>,
}

/// Whether OIDC sign-in can start: switched on, complete, a public URL
/// for the redirect URI, and the outbound switch on.
fn oidc_ready(conn: &Connection, s: &SignInSettings) -> Result<Option<String>, ApiError> {
    if !s.oidc.enabled
        || s.oidc.issuer.trim().is_empty()
        || s.oidc.client_id.trim().is_empty()
        || !outbound::feature_enabled(conn, outbound::SIGN_IN)?
    {
        return Ok(None);
    }
    public_url(conn)
}

/// `GET /api/auth/methods` (public): what the login page offers.
pub async fn methods(State(state): State<AppState>) -> Result<Json<Methods>, ApiError> {
    let m = db(&state, |conn| {
        let s = signin::load(conn)?;
        let public = public_url(conn)?;
        let oidc = oidc_ready(conn, &s)?.map(|_| OidcMethod {
            name: s.oidc.name.clone(),
        });
        let origin = public
            .as_deref()
            .and_then(|p| url::Url::parse(p).ok())
            .map(|u| u.origin().ascii_serialization());
        Ok(Methods {
            password: true,
            password_non_admins: s.password.non_admins,
            oidc,
            passkeys: origin.is_some(),
            passkey_origin: origin,
        })
    })
    .await?;
    Ok(Json(m))
}

// ------------------------------------------------------------------ OIDC --

/// Everything the OIDC handlers read from the database.
struct OidcConfig {
    settings: SignInSettings,
    secret: Option<signin::Secret>,
    public: String,
    allow_private: bool,
}

async fn oidc_config(state: &AppState) -> Result<Option<OidcConfig>, ApiError> {
    db(state, |conn| {
        let s = signin::load(conn)?;
        let Some(public) = oidc_ready(conn, &s)? else {
            return Ok(None);
        };
        Ok(Some(OidcConfig {
            secret: signin::client_secret(conn)?,
            allow_private: outbound::allow_private(conn)?,
            settings: s,
            public,
        }))
    })
    .await
}

fn redirect(location: &str, cookies: &[HeaderValue]) -> Response {
    let mut res = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for c in cookies {
        res.headers_mut().append(header::SET_COOKIE, c.clone());
    }
    res
}

fn error_redirect(page: &str, code: &str, cookies: &[HeaderValue]) -> Response {
    redirect(&format!("{UP}/{page}?sign_in_error={code}"), cookies)
}

#[derive(Debug, Deserialize)]
pub struct StartQuery {
    #[serde(default)]
    pub next: Option<String>,
}

/// Starts an OIDC flow: the provider URL to send the browser to and the
/// binding cookie. The cookie has no `Path`: the browser scopes it to the
/// directory of the request (`<prefix>/api/auth/oidc`), so it reaches the
/// callback under any path prefix.
async fn begin(
    state: &AppState,
    headers: &HeaderMap,
    next: String,
    link_user: Option<i64>,
) -> Result<(url::Url, HeaderValue), FlowError> {
    let cfg = match oidc_config(state).await {
        Ok(Some(c)) => c,
        Ok(None) => return Err(FlowError::new("oidc_off", "OIDC sign-in is off")),
        Err(e) => return Err(FlowError::new("internal", e.message)),
    };
    let ctx = Ctx {
        db: &state.db,
        settings: &cfg.settings.oidc,
        secret: cfg.secret.as_ref(),
        allow_private: cfg.allow_private,
        user_id: link_user,
    };
    let (url, binding) = state
        .oidc
        .start(&ctx, &redirect_uri(&cfg.public), next, link_user)
        .await?;
    let cookie = auth::plain_cookie(
        state,
        headers,
        BINDING_COOKIE,
        &binding,
        None,
        oidc::FLOW_TTL,
    );
    Ok((url, cookie))
}

/// `GET /api/auth/oidc/start?next=/path` (public): sends the browser to
/// the identity provider. Rate limited per client address (redirects with
/// `rate_limited`).
pub async fn oidc_start(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    q: Result<Query<StartQuery>, QueryRejection>,
) -> Response {
    if state.sign_in_starts.allow(&ip).is_err() {
        tracing::info!(%ip, "OIDC sign-in starts rate limited");
        return error_redirect("login", "rate_limited", &[]);
    }
    let next = oidc::safe_next(q.ok().and_then(|Query(q)| q.next).as_deref());
    match begin(&state, &headers, next, None).await {
        Ok((url, cookie)) => redirect(url.as_str(), &[cookie]),
        Err(e) => {
            tracing::warn!(code = e.code, "OIDC sign-in could not start: {}", e.message);
            error_redirect("login", e.code, &[])
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LinkStart {
    /// Where to send the browser (the provider's sign-in page).
    pub url: String,
}

/// `POST /api/auth/oidc/link` (signed in, full session; CSRF-protected):
/// starts linking a provider account to the current user. Returns the
/// provider URL and sets the binding cookie; the callback links instead of
/// signing in and returns to Account.
pub async fn oidc_link(
    current: CurrentUser,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    current.require_full()?;
    if !matches!(current.via, AuthVia::Session { .. }) {
        return Err(ApiError::forbidden_code(
            "full_sign_in_required",
            "Linking needs a browser session.",
        ));
    }
    match begin(&state, &headers, "/account".into(), Some(current.user.id)).await {
        Ok((url, cookie)) => {
            let mut res = Json(LinkStart { url: url.into() }).into_response();
            res.headers_mut().append(header::SET_COOKIE, cookie);
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(res)
        }
        Err(e) => {
            tracing::warn!(code = e.code, "OIDC linking could not start: {}", e.message);
            Err(ApiError::bad_request_code(
                e.code,
                "The provider sign-in could not start.",
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// `GET /api/auth/oidc/callback?code&state` (public; the provider sends
/// the browser here): validates the state against the browser's binding
/// cookie, redeems the code, verifies the ID token and signs the user in
/// (or links the account). No CSRF header (a top-level redirect cannot
/// carry one): the state is the CSRF protection.
pub async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<CallbackQuery>, QueryRejection>,
) -> Response {
    let clear = auth::plain_cookie(&state, &headers, BINDING_COOKIE, "", None, Duration::ZERO);
    let Ok(Query(q)) = q else {
        return error_redirect("login", "state_mismatch", &[clear]);
    };
    let binding = auth::cookie(&headers, BINDING_COOKIE);
    let cfg = match oidc_config(&state).await {
        Ok(Some(c)) => c,
        Ok(None) => return error_redirect("login", "oidc_off", &[clear]),
        Err(e) => {
            tracing::error!("OIDC callback failed: {}", e.message);
            return error_redirect("login", "internal", &[clear]);
        }
    };
    let state_param = q.state.unwrap_or_default();
    if let Some(err) = q.error {
        // The provider refused (e.g. the user cancelled): drop the flow.
        let shown: String = err
            .chars()
            .filter(char::is_ascii_graphic)
            .take(64)
            .collect();
        tracing::info!(error = %shown, "the identity provider returned an error");
        state.oidc.discard(&state_param);
        return error_redirect("login", "provider_error", &[clear]);
    }
    let ctx = Ctx {
        db: &state.db,
        settings: &cfg.settings.oidc,
        secret: cfg.secret.as_ref(),
        allow_private: cfg.allow_private,
        user_id: None,
    };
    let done = state
        .oidc
        .complete(
            &ctx,
            &redirect_uri(&cfg.public),
            &state_param,
            q.code.as_deref().unwrap_or(""),
            binding.as_deref(),
            now_ms() / 1000,
        )
        .await;
    let done = match done {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(code = e.code, "OIDC sign-in refused: {}", e.message);
            return error_redirect("login", e.code, &[clear]);
        }
    };
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let oidc_settings = cfg.settings.oidc.clone();
    let proxies = !state.config.trusted_proxies.is_empty();
    let result: Result<Result<Option<(User, String)>, FlowError>, ApiError> = {
        let done = done.clone();
        db(&state, move |conn| {
            let tx = conn.transaction_with_behavior(
                manualhive_db::rusqlite::TransactionBehavior::Immediate,
            )?;
            if let Some(uid) = done.link_user {
                if let Err(e) = oidc::link_to(&tx, uid, &done.issuer, &done.identity) {
                    return Ok(Err(e));
                }
                tx.commit()?;
                return Ok(Ok(None));
            }
            let user = match oidc::resolve_user(
                &tx,
                &oidc_settings,
                &done.issuer,
                &done.identity,
                proxies,
            ) {
                Ok(u) => u,
                Err(e) => return Ok(Err(e)),
            };
            let token = start_session(&tx, user.id, ua.as_deref(), "oidc", None)?;
            tx.commit()?;
            Ok(Ok(Some((user, token))))
        })
        .await
    };
    match result {
        Ok(Ok(Some((user, token)))) => {
            tracing::info!(user = %user.username, "signed in with OIDC");
            let session = auth::session_cookie(&state, &headers, &token);
            redirect(&format!("{UP}{}", done.next), &[clear, session])
        }
        Ok(Ok(None)) => redirect(&format!("{UP}/account?linked=1"), &[clear]),
        Ok(Err(e)) => {
            tracing::warn!(code = e.code, "OIDC sign-in refused: {}", e.message);
            let page = if done.link_user.is_some() {
                "account"
            } else {
                "login"
            };
            error_redirect(page, e.code, &[clear])
        }
        Err(e) => {
            tracing::error!("OIDC sign-in failed: {}", e.message);
            error_redirect("login", "internal", &[clear])
        }
    }
}

/// Creates a session; returns the cookie secret.
pub fn start_session(
    conn: &Connection,
    user_id: i64,
    user_agent: Option<&str>,
    method: &str,
    reader_device: Option<Duration>,
) -> Result<String, ApiError> {
    let token = auth::random_hex(32);
    let ttl = reader_device.unwrap_or(auth::SESSION_TTL);
    let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
    sessions::purge_expired(conn)?;
    sessions::create_with(
        conn,
        &auth::hash_token(&token),
        &sessions::NewSession {
            user_id,
            expires_at: now_ms() + ttl_ms,
            user_agent,
            method,
            role_cap: reader_device.map(|_| Role::Reader),
            ttl_ms: reader_device.map(|_| ttl_ms),
        },
    )?;
    Ok(token)
}

// --------------------------------------------------------- passkey login --

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyStart {
    /// With a username, that user's passkeys are allowed; without, any
    /// discoverable passkey.
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Ceremony<T: Serialize> {
    pub ceremony: String,
    pub options: T,
}

/// The credential records of `rows` (those for relying party `rp_id`, when
/// given).
fn decode_passkeys(rows: &[passkeys::StoredPasskey], rp_id: Option<&str>) -> Vec<Passkey> {
    rows.iter()
        .filter(|r| rp_id.is_none_or(|rp| r.info.rp_id == rp))
        .filter_map(|r| serde_json::from_str::<Passkey>(&r.credential).ok())
        .collect()
}

/// `POST /api/auth/passkey/options` `{username?}` (public): a sign-in
/// challenge.
pub async fn passkey_options(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ApiJson(req): ApiJson<PasskeyStart>,
) -> Result<Json<Ceremony<serde_json::Value>>, ApiError> {
    if let Err(retry) = state.sign_in_starts.allow(&ip) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many sign-in attempts from this address; try again in a minute.",
        )
        .with_retry_after(retry));
    }
    let username = req
        .username
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty() && users::validate_username(u).is_ok());
    let (public, keys) = db(&state, move |conn| {
        let public = public_url(conn)?;
        let rp_id = public.as_deref().and_then(pk::rp_id);
        let keys = match username {
            Some(u) => match users::by_username(conn, &u)? {
                Some(user) if !user.disabled => {
                    decode_passkeys(&passkeys::stored_for_user(conn, user.id)?, rp_id.as_deref())
                }
                _ => Vec::new(),
            },
            None => Vec::new(),
        };
        Ok((public, keys))
    })
    .await?;
    let rp = pk::relying_party(public.as_deref())?;
    // An unknown user (or one without passkeys) gets the username-less
    // challenge, so the answer does not tell whether the account exists.
    let (ceremony, rcr) = state.passkeys.start_login(&rp, Some(&keys))?;
    Ok(Json(Ceremony {
        ceremony,
        options: serde_json::to_value(rcr).map_err(ApiError::internal)?,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyFinish {
    pub ceremony: String,
    pub credential: PublicKeyCredential,
}

fn passkey_refused() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "passkey_rejected",
        "This passkey was not accepted.",
    )
}

/// `POST /api/auth/passkey` `{ceremony, credential}` (public): signs in
/// with a passkey. A reader-device passkey starts a long-lived session
/// capped to the reader role.
pub async fn passkey_login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    ApiJson(req): ApiJson<PasskeyFinish>,
) -> Result<Response, ApiError> {
    let attempt = match state.login_limiter.begin("\u{1}passkey", &ip) {
        Ok(a) => a,
        Err(retry) => {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!(
                    "too many failed sign-in attempts; try again in {} s",
                    retry.as_secs().max(1)
                ),
            )
            .with_retry_after(retry));
        }
    };
    let login = state.passkeys.take_login(&req.ceremony);
    let login = match login {
        Ok(l) => l,
        Err(e) => {
            state.login_limiter.refund(attempt);
            return Err(e);
        }
    };
    let public = db(&state, |conn| public_url(conn)).await?;
    let rp = pk::relying_party(public.as_deref())?;
    let cred_id = pk::credential_id(req.credential.get_credential_id());
    let handle = pk::user_handle(&rp, &req.credential).map(|(h, _)| h);
    let lookup = cred_id.clone();
    let row = db(&state, move |conn| {
        let Some(row) = passkeys::by_credential_id(conn, &lookup)? else {
            return Ok(None);
        };
        let user = users::get(conn, row.user_id)?;
        Ok(Some((row, user)))
    })
    .await?;
    let Some((row, user)) = row else {
        tracing::info!(%ip, "passkey sign-in with an unknown passkey");
        return Err(passkey_refused());
    };
    if public.as_deref().and_then(pk::rp_id).as_deref() != Some(row.info.rp_id.as_str()) {
        tracing::info!(%ip, "passkey sign-in with a passkey of another address");
        return Err(passkey_refused());
    }
    let Ok(mut passkey) = serde_json::from_str::<Passkey>(&row.credential) else {
        return Err(ApiError::internal("stored passkey cannot be read"));
    };
    let result = match login {
        LoginState::Login(s) => rp.finish_passkey_authentication(&req.credential, &s),
        LoginState::Discoverable(s) => {
            // The handle must be the passkey owner's.
            let owner = db(&state, {
                let handle = handle.clone();
                move |conn| {
                    Ok(match handle {
                        Some(h) => users::by_webauthn_id(conn, &h)?.map(|u| u.id),
                        None => None,
                    })
                }
            })
            .await?;
            if owner != Some(user.id) {
                tracing::info!(%ip, "passkey sign-in with a user handle of someone else");
                return Err(passkey_refused());
            }
            rp.finish_discoverable_authentication_v2(&req.credential, s, &passkey)
        }
    };
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(user = %user.username, %ip, "passkey sign-in refused: {e}");
            return Err(passkey_refused());
        }
    };
    if user.disabled {
        return Err(passkey_refused());
    }
    state.login_limiter.succeeded(attempt);
    let updated = passkey.update_credential(&result) == Some(true);
    let credential = if updated {
        serde_json::to_string(&passkey).map_err(ApiError::internal)?
    } else {
        row.credential.clone()
    };
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let reader_device = row.info.reader_device;
    let (pid, uid) = (row.info.id, user.id);
    let token = db(&state, move |conn| {
        write_tx(conn, |tx| {
            passkeys::record_use(tx, pid, &credential)?;
            if reader_device {
                start_session(
                    tx,
                    uid,
                    ua.as_deref(),
                    "reader_device",
                    Some(READER_DEVICE_TTL),
                )
            } else {
                start_session(tx, uid, ua.as_deref(), "passkey", None)
            }
        })
    })
    .await?;
    let mut user = user;
    let ttl = if reader_device {
        user.role = signin::min_role(user.role, Role::Reader);
        READER_DEVICE_TTL
    } else {
        auth::SESSION_TTL
    };
    tracing::info!(user = %user.username, reader_device, "signed in with a passkey");
    Ok((
        [(
            header::SET_COOKIE,
            auth::session_cookie_for(&state, &headers, &token, ttl),
        )],
        Json(SessionResponse {
            user,
            languages: None,
        }),
    )
        .into_response())
}

// ------------------------------------------------------- own passkeys --

/// `GET /api/me/passkeys` (signed in): the own passkeys.
pub async fn my_passkeys(
    current: CurrentUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<passkeys::PasskeyInfo>>, ApiError> {
    if current.via == AuthVia::Lan {
        return Err(ApiError::unauthorized("sign in to do this"));
    }
    let uid = current.user.id;
    Ok(Json(
        db(&state, move |conn| Ok(passkeys::for_user(conn, uid)?)).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPasskey {
    pub name: String,
    #[serde(default)]
    pub reader_device: bool,
}

/// `POST /api/me/passkeys/options` `{name, reader_device}` (signed in,
/// full session): a registration challenge.
pub async fn passkey_register_options(
    current: CurrentUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<NewPasskey>,
) -> Result<Json<Ceremony<serde_json::Value>>, ApiError> {
    current.require_full()?;
    let name = passkeys::validate_name(&req.name)?;
    let user = current.user.clone();
    let (public, handle, existing) = db(&state, move |conn| {
        let handle = users::webauthn_id(conn, user.id, pk::new_handle)?;
        let existing: Vec<Vec<u8>> =
            decode_passkeys(&passkeys::stored_for_user(conn, user.id)?, None)
                .iter()
                .map(|p| p.cred_id().clone())
                .collect();
        Ok((public_url(conn)?, handle, existing))
    })
    .await?;
    let rp = pk::relying_party(public.as_deref())?;
    let u = &current.user;
    let (ceremony, options) = state.passkeys.start_registration(
        &rp,
        u.id,
        &handle,
        &u.username,
        u.display_name.as_deref().unwrap_or(&u.username),
        existing,
        name,
        req.reader_device,
    )?;
    Ok(Json(Ceremony { ceremony, options }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterFinish {
    pub ceremony: String,
    pub credential: RegisterPublicKeyCredential,
}

/// `POST /api/me/passkeys` `{ceremony, credential}` (signed in, full
/// session): stores the new passkey (201).
pub async fn passkey_register(
    current: CurrentUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<RegisterFinish>,
) -> Result<(StatusCode, Json<passkeys::PasskeyInfo>), ApiError> {
    current.require_full()?;
    let public = db(&state, |conn| public_url(conn)).await?;
    let rp = pk::relying_party(public.as_deref())?;
    let rp_id = public.as_deref().and_then(pk::rp_id).unwrap_or_default();
    let reg =
        state
            .passkeys
            .finish_registration(&rp, &req.ceremony, current.user.id, &req.credential)?;
    let info = db(&state, move |conn| {
        Ok(passkeys::create(
            conn,
            reg.user_id,
            &reg.name,
            &reg.credential_id,
            &reg.credential,
            reg.reader_device,
            &rp_id,
        )?)
    })
    .await?;
    tracing::info!(user = %current.user.username, reader_device = info.reader_device, "passkey registered");
    Ok((StatusCode::CREATED, Json(info)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenamePasskey {
    pub name: String,
}

/// `PATCH /api/me/passkeys/{id}` `{name}` (full session).
pub async fn passkey_rename(
    current: CurrentUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<RenamePasskey>,
) -> Result<Json<passkeys::PasskeyInfo>, ApiError> {
    current.require_full()?;
    let uid = current.user.id;
    Ok(Json(
        db(&state, move |conn| {
            Ok(passkeys::rename(conn, uid, id, &req.name)?)
        })
        .await?,
    ))
}

/// `DELETE /api/me/passkeys/{id}` (full session). Deleting a reader-device
/// passkey also ends the user's reader-device sessions.
pub async fn passkey_delete(
    current: CurrentUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    current.require_full()?;
    let uid = current.user.id;
    let proxies = !state.config.trusted_proxies.is_empty();
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            let gone =
                signin::keep_access(tx, proxies, uid, |tx| Ok(passkeys::delete(tx, uid, id)?))?;
            if gone.reader_device {
                sessions::delete_reader_devices(tx, uid)?;
            }
            Ok(())
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------- linked OIDC accounts --

/// `GET /api/me/identities` (signed in): the own linked OIDC accounts.
pub async fn my_identities(
    current: CurrentUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<identities::Identity>>, ApiError> {
    if current.via == AuthVia::Lan {
        return Err(ApiError::unauthorized("sign in to do this"));
    }
    let uid = current.user.id;
    Ok(Json(
        db(&state, move |conn| Ok(identities::for_user(conn, uid)?)).await?,
    ))
}

/// `DELETE /api/me/identities/{id}` (full session): unlinks an account.
pub async fn identity_delete(
    current: CurrentUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    current.require_full()?;
    let uid = current.user.id;
    let proxies = !state.config.trusted_proxies.is_empty();
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            signin::keep_access(tx, proxies, uid, |tx| Ok(identities::delete(tx, uid, id)?))
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------- Manage › Sign-in --

/// The settings as shown to admins.
#[derive(Debug, Serialize)]
pub struct SignInView {
    pub password: signin::PasswordSettings,
    pub oidc: signin::OidcSettings,
    pub trusted_header: signin::HeaderSettings,
    /// A client secret is stored (it is never returned).
    pub has_client_secret: bool,
    /// The redirect URI to register at the provider (needs a public URL).
    pub redirect_uri: Option<String>,
    pub public_url: Option<String>,
    /// `MANUALHIVE_TRUSTED_PROXIES` is set (trusted headers need it).
    pub trusted_proxies_configured: bool,
    /// The outbound switch `sign_in` is on.
    pub outbound_enabled: bool,
}

fn view(conn: &Connection, state: &AppState) -> Result<SignInView, ApiError> {
    let s = signin::load(conn)?;
    let public = public_url(conn)?;
    Ok(SignInView {
        password: s.password,
        oidc: s.oidc,
        trusted_header: s.trusted_header,
        has_client_secret: signin::client_secret(conn)?.is_some(),
        redirect_uri: public.as_deref().map(redirect_uri),
        public_url: public,
        trusted_proxies_configured: !state.config.trusted_proxies.is_empty(),
        outbound_enabled: outbound::feature_enabled(conn, outbound::SIGN_IN)?,
    })
}

/// `GET /api/settings/sign-in` (admins).
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<SignInView>, ApiError> {
    let st = state.clone();
    Ok(Json(db(&state, move |conn| view(conn, &st)).await?))
}

/// `GET /api/settings/sign-in/recovery` (admins): the sign-in recovery
/// actions run with `manualhive admin` (newest first, at most 50), kept as
/// an audit record. Never shows passwords (none are stored).
pub async fn get_recovery(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<signin::recovery::Notice>>, ApiError> {
    let mut notices = db(&state, |conn| {
        signin::recovery::notices(conn).map_err(ApiError::internal)
    })
    .await?;
    notices.reverse();
    Ok(Json(notices))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SignInInput {
    pub password: signin::PasswordSettings,
    pub oidc: signin::OidcSettings,
    pub trusted_header: signin::HeaderSettings,
    /// Absent: keep; empty: remove; else the new secret.
    pub client_secret: Option<String>,
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::bad_request(msg)
}

fn clean_text(v: &str, what: &str, max: usize, required: bool) -> Result<String, ApiError> {
    let v = v.trim();
    if required && v.is_empty() {
        return Err(bad(format!("{what} is required")));
    }
    if v.chars().count() > max {
        return Err(bad(format!("{what} must be at most {max} characters")));
    }
    if v.chars().any(char::is_control) {
        return Err(bad(format!("{what} must not contain control characters")));
    }
    Ok(v.to_owned())
}

/// Headers a forward-auth proxy must never be trusted for.
const FORBIDDEN_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "host",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "forwarded",
    "origin",
    auth::CSRF_HEADER,
];

fn header_name(v: &str, what: &str, required: bool) -> Result<String, ApiError> {
    let v = v.trim().to_ascii_lowercase();
    if v.is_empty() {
        return if required {
            Err(bad(format!("{what} is required")))
        } else {
            Ok(v)
        };
    }
    if v.len() > 64 || header::HeaderName::from_bytes(v.as_bytes()).is_err() {
        return Err(bad(format!("{what} is not a valid header name")));
    }
    if FORBIDDEN_HEADERS.contains(&v.as_str()) {
        return Err(bad(format!("{what} cannot be {v}")));
    }
    Ok(v)
}

/// Checks and normalizes submitted settings.
pub fn validate(input: &SignInInput, has_public_url: bool) -> Result<SignInSettings, ApiError> {
    let o = &input.oidc;
    let enabled = o.enabled;
    let issuer = o.issuer.trim().to_owned();
    if !issuer.is_empty() || enabled {
        oidc::check_issuer(&issuer).map_err(bad)?;
    }
    let mut scopes: Vec<String> = Vec::new();
    for sc in &o.scopes {
        let sc = sc.trim();
        if sc.is_empty() || sc == "openid" {
            continue;
        }
        if sc.len() > 64
            || !sc
                .bytes()
                .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
        {
            return Err(bad(format!("{sc:?} is not a valid scope")));
        }
        if !scopes.iter().any(|x| x == sc) {
            scopes.push(sc.to_owned());
        }
    }
    if scopes.len() > signin::MAX_SCOPES {
        return Err(bad(format!("at most {} scopes", signin::MAX_SCOPES)));
    }
    if o.group_roles.len() > signin::MAX_GROUP_ROLES {
        return Err(bad(format!(
            "at most {} group mappings",
            signin::MAX_GROUP_ROLES
        )));
    }
    let group_roles = o
        .group_roles
        .iter()
        .map(|g| {
            Ok(GroupRole {
                group: clean_text(&g.group, "a group name", 200, true)?,
                role: g.role,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let groups_claim = clean_text(&o.groups_claim, "the groups claim", 64, false)?;
    let oidc = signin::OidcSettings {
        enabled,
        name: clean_text(&o.name, "the provider name", 40, enabled)?,
        issuer,
        client_id: clean_text(&o.client_id, "the client ID", 255, enabled)?,
        scopes,
        link_by_email: o.link_by_email,
        auto_provision: o.auto_provision,
        default_role: o.default_role,
        groups_claim: if groups_claim.is_empty() {
            "groups".into()
        } else {
            groups_claim
        },
        group_roles,
    };
    if enabled && !has_public_url {
        return Err(ApiError::bad_request_code(
            "no_public_url",
            "OIDC needs the household's public address for its redirect URI (Manage › Settings).",
        ));
    }
    let h = &input.trusted_header;
    let trusted_header = signin::HeaderSettings {
        enabled: h.enabled,
        user_header: header_name(&h.user_header, "the user header", h.enabled)?,
        name_header: header_name(&h.name_header, "the name header", false)?,
        auto_provision: h.auto_provision,
        default_role: h.default_role,
    };
    if let Some(secret) = &input.client_secret
        && (secret.len() > 1024 || secret.chars().any(char::is_control))
    {
        return Err(bad("the client secret is invalid"));
    }
    Ok(SignInSettings {
        password: input.password.clone(),
        oidc,
        trusted_header,
    })
}

fn origin_of(issuer: &str) -> Option<String> {
    url::Url::parse(issuer.trim())
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

/// `PUT /api/settings/sign-in` (admins): saves the settings. The client
/// secret is write-only (absent: kept, empty: removed); changing the
/// issuer's origin while a secret is stored requires entering it again
/// (400 `secret_required`). A configuration under which no admin could
/// sign in is refused (409 `would_lock_out`).
pub async fn put_settings(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SignInInput>,
) -> Result<Json<SignInView>, ApiError> {
    let st = state.clone();
    let proxies = !state.config.trusted_proxies.is_empty();
    let v = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let new = validate(&input, public_url(tx)?.is_some())?;
            let admins_before = signin::admin_access(tx, proxies)?;
            let old = signin::load(tx)?;
            let stored = signin::client_secret(tx)?.is_some();
            if stored
                && input.client_secret.is_none()
                && origin_of(&old.oidc.issuer) != origin_of(&new.oidc.issuer)
            {
                return Err(ApiError::bad_request_code(
                    "secret_required",
                    "The issuer moved to another server: enter the client secret again (or clear it).",
                ));
            }
            signin::save(tx, &new)?;
            if let Some(secret) = &input.client_secret {
                signin::set_client_secret(tx, Some(secret))?;
            }
            signin::check_admin_access(tx, proxies, admins_before)?;
            view(tx, &st)
        })
    })
    .await?;
    state.oidc.forget_provider();
    tracing::info!(
        by = %admin.user.username,
        oidc = v.oidc.enabled,
        trusted_header = v.trusted_header.enabled,
        password_non_admins = v.password.non_admins,
        "sign-in settings changed"
    );
    Ok(Json(v))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestInput {
    /// An issuer to try instead of the saved one.
    pub issuer: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub issuer: String,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub jwks_uri: Option<String>,
    /// Usable signature keys published by the provider (symmetric and
    /// unsupported key types are not counted).
    pub keys: usize,
    pub message: Option<String>,
}

/// `POST /api/settings/sign-in/test` `{issuer?}` (admins): fetches the
/// discovery document and keys of the (given or saved) issuer and reports
/// what was found. Nothing is saved.
pub async fn test_settings(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<TestInput>,
) -> Result<Json<TestResult>, ApiError> {
    let (mut s, secret, allow_private, enabled) = db(&state, |conn| {
        Ok((
            signin::load(conn)?,
            signin::client_secret(conn)?,
            outbound::allow_private(conn)?,
            outbound::feature_enabled(conn, outbound::SIGN_IN)?,
        ))
    })
    .await?;
    if !enabled {
        return Err(ApiError::forbidden_code(
            "feature_disabled",
            "Sign-in with an identity provider is switched off (outbound feature sign_in)",
        ));
    }
    if let Some(i) = input.issuer.filter(|i| !i.trim().is_empty()) {
        s.oidc.issuer = i.trim().to_owned();
    }
    oidc::check_issuer(&s.oidc.issuer).map_err(bad)?;
    let ctx = Ctx {
        db: &state.db,
        settings: &s.oidc,
        secret: secret.as_ref(),
        allow_private,
        user_id: Some(admin.user.id),
    };
    let issuer = s.oidc.issuer.trim().to_owned();
    Ok(Json(match state.oidc.discover(&ctx).await {
        Ok(p) => TestResult {
            ok: true,
            issuer: p.issuer,
            authorization_endpoint: Some(p.authorization_endpoint.to_string()),
            token_endpoint: Some(p.token_endpoint.to_string()),
            jwks_uri: Some(p.jwks_uri.to_string()),
            keys: p.jwks.usable(),
            message: None,
        },
        Err(e) => TestResult {
            ok: false,
            issuer,
            authorization_endpoint: None,
            token_endpoint: None,
            jwks_uri: None,
            keys: 0,
            message: Some(signin::scrub(&e, secret.as_ref())),
        },
    }))
}
