//! First-run setup, login, logout and `GET /api/me`.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_core::domain::Role;
use manualhive_db::rusqlite::TransactionBehavior;
use manualhive_db::users::User;
use manualhive_db::{now_ms, sessions, settings, users};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, db};
use crate::AppState;
use crate::auth::{self, AdminUser, AuthVia, ClientIp, CurrentUser};

/// Settings key holding the household languages (ISO 639 codes, JSON array).
pub const LANGUAGES_KEY: &str = settings::LANGUAGES;
const MAX_LANGUAGES: usize = 10;

#[derive(Debug, Serialize)]
pub struct SetupStatus {
    pub needs_setup: bool,
}

pub async fn setup_status(State(state): State<AppState>) -> Result<Json<SetupStatus>, ApiError> {
    let n = db(&state, |conn| Ok(users::count(conn)?)).await?;
    Ok(Json(SetupStatus {
        needs_setup: n == 0,
    }))
}

#[derive(Debug, Deserialize)]
pub struct SetupRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Household languages; defaults to `["en"]` when omitted.
    #[serde(default)]
    pub languages: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct SessionResponse {
    pub user: User,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
}

/// Lowercases, checks (`^[a-z]{2,3}$`, ISO 639-1/-3 style), dedupes.
fn validate_languages(langs: Vec<String>) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for l in langs {
        let l = l.trim().to_ascii_lowercase();
        if !(2..=3).contains(&l.len()) || !l.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(ApiError::bad_request(format!(
                "invalid language code {l:?} (expected ISO 639 codes like \"de\", \"en\")"
            )));
        }
        if !out.contains(&l) {
            out.push(l);
        }
    }
    if out.is_empty() {
        return Err(ApiError::bad_request("at least one language is required"));
    }
    if out.len() > MAX_LANGUAGES {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_LANGUAGES} languages"
        )));
    }
    Ok(out)
}

/// Creates a session for `user_id` and returns the cookie secret.
fn start_session(
    conn: &manualhive_db::rusqlite::Connection,
    user_id: i64,
    user_agent: Option<&str>,
) -> Result<String, ApiError> {
    let token = auth::random_hex(32);
    let ttl = i64::try_from(auth::SESSION_TTL.as_millis()).unwrap_or(i64::MAX);
    sessions::create(
        conn,
        &auth::hash_token(&token),
        user_id,
        now_ms() + ttl,
        user_agent,
    )?;
    Ok(token)
}

fn user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// Whether first-run setup may be completed over this request.
/// Before the first account exists, whoever completes setup becomes admin.
/// A web page elsewhere can reach a server in the home network through DNS
/// rebinding (its own name made to resolve to the server's address, so the
/// browser treats the request as same-origin and CSRF rules do not stop
/// it), but then the request names the attacker's host. So setup is only
/// accepted when the `Host` is a home-network name (an IP literal,
/// `localhost`, a single-label name, a `.local`/`.lan`/`.home`/
/// `.home.arpa`/`.internal`/`.localdomain`/`.localhost` name, as for the
/// home-network reader) or when the request comes through a trusted proxy
/// (`MANUALHIVE_TRUSTED_PROXIES`, e.g. Home Assistant Ingress or a reverse
/// proxy for a public name). A request without `Host` is not a browser's.
///
/// Behind a trusted proxy any `Host` is accepted: the proxy decides which
/// names reach the server. A proxy with a catch-all virtual host (one that
/// forwards requests for any name) can therefore be reached by a rebound
/// name; SECURITY.md asks such setups to finish setup before exposing it.
fn setup_host_allowed(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<std::net::IpAddr>,
) -> bool {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(crate::lan::host_name)
    else {
        return true;
    };
    host.is_some_and(|h| crate::lan::host_allowed(&h, None, &[]))
        || peer.is_some_and(|p| auth::is_trusted_proxy(p, &state.config.trusted_proxies))
}

/// `POST /api/setup`: creates the first admin, stores the household languages
/// and signs the admin in. Only allowed while no user exists (else 409) and
/// under a home-network host or through a trusted proxy (else 403
/// `setup_host`, see [`setup_host_allowed`]).
pub async fn setup(
    State(state): State<AppState>,
    extensions: axum::http::Extensions,
    headers: HeaderMap,
    ApiJson(req): ApiJson<SetupRequest>,
) -> Result<Response, ApiError> {
    let peer = extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip());
    if !setup_host_allowed(&state, &headers, peer) {
        return Err(ApiError::forbidden_code(
            "setup_host",
            "first-run setup is only accepted on the server's address in the home network \
             (an IP address, a single-label name or a .local/.lan/.home.arpa name) or through \
             a proxy listed in MANUALHIVE_TRUSTED_PROXIES. Names such as nas.fritz.box or \
             nas.tailnet.ts.net are not accepted for setup: open the setup page once by the \
             server's IP address (for example http://192.168.1.10:8080/), create the admin \
             account, then use any name",
        ));
    }
    let languages = validate_languages(req.languages.unwrap_or_else(|| vec!["en".into()]))?;
    users::validate_username(&req.username)?;
    auth::validate_password(&req.password)?;
    // Cheap pre-check so a finished install does not burn CPU on hashing.
    if db(&state, |conn| Ok(users::count(conn)?)).await? > 0 {
        return Err(setup_done());
    }
    let hash = auth::hash_password_async(req.password).await?;
    let ua = user_agent(&headers);
    let langs = languages.clone();
    let (user, token) = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if users::count(&tx)? > 0 {
            return Err(setup_done());
        }
        let user = users::create(
            &tx,
            &req.username,
            req.display_name.as_deref(),
            &hash,
            Role::Admin,
        )?;
        settings::set(&tx, LANGUAGES_KEY, &langs)?;
        let token = start_session(&tx, user.id, ua.as_deref())?;
        tx.commit()?;
        Ok((user, token))
    })
    .await?;
    tracing::info!(user = %user.username, "first-run setup completed");
    Ok((
        StatusCode::CREATED,
        [(
            header::SET_COOKIE,
            auth::session_cookie(&state, &headers, &token),
        )],
        Json(SessionResponse {
            user,
            languages: Some(languages),
        }),
    )
        .into_response())
}

fn setup_done() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "setup_done",
        "setup has already been completed",
    )
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// `POST /api/auth/login`: 200 + session cookie, 401 on bad credentials, 429
/// when throttled (see [`auth::LoginLimiter`]).
pub async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    ApiJson(req): ApiJson<LoginRequest>,
) -> Result<Response, ApiError> {
    // No account can have a username that fails validation; refuse those
    // before they reach the limiter (or anything else) as wrong credentials.
    if users::validate_username(&req.username).is_err() {
        tracing::info!(%ip, "failed sign-in (invalid username)");
        return Err(ApiError::unauthorized("wrong username or password"));
    }
    // Reserve the attempt before any work, so parallel requests cannot all
    // slip past the limit while their passwords are being checked.
    let attempt = match state.login_limiter.begin(&req.username, &ip) {
        Ok(attempt) => attempt,
        Err(retry) => {
            let secs = retry.as_secs().max(1);
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!("too many failed sign-in attempts; try again in {secs} s"),
            )
            .with_retry_after(retry));
        }
    };
    let username = req.username.clone();
    let creds = if req.password.len() > auth::MAX_PASSWORD_BYTES {
        None
    } else {
        db(&state, move |conn| {
            Ok(users::get_credentials(conn, &username)?)
        })
        .await?
    };
    let (user, phc) = match creds {
        Some((user, phc)) if !user.disabled => (Some(user), phc),
        _ => (None, None),
    };
    let ok = match auth::verify_password_async(req.password, phc).await {
        Ok(ok) => ok,
        Err(e) => {
            // Not the client's fault (e.g. 503 busy): do not count it.
            state.login_limiter.refund(attempt);
            return Err(e);
        }
    };
    let Some(user) = user.filter(|_| ok) else {
        // The reserved attempt stays counted as a failure.
        tracing::info!(username = %req.username, %ip, "failed sign-in");
        return Err(ApiError::unauthorized("wrong username or password"));
    };
    state.login_limiter.succeeded(attempt);
    let policy = db(&state, |conn| crate::signin::load(conn)).await?;
    if !crate::signin::password_allowed(&policy, user.role) {
        tracing::info!(username = %req.username, %ip, "password sign-in refused (switched off for non-admins)");
        return Err(ApiError::forbidden_code(
            "password_login_disabled",
            "Password sign-in is switched off for your account. Use the identity provider or a passkey.",
        ));
    }
    let ua = user_agent(&headers);
    let user_id = user.id;
    let token = db(&state, move |conn| {
        sessions::purge_expired(conn)?;
        start_session(conn, user_id, ua.as_deref())
    })
    .await?;
    Ok((
        [(
            header::SET_COOKIE,
            auth::session_cookie(&state, &headers, &token),
        )],
        Json(SessionResponse {
            user,
            languages: None,
        }),
    )
        .into_response())
}

/// `POST /api/auth/logout`: ends the cookie session (if any) and clears the
/// cookie. Always 204, also for anonymous or Bearer requests.
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(token) = auth::session_token(&headers) {
        let hash = auth::hash_token(&token);
        db(&state, move |conn| {
            sessions::delete_by_token_hash(conn, &hash)?;
            Ok(())
        })
        .await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            auth::clear_session_cookie(&state, &headers),
        )],
    )
        .into_response())
}

#[derive(Debug, Serialize)]
pub struct Me {
    pub user: User,
    pub auth: AuthVia,
    /// The spaces the user may see, with the role in each; the web
    /// app shows a switcher when there is more than one.
    pub spaces: Vec<super::spaces::SpaceView>,
}

/// `GET /api/me`: the signed-in user, how they authenticated and their
/// spaces.
pub async fn me(current: CurrentUser, State(state): State<AppState>) -> Result<Json<Me>, ApiError> {
    let access = current.spaces.clone();
    let spaces = db(&state, move |conn| {
        super::spaces::views(conn, &access, false)
    })
    .await?;
    Ok(Json(Me {
        user: current.user,
        auth: current.via,
        spaces,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordChange {
    pub current_password: String,
    pub new_password: String,
}

/// `PUT /api/me/password` `{current_password, new_password}`: changes the
/// signed-in user's own password. The current password is checked (and
/// throttled like a sign-in); 403 `wrong_password` when it does not match.
/// Every other session of the user is ended; the current one stays.
pub async fn change_password(
    current: CurrentUser,
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ApiJson(req): ApiJson<PasswordChange>,
) -> Result<StatusCode, ApiError> {
    current.require_full()?;
    auth::validate_password(&req.new_password)?;
    let user = current.user;
    let attempt = match state.login_limiter.begin(&user.username, &ip) {
        Ok(attempt) => attempt,
        Err(retry) => {
            let secs = retry.as_secs().max(1);
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!("too many failed attempts; try again in {secs} s"),
            )
            .with_retry_after(retry));
        }
    };
    let username = user.username.clone();
    let phc = if req.current_password.len() > auth::MAX_PASSWORD_BYTES {
        None
    } else {
        db(&state, move |conn| {
            Ok(users::get_credentials(conn, &username)?.and_then(|(_, phc)| phc))
        })
        .await?
    };
    let ok = match auth::verify_password_async(req.current_password, phc).await {
        Ok(ok) => ok,
        Err(e) => {
            state.login_limiter.refund(attempt);
            return Err(e);
        }
    };
    if !ok {
        tracing::info!(user = %user.username, %ip, "password change with a wrong current password");
        return Err(ApiError::forbidden_code(
            "wrong_password",
            "the current password is wrong",
        ));
    }
    state.login_limiter.succeeded(attempt);
    let hash = auth::hash_password_async(req.new_password).await?;
    let keep = match current.via {
        AuthVia::Session { session_id, .. } => Some(session_id),
        AuthVia::Token { .. } | AuthVia::HomeAssistant { .. } | AuthVia::Header | AuthVia::Lan => {
            None
        }
    };
    let user_id = user.id;
    db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        users::update(
            &tx,
            user_id,
            &users::UserUpdate {
                display_name: None,
                role: None,
                disabled: None,
                password_hash: Some(&hash),
            },
        )?;
        match keep {
            Some(id) => sessions::delete_others(&tx, user_id, id)?,
            None => sessions::delete_for_user(&tx, user_id)?,
        };
        tx.commit()?;
        Ok(())
    })
    .await?;
    tracing::info!(user = %user.username, "own password changed");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Languages {
    pub languages: Vec<String>,
}

/// `GET /api/settings/languages` (any signed-in user): the household
/// languages.
pub async fn get_languages(
    _: CurrentUser,
    State(state): State<AppState>,
) -> Result<Json<Languages>, ApiError> {
    let languages = db(&state, |conn| {
        Ok(settings::get::<Vec<String>>(conn, LANGUAGES_KEY)?)
    })
    .await?
    .unwrap_or_else(|| vec!["en".into()]);
    Ok(Json(Languages { languages }))
}

/// `PUT /api/settings/languages` `{languages: [...]}` (admins): ISO 639
/// codes, 1–10. Affects OCR and language detection of pages processed from
/// now on.
pub async fn put_languages(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<Languages>,
) -> Result<Json<Languages>, ApiError> {
    let languages = validate_languages(req.languages)?;
    let langs = languages.clone();
    let cleared = db(&state, move |conn| {
        let tx = conn.transaction()?;
        settings::set(&tx, LANGUAGES_KEY, &langs)?;
        // "My language only" must stay one of the household languages: a
        // preference for a removed language is cleared (search shows all
        // languages again for that user).
        let keep: Vec<String> = langs
            .iter()
            .map(|l| manualhive_ingest::lang::page_code(l))
            .collect();
        let cleared = users::clear_language_only_except(&tx, &keep)?;
        tx.commit()?;
        Ok(cleared)
    })
    .await?;
    tracing::info!(
        by = %admin.user.username,
        ?languages,
        cleared_preferences = cleared,
        "household languages changed"
    );
    Ok(Json(Languages { languages }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    /// "My language only": a household language code, or `null` for all
    /// languages.
    pub language_only: Option<String>,
}

/// `PUT /api/me/preferences` `{language_only: "en" | null}` (any signed-in
/// user, own preferences): search then shows only pages in that language
/// (`hidden_other_languages` counts the others). The language must be one
/// of the household languages; it is stored as the code pages carry
/// (ISO 639-1, `deu` → `de`). Returns the user.
pub async fn put_preferences(
    current: CurrentUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<Preferences>,
) -> Result<Json<User>, ApiError> {
    let user_id = current.user.id;
    let user = db(&state, move |conn| {
        let lang = match req.language_only.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(l) => {
                let household: Vec<String> =
                    settings::get(conn, LANGUAGES_KEY)?.unwrap_or_else(|| vec!["en".into()]);
                let code = manualhive_ingest::lang::page_code(l);
                if !household
                    .iter()
                    .any(|h| manualhive_ingest::lang::page_code(h) == code)
                {
                    return Err(ApiError::bad_request(format!(
                        "{l:?} is not one of the household languages ({})",
                        household.join(", ")
                    )));
                }
                Some(code)
            }
        };
        Ok(users::set_language_only(conn, user_id, lang.as_deref())?)
    })
    .await?;
    Ok(Json(user))
}
