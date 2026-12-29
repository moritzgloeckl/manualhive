//! Import sources (admins): the watch folder and e-mail import.
//!
//! * `GET /api/import/sources` — both sources with their settings and
//!   status (last poll, last error, counts). The IMAP password is
//!   write-only (`secret_set`).
//! * `PUT /api/import/sources/{source}` `{enabled, config, secret?}` —
//!   replaces the settings; `secret: null` clears the password, a missing
//!   `secret` keeps it. Wakes the poller.
//! * `POST /api/import/sources/{source}/poll` — polls now and returns what
//!   it did.

use axum::Json;
use axum::extract::State;
use manualhive_db::import_sources::{self, EMAIL, ImportSource, SecretChange, WATCH};
use manualhive_db::outbound::{self, EMAIL_IMPORT};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::AdminUser;
use crate::sources::{email, watch};

#[derive(Debug, Serialize)]
pub struct SourceView {
    #[serde(flatten)]
    pub source: ImportSource,
    /// Watch folder only: where it is and who decided (`env`, `setting`,
    /// `default`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<watch::WatchDir>,
    /// E-mail only: the outbound switch `email_import`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switched_on: Option<bool>,
}

fn view(
    state: &AppState,
    conn: &manualhive_db::rusqlite::Connection,
    s: ImportSource,
) -> Result<SourceView, ApiError> {
    Ok(match s.source.as_str() {
        WATCH => SourceView {
            dir: Some(watch::effective_dir(&state.config, &s.config)),
            switched_on: None,
            source: s,
        },
        _ => SourceView {
            dir: None,
            switched_on: Some(outbound::feature_enabled(conn, EMAIL_IMPORT)?),
            source: s,
        },
    })
}

fn known(source: &str) -> Result<(), ApiError> {
    if matches!(source, WATCH | EMAIL) {
        Ok(())
    } else {
        Err(ApiError::not_found("no such import source"))
    }
}

pub async fn list(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<SourceView>>, ApiError> {
    let st = state.clone();
    Ok(Json(
        db(&state, move |conn| {
            import_sources::list(conn)?
                .into_iter()
                .map(|s| view(&st, conn, s))
                .collect()
        })
        .await?,
    ))
}

/// `Some(None)` for an explicit `null`, `None` when the field is missing.
fn double<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceInput {
    pub enabled: bool,
    #[serde(default)]
    pub config: Map<String, Value>,
    #[serde(default, deserialize_with = "double")]
    pub secret: Option<Option<String>>,
}

/// Where the e-mail password is sent: server, port and account.
fn account(config: &Map<String, Value>) -> String {
    let g = |k: &str| config.get(k).map(ToString::to_string).unwrap_or_default();
    format!(
        "{}|{}|{}",
        g("host").to_ascii_lowercase(),
        g("port"),
        g("username")
    )
}

pub async fn update(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(source): ApiPath<String>,
    ApiJson(input): ApiJson<SourceInput>,
) -> Result<Json<SourceView>, ApiError> {
    known(&source)?;
    let config = if source == WATCH {
        if input.secret.is_some() {
            return Err(ApiError::bad_request("the watch folder has no password"));
        }
        watch::validate_config(&state.config, &input.config)
    } else if !input.enabled
        && input
            .config
            .get("host")
            .and_then(Value::as_str)
            .is_none_or(|h| h.trim().is_empty())
    {
        // Switched off and never set up: nothing to check.
        Ok(Map::new())
    } else {
        email::validate_config(&input.config, state.sources.plain_imap_allowed())
    }
    .map_err(ApiError::bad_request)?;
    let secret = match input.secret {
        None => SecretChange::Keep,
        Some(None) => SecretChange::Clear,
        Some(Some(s)) if s.is_empty() => SecretChange::Clear,
        Some(Some(s)) if s.len() > 1000 || s.contains(['\r', '\n']) => {
            return Err(ApiError::bad_request("the password is not valid"));
        }
        Some(Some(s)) => SecretChange::Set(s),
    };
    let st = state.clone();
    let src = source.clone();
    let saved = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let current = import_sources::get(tx, &src)?;
            // The password was entered for one account: never send it to
            // another server without the admin typing it again.
            if src == EMAIL
                && current.secret_set
                && secret == SecretChange::Keep
                && !current.config.is_empty()
                && account(&current.config) != account(&config)
            {
                return Err(ApiError::bad_request(
                    "The server or account changed: enter the password again (or clear it).",
                ));
            }
            if src == WATCH {
                let dir = watch::effective_dir(&st.config, &config).path;
                super::pdf_folder::check_watch(tx, &dir)?;
            }
            let s = import_sources::update(tx, &src, input.enabled, &config, &secret)?;
            view(&st, tx, s)
        })
    })
    .await?;
    if source == WATCH {
        state.sources.wake_watch();
    } else {
        state.sources.wake_email();
    }
    tracing::info!(by = %user.user.username, source = %source, enabled = input.enabled, "import source changed");
    Ok(Json(saved))
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum PollAnswer {
    Watch(watch::PollReport),
    Email(email::PollReport),
}

pub async fn poll(
    _: AdminUser,
    State(state): State<AppState>,
    ApiPath(source): ApiPath<String>,
) -> Result<Json<PollAnswer>, ApiError> {
    known(&source)?;
    Ok(Json(if source == WATCH {
        PollAnswer::Watch(watch::poll(&state).await?)
    } else {
        PollAnswer::Email(email::poll(&state).await?)
    }))
}
