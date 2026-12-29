//! Assist without set-up inside the Home Assistant app: the
//! app publishes its MCP server to Home Assistant through the Supervisor's
//! discovery, with a dedicated read-only token, so Home Assistant (2026.10
//! and later) offers to add the "Model Context Protocol" integration for
//! it and Assist can use the tools.
//!
//! Runs only inside the app: the start script sets
//! `MANUALHIVE_HA_MCP_DISCOVERY` (the app option `assist_discovery`, off
//! by default), `MANUALHIVE_HA_MCP_URL` (the app's internal host
//! name) and `MANUALHIVE_MCP_NETWORKS` (Home Assistant Core's address on
//! the internal network, so `/mcp` answers Home Assistant's requests with
//! the app's token even while the admin switch is off, and nothing else);
//! the Supervisor sets `SUPERVISOR_TOKEN`. Outside the app, and inside it
//! with the option off, none of this exists: no token, no Supervisor
//! request (unless an earlier start published something, which is then
//! withdrawn), no `/mcp` on the internal network.
//!
//! **The token.** An API token of scope `mcp` (reader level) named
//! [`TOKEN_NAME`], owned by the oldest enabled admin (tokens belong to an
//! account; MCP caps it to the reader role). Its secret is kept in the
//! integration secret store ([`manualhive_db::integrations::HA_APP_MCP_TOKEN`])
//! so every start reuses it, and is never logged or returned by the API.
//! It is replaced when it stopped working (expired, owner disabled or
//! deleted) but not when an admin revoked it under Manage › MCP: then
//! Assist stays off until the app option is switched off and on again.
//! Before the first account exists there is no owner yet; the server
//! checks again every minute until the setup page has been used. Failed
//! Supervisor requests are retried with a growing pause ([`Backoff`]),
//! permanent refusals not at all.
//!
//! **Discovery.** `POST http://supervisor/discovery` with the Supervisor's
//! token and `{"service": "mcp", "config": {"url", "token"}}`; the
//! Supervisor keeps one message per app and service, so sending it again
//! at every start updates the same entry (the same `uuid`) and Home
//! Assistant updates its config entry. With the option off, a message
//! published earlier is removed (`DELETE /discovery/<uuid>`) and the token
//! revoked. Every request goes through the outbound ledger
//! ([`manualhive_db::outbound::HA_APP`]); its switch is the app option.

use std::time::Duration;

use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{integrations, outbound, settings, users};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::AppState;
use crate::api::{ApiError, write_tx};
use crate::fetch::{self, Call, Ledger, Policy};

/// The name of the app's MCP token (Manage › MCP lists it).
pub const TOKEN_NAME: &str = "Home Assistant Assist (app)";
/// Settings key of [`Published`].
pub const STATE_KEY: &str = "ha_app_mcp";
/// The Supervisor's address inside the app.
pub const SUPERVISOR_URL: &str = "http://supervisor";
/// How the background task retries: every [`Backoff::first`] while there
/// is no admin yet (no request goes out then), for at most
/// [`Backoff::owner_checks`] checks; after a Supervisor error that may
/// pass (5xx, 408, 429, no answer) after `first`, doubling up to
/// [`Backoff::cap`], for at most [`Backoff::max_calls`] Supervisor
/// requests in all (each is a ledger row). A permanent refusal (any other
/// 4xx) is logged once and not retried until the next start.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    pub first: Duration,
    pub cap: Duration,
    pub max_calls: u32,
    pub owner_checks: u32,
}

/// The app's [`Backoff`]: 1 min doubling to 30 min, at most 48 requests
/// (about a day), waiting a day of minutes for the first account.
pub const BACKOFF: Backoff = Backoff {
    first: Duration::from_secs(60),
    cap: Duration::from_secs(30 * 60),
    max_calls: 48,
    owner_checks: 24 * 60,
};

impl Backoff {
    /// The wait after the `failures`-th failed request (1-based).
    pub fn delay(&self, failures: u32) -> Duration {
        let factor = 1u32 << failures.saturating_sub(1).min(20);
        self.first.saturating_mul(factor).min(self.cap)
    }
}

/// A request to the Supervisor that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// What went wrong (never a secret).
    pub message: String,
    /// The Supervisor's HTTP status, if it answered.
    pub status: Option<u16>,
}

impl Failure {
    fn other(message: impl Into<String>) -> Failure {
        Failure {
            message: message.into(),
            status: None,
        }
    }

    /// A refusal that will not change by trying again (a 4xx other than
    /// 408 and 429).
    pub fn permanent(&self) -> bool {
        self.status
            .is_some_and(|s| (400..500).contains(&s) && s != 408 && s != 429)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The Supervisor API: its address and the app's Supervisor token.
#[derive(Clone)]
pub struct Supervisor {
    pub base: url::Url,
    pub token: String,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("base", &self.base.as_str())
            .field("token", &"…")
            .finish()
    }
}

impl Supervisor {
    /// From `SUPERVISOR_TOKEN` (set by the Supervisor in every app); `None`
    /// outside an app.
    pub fn from_env() -> Option<Supervisor> {
        let token = std::env::var("SUPERVISOR_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())?;
        Some(Supervisor {
            base: url::Url::parse(SUPERVISOR_URL).ok()?,
            token: token.trim().to_owned(),
        })
    }
}

/// What was published (settings [`STATE_KEY`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Published {
    /// The app's token (its secret is in the secret store).
    pub token_id: Option<i64>,
    /// The Supervisor's discovery message.
    pub uuid: Option<String>,
    /// The address published.
    pub url: Option<String>,
}

/// The id of the token the app published (`None` when Assist discovery
/// never published one, or withdrew it).
pub fn app_token_id(conn: &Connection) -> Result<Option<i64>, manualhive_db::DbError> {
    Ok(settings::get::<Published>(conn, STATE_KEY)?.and_then(|p| p.token_id))
}

fn load(conn: &Connection) -> Result<Published, String> {
    settings::get::<Published>(conn, STATE_KEY)
        .map(Option::unwrap_or_default)
        .map_err(|e| e.to_string())
}

fn save(conn: &Connection, p: &Published) -> Result<(), String> {
    settings::set(conn, STATE_KEY, p).map_err(|e| e.to_string())
}

/// The token for Home Assistant, when there is one to publish.
#[derive(PartialEq, Eq)]
pub enum TokenState {
    /// Ready (the secret).
    Ready(String),
    /// An admin revoked it: Assist stays off until the option is toggled.
    Revoked,
    /// No enabled admin yet (before setup) to own it.
    NoOwner,
}

impl std::fmt::Debug for TokenState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TokenState::Ready(_) => "Ready(…)",
            TokenState::Revoked => "Revoked",
            TokenState::NoOwner => "NoOwner",
        })
    }
}

/// Reuses the app's token, or creates it (see the module docs).
pub fn ensure_token(conn: &Connection) -> Result<TokenState, String> {
    let err = |e: manualhive_db::DbError| e.to_string();
    let mut state = load(conn)?;
    let secret = integrations::secret(conn, integrations::HA_APP_MCP_TOKEN).map_err(err)?;
    if let Some(id) = state.token_id {
        match api_tokens::get(conn, id) {
            Ok(t) if t.revoked_at.is_some() => return Ok(TokenState::Revoked),
            Ok(t) => {
                let works = match &secret {
                    Some(s) => api_tokens::active_by_hash(conn, &crate::auth::hash_token(s))
                        .map_err(err)?
                        .is_some_and(|a| a.id == t.id && a.scope == Scope::Mcp.as_str()),
                    None => false,
                };
                if works {
                    return Ok(TokenState::Ready(secret.unwrap_or_default()));
                }
                // Expired, its owner disabled, or the secret lost: replace.
                api_tokens::revoke(conn, t.id).map_err(err)?;
            }
            // Deleted with its owner: replace.
            Err(manualhive_db::DbError::NotFound(_)) => {}
            // Anything else is an error, not a reason for a new token.
            Err(e) => return Err(err(e)),
        }
    }
    let Some(owner) = users::list(conn)
        .map_err(err)?
        .into_iter()
        .filter(|u| u.role == manualhive_core::Role::Admin && !u.disabled)
        .min_by_key(|u| u.id)
    else {
        return Ok(TokenState::NoOwner);
    };
    let (secret, prefix) = crate::auth::new_api_token();
    let token = api_tokens::create_scoped(
        conn,
        owner.id,
        TOKEN_NAME,
        &crate::auth::hash_token(&secret),
        &prefix,
        None,
        Scope::Mcp,
    )
    .map_err(err)?;
    integrations::set_secret(conn, integrations::HA_APP_MCP_TOKEN, Some(&secret)).map_err(err)?;
    state.token_id = Some(token.id);
    save(conn, &state)?;
    tracing::info!(
        owner = %owner.username,
        token = %token.prefix,
        "created the MCP token for Home Assistant Assist"
    );
    Ok(TokenState::Ready(secret))
}

/// The outcome of [`publish`] or [`withdraw`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Home Assistant has the address and token (the discovery `uuid`).
    Published(String),
    /// Waiting for the first admin account (try again later).
    NoOwner,
    /// The token was revoked by an admin: nothing is published.
    Revoked,
    /// The earlier discovery was removed and its token revoked.
    Withdrawn,
    /// Nothing was published before: nothing to do.
    Nothing,
}

fn ledger(state: &AppState) -> Ledger {
    Ledger {
        db: state.db.clone(),
        feature: outbound::HA_APP,
        user_id: None,
    }
}

fn policy() -> Policy {
    Policy {
        // The Supervisor is on the app's internal network.
        allow_private: true,
        allow_aggregators: true,
        max_bytes: 64 * 1024,
        total_timeout: Duration::from_secs(20),
    }
}

/// One request to the Supervisor; the JSON answer on a 2xx.
async fn supervisor(
    state: &AppState,
    sup: &Supervisor,
    path: &str,
    body: Option<&[u8]>,
    delete: bool,
) -> Result<serde_json::Value, Failure> {
    let url = sup
        .base
        .join(path)
        .map_err(|e| Failure::other(e.to_string()))?;
    let headers = [("Authorization", format!("Bearer {}", sup.token))];
    let call = Call {
        accept: "application/json",
        headers: &headers,
        body: body.map(|b| ("application/json", b)),
        delete,
        trusted: None,
        check: fetch::check_ip,
    };
    let ledger = ledger(state);
    let answer = fetch::call(&ledger, &policy(), url, &call)
        .await
        .map_err(|e| Failure::other(e.to_string()))?;
    let (resp, answered) = answer.split();
    let bytes = resp.bytes().await;
    let (len, read_err) = match &bytes {
        Ok(b) => (Some(b.len() as u64), None),
        Err(e) => (None, Some(e.to_string())),
    };
    answered.log(&ledger, len, read_err.clone()).await;
    if let Some(e) = read_err {
        return Err(Failure::other(e));
    }
    let status = answered.status;
    let bytes = bytes.unwrap_or_default();
    if !(200..300).contains(&status) {
        let msg = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or_default();
        return Err(Failure {
            message: format!("the Supervisor answered {status} {msg}")
                .trim()
                .to_owned(),
            status: Some(status),
        });
    }
    Ok(serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

/// Publishes `url` with the app's token (see the module docs).
pub async fn publish(state: &AppState, sup: &Supervisor, url: &str) -> Result<Outcome, Failure> {
    let token = crate::api::db(state, |conn| {
        write_tx(conn, |tx| ensure_token(tx).map_err(ApiError::internal))
    })
    .await
    .map_err(|e| Failure::other(e.message))?;
    let secret = match token {
        TokenState::Ready(s) => s,
        TokenState::Revoked => return Ok(Outcome::Revoked),
        TokenState::NoOwner => return Ok(Outcome::NoOwner),
    };
    let body = json!({"service": "mcp", "config": {"url": url, "token": secret}}).to_string();
    let answer = supervisor(state, sup, "discovery", Some(body.as_bytes()), false).await?;
    // `{"result": "ok", "data": {"uuid": ...}}`.
    let uuid = answer["data"]["uuid"]
        .as_str()
        .or_else(|| answer["uuid"].as_str())
        .unwrap_or_default()
        .to_owned();
    let (u, id) = (url.to_owned(), uuid.clone());
    crate::api::db(state, move |conn| {
        write_tx(conn, |tx| {
            let mut p = load(tx).map_err(ApiError::internal)?;
            p.uuid = (!id.is_empty()).then_some(id);
            p.url = Some(u);
            save(tx, &p).map_err(ApiError::internal)
        })
    })
    .await
    .map_err(|e| Failure::other(e.message))?;
    Ok(Outcome::Published(uuid))
}

/// Revokes the token and forgets what [`publish`] published, then asks the
/// Supervisor to remove the discovery. The token is revoked whatever the
/// Supervisor answers (a failed removal leaves a discovery entry whose
/// token no longer works); the failure is still returned.
pub async fn withdraw(state: &AppState, sup: &Supervisor) -> Result<Outcome, Failure> {
    let published = crate::api::db(state, |conn| Ok(load(conn)))
        .await
        .map_err(|e| Failure::other(e.message))?
        .map_err(Failure::other)?;
    if published == Published::default() {
        return Ok(Outcome::Nothing);
    }
    let token_id = published.token_id;
    crate::api::db(state, move |conn| {
        write_tx(conn, |tx| {
            if let Some(id) = token_id {
                match api_tokens::revoke(tx, id) {
                    Ok(_) | Err(manualhive_db::DbError::NotFound(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            integrations::set_secret(tx, integrations::HA_APP_MCP_TOKEN, None)?;
            settings::delete(tx, STATE_KEY)?;
            Ok(())
        })
    })
    .await
    .map_err(|e| Failure::other(e.message))?;
    if let Some(uuid) = published
        .uuid
        .as_deref()
        .filter(|u| !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    {
        // Already gone (404) is fine.
        if let Err(e) = supervisor(state, sup, &format!("discovery/{uuid}"), None, true).await
            && e.status != Some(404)
        {
            return Err(e);
        }
    }
    Ok(Outcome::Withdrawn)
}

/// Starts the background task inside the app (no-op outside it): see
/// [`run`].
pub fn spawn(state: &AppState, sup: Option<Supervisor>) {
    let Some(sup) = sup else { return };
    let state = state.clone();
    tokio::spawn(async move {
        let _ = run(&state, &sup, &BACKOFF).await;
    });
}

/// What the background task does, logging as it goes: with the option
/// off, withdraw what an earlier start published (no request at all when
/// nothing was); with it on, publish, retrying as [`Backoff`] says. The
/// last outcome (`NoOwner`: still no account after
/// [`Backoff::owner_checks`]) or failure.
pub async fn run(
    state: &AppState,
    sup: &Supervisor,
    backoff: &Backoff,
) -> Result<Outcome, Failure> {
    let config = state.config.clone();
    if !config.ha_mcp_discovery {
        let out = withdraw(state, sup).await;
        match &out {
            Ok(Outcome::Withdrawn) => tracing::info!(
                "Assist discovery is off: removed it from Home Assistant and revoked its token"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!("could not remove the Assist discovery: {e}"),
        }
        return out;
    }
    let Some(url) = config.ha_mcp_url.clone() else {
        tracing::warn!("Assist discovery is on but MANUALHIVE_HA_MCP_URL is not set");
        return Err(Failure::other("MANUALHIVE_HA_MCP_URL is not set"));
    };
    let (mut calls, mut checks, mut told) = (0u32, 0u32, false);
    loop {
        match publish(state, sup, &url).await {
            Ok(Outcome::Published(uuid)) => {
                tracing::info!(%url, "published the MCP server to Home Assistant (Assist)");
                return Ok(Outcome::Published(uuid));
            }
            Ok(Outcome::Revoked) => {
                tracing::info!(
                    "the Assist token was revoked under Manage › MCP: nothing is published \
                     (switch the app option assist_discovery off and on to start again)"
                );
                return Ok(Outcome::Revoked);
            }
            Ok(other) => {
                // No account yet: no request went out.
                checks += 1;
                if checks >= backoff.owner_checks {
                    tracing::warn!("Assist discovery gave up waiting for the first account");
                    return Ok(other);
                }
                if !told {
                    told = true;
                    tracing::info!("Assist discovery waits for the first account (the setup page)");
                }
                tokio::time::sleep(backoff.first).await;
            }
            Err(e) if e.permanent() => {
                tracing::warn!(
                    "the Supervisor refused the Assist discovery: {e}; not trying again until \
                     the app restarts"
                );
                return Err(e);
            }
            Err(e) => {
                calls += 1;
                if calls >= backoff.max_calls {
                    tracing::warn!(
                        "could not publish the MCP server to Home Assistant: {e}; gave up after \
                         {calls} attempts (until the app restarts)"
                    );
                    return Err(e);
                }
                let wait = backoff.delay(calls);
                tracing::warn!(
                    "could not publish the MCP server to Home Assistant: {e}; trying again in {} s",
                    wait.as_secs()
                );
                tokio::time::sleep(wait).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let secs: Vec<u64> = (1..=8).map(|n| BACKOFF.delay(n).as_secs()).collect();
        assert_eq!(secs, [60, 120, 240, 480, 960, 1800, 1800, 1800]);
        assert_eq!(BACKOFF.delay(1000), BACKOFF.cap);
        let permanent = |s| {
            Failure {
                message: String::new(),
                status: Some(s),
            }
            .permanent()
        };
        assert!(permanent(400) && permanent(401) && permanent(403) && permanent(404));
        assert!(!permanent(408) && !permanent(429) && !permanent(500) && !permanent(503));
        assert!(!Failure::other("connection refused").permanent());
    }
}
