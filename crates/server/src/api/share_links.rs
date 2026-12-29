//! Share links: create, list, revoke and the view log (admins and
//! the editors of the space), and the admin switch. The guest view is
//! [`crate::sharelinks::guest`]. A technician pass is a link of the
//! kind `technician`: one device, at most
//! [`share_links::TECHNICIAN_MAX_DAYS`] days, an optional note.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use manualhive_db::rusqlite::{Connection, OptionalExtension};
use manualhive_db::settings;
use manualhive_db::share_links::{
    self, Kind, MAX_NOTE_CHARS, NewShareLink, ShareLink, TECHNICIAN_MAX_DAYS, Target, View,
};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{AdminUser, EditorUser};
use crate::sharelinks::{self, MAX_DAYS, Settings};
use crate::spaces::SpaceAccess;

const DAY_MS: i64 = 86_400_000;

/// A link as its creators see it.
#[derive(Debug, Serialize)]
pub struct LinkView {
    #[serde(flatten)]
    pub link: ShareLink,
    /// `active`, `expired` or `revoked`.
    pub status: &'static str,
}

fn view(link: ShareLink, now: i64) -> LinkView {
    let status = if link.revoked_at.is_some() {
        "revoked"
    } else if now >= link.expires_at {
        "expired"
    } else {
        "active"
    };
    LinkView { link, status }
}

#[derive(Debug, Serialize)]
pub struct LinkList {
    /// Whether share links are switched on (the app hides the create form
    /// while they are off; existing links can still be revoked).
    pub enabled: bool,
    pub max_days: i64,
    /// Longest expiry of a technician pass (days).
    pub technician_max_days: i64,
    /// Longest note on a technician pass (characters).
    pub max_note_chars: usize,
    pub links: Vec<LinkView>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetQuery {
    pub device: Option<i64>,
    pub location: Option<i64>,
    pub space: Option<i64>,
}

impl TargetQuery {
    fn target(&self) -> Result<Target, ApiError> {
        match (self.device, self.location, self.space) {
            (Some(d), None, None) => Ok(Target::Device(d)),
            (None, Some(l), None) => Ok(Target::Location(l)),
            (None, None, Some(s)) => Ok(Target::Space(s)),
            _ => Err(ApiError::bad_request(
                "name exactly one of device, location or space",
            )),
        }
    }
}

/// The space of `target`; 404 when there is no such item or the caller
/// cannot see it, 403 when it may only read there.
fn target_space(conn: &Connection, access: &SpaceAccess, target: Target) -> Result<i64, ApiError> {
    let (space, what) = match target {
        Target::Device(d) => (manualhive_db::spaces::of_device(conn, d)?, "device"),
        Target::Location(l) => (
            conn.query_row("SELECT space_id FROM locations WHERE id = ?1", [l], |r| {
                r.get(0)
            })
            .optional()?,
            "location",
        ),
        Target::Space(s) => (
            conn.query_row("SELECT id FROM spaces WHERE id = ?1", [s], |r| r.get(0))
                .optional()?,
            "space",
        ),
    };
    let space = space
        .filter(|s| access.can_read(*s))
        .ok_or_else(|| ApiError::not_found(format!("{what} not found")))?;
    access.check_write(space)?;
    Ok(space)
}

/// `GET /api/share-links?device=|location=|space=`: the links made there.
pub async fn list(
    user: EditorUser,
    State(state): State<AppState>,
    query: Result<Query<TargetQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<LinkList>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let target = q.target()?;
    let access = user.spaces.clone();
    Ok(Json(
        db(&state, move |conn| {
            target_space(conn, &access, target)?;
            let now = manualhive_db::now_ms();
            Ok(LinkList {
                enabled: sharelinks::load(conn)?.enabled,
                max_days: MAX_DAYS,
                technician_max_days: TECHNICIAN_MAX_DAYS,
                max_note_chars: MAX_NOTE_CHARS,
                links: share_links::list_for(conn, target)?
                    .into_iter()
                    .map(|l| view(l, now))
                    .collect(),
            })
        })
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateInput {
    pub device_id: Option<i64>,
    pub location_id: Option<i64>,
    pub space_id: Option<i64>,
    pub recipient: String,
    /// `share` (default) or `technician` (a technician pass: `device_id`
    /// only, at most [`TECHNICIAN_MAX_DAYS`] days).
    #[serde(default)]
    pub kind: Kind,
    /// The creator's note on a technician pass (at most
    /// [`MAX_NOTE_CHARS`] characters; refused on other links).
    #[serde(default)]
    pub note: Option<String>,
    /// 1 to [`MAX_DAYS`] (a technician pass: 1 to
    /// [`TECHNICIAN_MAX_DAYS`]).
    pub expires_in_days: i64,
    #[serde(default)]
    pub include_files: bool,
    /// Only together with `include_files`.
    #[serde(default)]
    pub allow_download: bool,
}

#[derive(Debug, Serialize)]
pub struct Created {
    pub link: LinkView,
    /// The secret, shown this once (only its hash is stored).
    pub secret: String,
    /// `/s/<secret>`, relative to the app's address.
    pub path: String,
    /// The full address when the server knows the public one: the saved
    /// public base URL, else this request's address but only when it came
    /// through a trusted proxy (`MANUALHIVE_TRUSTED_PROXIES`); `null`
    /// otherwise and under Home Assistant Ingress (the app then shows the
    /// path on the address the creator opened it with).
    pub url: Option<String>,
    /// Whether an admin saved the public base URL (Manage › Settings).
    pub public_base_url_set: bool,
}

/// `POST /api/share-links`: a new link, its secret shown once.
pub async fn create(
    user: EditorUser,
    State(state): State<AppState>,
    parts: Parts,
    ApiJson(input): ApiJson<CreateInput>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let target = TargetQuery {
        device: input.device_id,
        location: input.location_id,
        space: input.space_id,
    }
    .target()?;
    let technician = input.kind == Kind::Technician;
    let max_days = if technician {
        if !matches!(target, Target::Device(_)) {
            return Err(ApiError::bad_request(
                "a technician pass is made for one device (device_id)",
            ));
        }
        TECHNICIAN_MAX_DAYS
    } else {
        MAX_DAYS
    };
    if !(1..=max_days).contains(&input.expires_in_days) {
        return Err(ApiError::bad_request(if technician {
            format!("a technician pass must expire within 1 to {max_days} days")
        } else {
            format!("the link must expire within 1 to {max_days} days")
        }));
    }
    if input.allow_download && !input.include_files {
        return Err(ApiError::bad_request(
            "the PDF download needs the manual files to be included",
        ));
    }
    let note = share_links::note(input.note.as_deref())?;
    if note.is_some() && !technician {
        return Err(ApiError::bad_request(
            "only a technician pass carries a note",
        ));
    }
    let recipient = share_links::recipient(&input.recipient)?;
    let access = user.spaces.clone();
    let by = user.user.id;
    let (secret, hash) = sharelinks::new_secret();
    let kind = input.kind;
    let (link, saved_base) = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let space = target_space(tx, &access, target)?;
            if !sharelinks::load(tx)?.enabled {
                return Err(ApiError::forbidden_code(
                    "share_links_off",
                    "share links are switched off; an admin can turn them on in \
                     Manage › Settings",
                ));
            }
            let now = manualhive_db::now_ms();
            let link = share_links::create(
                tx,
                &NewShareLink {
                    space_id: space,
                    target,
                    kind,
                    note: note.as_deref(),
                    token_hash: &hash,
                    recipient: &recipient,
                    include_files: input.include_files,
                    allow_download: input.allow_download,
                    created_by: Some(by),
                    created_at: now,
                    expires_at: now + input.expires_in_days * DAY_MS,
                },
            )?;
            let base = settings::get::<String>(tx, super::labels::PUBLIC_BASE_URL)?;
            Ok((view(link, now), base))
        })
    })
    .await?;
    let path = format!("/s/{secret}");
    let public_base_url_set = saved_base.is_some();
    // The request's own address (Host, X-Forwarded-Host) is the client's
    // to choose: it is used only when a trusted proxy set it.
    let from_proxy = crate::auth::peer_addr(&parts)
        .is_some_and(|p| crate::auth::is_trusted_proxy(p, &state.config.trusted_proxies));
    let base = saved_base.or_else(|| {
        from_proxy
            .then(|| super::labels::suggest(&parts.headers).0)
            .flatten()
    });
    let url = base.map(|b| format!("{}{path}", b.trim_end_matches('/')));
    tracing::info!(
        by = %user.user.username,
        link = link.link.id,
        kind = kind.as_str(),
        scope = %link.link.scope,
        files = link.link.include_files,
        download = link.link.allow_download,
        "share link created"
    );
    Ok((
        StatusCode::CREATED,
        Json(Created {
            link,
            secret,
            path,
            url,
            public_base_url_set,
        }),
    ))
}

/// Loads link `id` for an editor of its space (404 when unseen).
fn editable(conn: &Connection, access: &SpaceAccess, id: i64) -> Result<ShareLink, ApiError> {
    let link = share_links::get(conn, id)?;
    if !access.can_read(link.space_id) {
        return Err(ApiError::not_found("share link not found"));
    }
    access.check_write(link.space_id)?;
    Ok(link)
}

/// `POST /api/share-links/{id}/revoke`: the link stops working at once.
pub async fn revoke(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<LinkView>, ApiError> {
    let access = user.spaces.clone();
    let link = db(&state, move |conn| {
        write_tx(conn, |tx| {
            editable(tx, &access, id)?;
            let now = manualhive_db::now_ms();
            Ok(view(share_links::revoke(tx, id, now)?, now))
        })
    })
    .await?;
    tracing::info!(by = %user.user.username, link = id, "share link revoked");
    Ok(Json(link))
}

#[derive(Debug, Serialize)]
pub struct Views {
    pub link: LinkView,
    /// Newest first; at most [`share_links::MAX_VIEWS_KEPT`].
    pub views: Vec<View>,
}

/// `GET /api/share-links/{id}/views`: when the link was opened, and with
/// which kind of browser.
pub async fn views(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Views>, ApiError> {
    let access = user.spaces.clone();
    Ok(Json(
        db(&state, move |conn| {
            let link = editable(conn, &access, id)?;
            Ok(Views {
                views: share_links::views(conn, id)?,
                link: view(link, manualhive_db::now_ms()),
            })
        })
        .await?,
    ))
}

/// The switch and, after a restore, what it revoked.
#[derive(Debug, Serialize)]
pub struct SettingsView {
    #[serde(flatten)]
    pub settings: Settings,
    /// The newest restore of this data directory that revoked links (a
    /// restore revokes every link of the backup). Absent when no restore
    /// revoked any, or once an admin dismissed the notice.
    pub last_restore: Option<sharelinks::RestoreRevocation>,
}

/// `GET /api/settings/share-links`.
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<SettingsView>, ApiError> {
    Ok(Json(
        db(&state, |conn| {
            Ok(SettingsView {
                settings: sharelinks::load(conn)?,
                last_restore: sharelinks::last_restore_notice(conn)?,
            })
        })
        .await?,
    ))
}

/// `DELETE /api/settings/share-links/last-restore`: dismisses the restore
/// notice (the audit record stays). 204 also when there is none.
pub async fn dismiss_restore(
    user: AdminUser,
    State(state): State<AppState>,
) -> Result<StatusCode, ApiError> {
    let dismissed = db(&state, |conn| {
        write_tx(conn, |tx| Ok(sharelinks::dismiss_restore_notice(tx)?))
    })
    .await?;
    if dismissed {
        tracing::info!(by = %user.user.username, "share-link restore notice dismissed");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/settings/share-links` `{enabled}`. Turning them off makes
/// every link answer 404 at once; turning them on again revives the links
/// that have not expired or been revoked.
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<Settings>,
) -> Result<Json<Settings>, ApiError> {
    let s = input.clone();
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(settings::set(tx, sharelinks::SETTINGS_KEY, &s)?)
        })
    })
    .await?;
    tracing::info!(by = %user.user.username, enabled = input.enabled, "share links switched");
    Ok(Json(input))
}
