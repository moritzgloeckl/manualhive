//! The PDF folder (admins), see [`crate::pdffolder`]:
//! `GET`/`PUT /api/settings/pdf-folder` and `POST /api/pdf-folder/sync`.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use manualhive_db::import_sources::{self, WATCH};
use manualhive_db::integrations::{self, WEBDAV_PASSWORD};
use manualhive_db::outbound::{self, WEBDAV_SYNC};
use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use serde::{Deserialize, Serialize};

use super::integrations::{base_or_empty, check_secret, origin};
use super::{ApiError, ApiJson, db, write_tx};
use crate::AppState;
use crate::auth::AdminUser;
use crate::pdffolder::{self, Settings, Status, TargetKind};
use crate::sources::watch;

#[derive(Debug, Serialize)]
pub struct View {
    #[serde(flatten)]
    pub settings: Settings,
    /// The `/dav` address as this request reached the server (the public
    /// base URL's when one is saved).
    pub dav_url: String,
    /// Whether a password for the WebDAV server is stored (never shown).
    pub remote_password_set: bool,
    /// The outbound switch `webdav_sync`.
    pub remote_allowed: bool,
    pub folder_status: Status,
    pub remote_status: Status,
}

async fn view(state: &AppState, headers: &HeaderMap) -> Result<View, ApiError> {
    let (s, public, password_set, allowed) = db(state, |conn| {
        Ok((
            pdffolder::load(conn)?,
            settings::get::<String>(conn, super::labels::PUBLIC_BASE_URL)?,
            integrations::secret(conn, WEBDAV_PASSWORD)?.is_some(),
            outbound::feature_enabled(conn, WEBDAV_SYNC)?,
        ))
    })
    .await?;
    Ok(View {
        settings: s,
        dav_url: super::mcp::endpoint(headers, public.as_deref(), "/dav/"),
        remote_password_set: password_set,
        remote_allowed: allowed,
        folder_status: state.pdf_folder.status(TargetKind::Folder),
        remote_status: state.pdf_folder.status(TargetKind::Webdav),
    })
}

pub async fn get(
    _: AdminUser,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<View>, ApiError> {
    Ok(Json(view(&state, &headers).await?))
}

/// What is left out stays as it is.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Input {
    pub dav_enabled: Option<bool>,
    pub include_receipts: Option<bool>,
    /// `""` stops keeping the folder up to date (its files stay).
    pub folder: Option<String>,
    /// `""` stops keeping the WebDAV server up to date (its files stay).
    pub remote_url: Option<String>,
    /// `""` removes it.
    pub remote_username: Option<String>,
    /// Write-only: absent keeps, `""` removes, a value replaces.
    pub remote_password: Option<String>,
}

/// The effective watch folder.
fn watch_dir(state: &AppState, conn: &Connection) -> Result<std::path::PathBuf, ApiError> {
    let config = import_sources::list(conn)?
        .into_iter()
        .find(|s| s.source == WATCH)
        .map(|s| s.config)
        .unwrap_or_default();
    Ok(watch::effective_dir(&state.config, &config).path)
}

/// Refuses a watch folder that overlaps the PDF folder: what is written to
/// the one would be imported from the other.
pub(super) fn check_watch(conn: &Connection, watch: &std::path::Path) -> Result<(), ApiError> {
    if let Some(folder) = pdffolder::load(conn)?.folder
        && let (Ok(a), Ok(b)) = (std::fs::canonicalize(watch), std::fs::canonicalize(&folder))
        && (a.starts_with(&b) || b.starts_with(&a))
    {
        return Err(ApiError::bad_request(
            "the watch folder must not overlap with the PDF folder (Manage › PDF folder)",
        ));
    }
    Ok(())
}

pub async fn put(
    user: AdminUser,
    headers: HeaderMap,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<Input>,
) -> Result<Json<View>, ApiError> {
    let url = match input.remote_url.as_deref() {
        Some(u) => Some(base_or_empty(u, "The WebDAV address")?),
        None => None,
    };
    check_secret("password", input.remote_password.as_ref())?;
    if input
        .remote_username
        .as_ref()
        .is_some_and(|u| u.len() > 200 || u.contains(':') || u.chars().any(char::is_control))
    {
        return Err(ApiError::bad_request("the user name is not valid"));
    }
    let st = state.clone();
    let password_changed = input.remote_password.is_some();
    let (old, new) = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let old = pdffolder::load(tx)?;
            let mut s = old.clone();
            if let Some(on) = input.dav_enabled {
                s.dav_enabled = on;
            }
            if let Some(on) = input.include_receipts {
                s.include_receipts = on;
            }
            if let Some(folder) = input.folder.as_deref().map(str::trim) {
                s.folder = if folder.is_empty() {
                    None
                } else if old.folder.as_deref() == Some(folder) {
                    // Unchanged; it may be unmounted just now.
                    old.folder.clone()
                } else {
                    let path = pdffolder::validate_folder(&st.config, &watch_dir(&st, tx)?, folder)
                        .map_err(ApiError::bad_request)?;
                    Some(path.to_string_lossy().into_owned())
                };
            }
            if let Some(u) = url {
                let new = (!u.is_empty()).then_some(u);
                if origin(new.as_deref()) != origin(old.remote_url.as_deref())
                    && input.remote_password.is_none()
                    && integrations::secret(tx, WEBDAV_PASSWORD)?.is_some()
                {
                    if new.is_some() {
                        return Err(ApiError::bad_request(
                            "enter the WebDAV password again when changing the server's address",
                        ));
                    }
                    integrations::set_secret(tx, WEBDAV_PASSWORD, None)?;
                }
                s.remote_url = new;
            }
            if let Some(u) = input.remote_username.as_deref().map(str::trim) {
                s.remote_username = (!u.is_empty()).then(|| u.to_owned());
            }
            if let Some(p) = input.remote_password.as_deref() {
                integrations::set_secret(tx, WEBDAV_PASSWORD, Some(p))?;
            }
            pdffolder::save(tx, &s)?;
            Ok((old, s))
        })
    })
    .await?;
    let receipts = old.include_receipts != new.include_receipts;
    if receipts || old.folder != new.folder {
        state.pdf_folder.settings_changed(TargetKind::Folder);
    }
    if receipts
        || password_changed
        || old.remote_url != new.remote_url
        || old.remote_username != new.remote_username
    {
        state.pdf_folder.settings_changed(TargetKind::Webdav);
    }
    tracing::info!(
        by = %user.user.username, dav = new.dav_enabled, folder = new.folder.is_some(),
        webdav = new.remote_url.is_some(), receipts = new.include_receipts,
        "PDF folder settings changed"
    );
    Ok(Json(view(&state, &headers).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncInput {
    /// `folder` or `webdav`.
    pub target: TargetKind,
    /// Go on although the last run stopped to ask (`needs_confirmation`).
    #[serde(default)]
    pub confirm: bool,
}

/// `POST /api/pdf-folder/sync`: asks for a run now (202; it happens in the
/// background and shows up in the settings' status).
pub async fn sync(
    user: AdminUser,
    headers: HeaderMap,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SyncInput>,
) -> Result<(StatusCode, Json<View>), ApiError> {
    let s = db(&state, |conn| Ok(pdffolder::load(conn)?)).await?;
    if input.target.place(&s).is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_configured",
            "this copy of the PDF folder is not set up",
        ));
    }
    state.pdf_folder.request(input.target, input.confirm);
    tracing::info!(by = %user.user.username, target = ?input.target, confirm = input.confirm, "PDF folder sync requested");
    Ok((StatusCode::ACCEPTED, Json(view(&state, &headers).await?)))
}
