//! QR sticker labels: CRUD, the household's public base URL that the
//! QR codes encode, the printable sticker PDF, and `/go/<code>` (outside
//! `/api`), which redirects a scanned sticker into the app.
//!
//! Readers may list and look up labels; editors create, re-point, delete and
//! print them; admins set the public base URL.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_db::labels::{self, Label, LabelTarget};
use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use manualhive_ingest::labelsheet::{self, Layout, Sticker};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{AdminUser, AuthVia, CurrentUser, EditorUser, ReaderUser};

/// Settings key of the public base URL (a JSON string).
pub const PUBLIC_BASE_URL: &str = "public_base_url";
/// Longest accepted public base URL.
const MAX_BASE_URL_LEN: usize = 200;
/// Most stickers in one PDF.
const MAX_STICKERS: usize = 105;

fn label_id(raw: &str) -> Result<String, ApiError> {
    labels::normalize_id(raw).ok_or_else(|| ApiError::not_found("label not found"))
}

// ------------------------------------------------------------ public URL --

/// Validates and normalizes a public base URL: `http(s)://host[:port][/path]`
/// without credentials, query or fragment, and without a trailing slash.
/// Home Assistant Ingress addresses are refused: they need a Home Assistant
/// login and their token changes, so stickers would stop working.
pub fn normalize_base_url(raw: &str) -> Result<String, ApiError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ApiError::bad_request(
            "the public address must not be empty",
        ));
    }
    if raw.len() > MAX_BASE_URL_LEN {
        return Err(ApiError::bad_request(format!(
            "the public address is too long (at most {MAX_BASE_URL_LEN} characters)"
        )));
    }
    let url = url::Url::parse(raw).map_err(|_| {
        ApiError::bad_request(
            "the public address must be a full URL like https://manuals.example.com",
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(ApiError::bad_request(
            "the public address must start with http:// or https:// and name a host",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::bad_request(
            "the public address must not contain a user name or password",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ApiError::bad_request(
            "the public address must not contain ? or #",
        ));
    }
    let segments: Vec<&str> = url.path_segments().into_iter().flatten().collect();
    if segments
        .windows(2)
        .any(|w| w[0] == "api" && w[1].eq_ignore_ascii_case("hassio_ingress"))
    {
        return Err(ApiError::bad_request(
            "Home Assistant Ingress addresses cannot be printed on stickers (they change and \
             need a Home Assistant login); use the address of the add-on's own port or your \
             reverse proxy",
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// A suggestion for the public base URL from the request (`X-Forwarded-Proto`,
/// `X-Forwarded-Host`, `Host`): headers the client chooses. Shown to an
/// admin to confirm (never used for printing on its own); a new share
/// link's address uses it only when the request came from a trusted proxy
/// and no public base URL is saved. `None` under Home Assistant Ingress.
pub(crate) fn suggest(headers: &HeaderMap) -> (Option<String>, bool) {
    let ingress = headers.contains_key("x-ingress-path");
    if ingress {
        return (None, true);
    }
    let first = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let proto = first("x-forwarded-proto")
        .map(|p| p.to_ascii_lowercase())
        .filter(|p| p == "http" || p == "https")
        .unwrap_or_else(|| "http".into());
    let Some(host) = first("x-forwarded-host").or_else(|| first("host")) else {
        return (None, false);
    };
    let prefix = first("x-forwarded-prefix").unwrap_or_default();
    let candidate = format!("{proto}://{host}{prefix}");
    (normalize_base_url(&candidate).ok(), false)
}

#[derive(Debug, Serialize)]
pub struct PublicUrl {
    /// The saved address stickers encode, or `null` when not set yet.
    pub public_base_url: Option<String>,
    /// Derived from this request (to confirm, never used on its own).
    pub suggested: Option<String>,
    /// The request came through Home Assistant Ingress, whose address cannot
    /// be printed.
    pub ingress: bool,
}

fn saved_base_url(conn: &Connection) -> Result<Option<String>, ApiError> {
    Ok(settings::get::<String>(conn, PUBLIC_BASE_URL)?)
}

async fn public_url(state: &AppState, headers: &HeaderMap) -> Result<PublicUrl, ApiError> {
    let saved = db(state, |conn| saved_base_url(conn)).await?;
    let (suggested, ingress) = suggest(headers);
    Ok(PublicUrl {
        public_base_url: saved,
        suggested,
        ingress,
    })
}

/// `GET /api/settings/public-url` (editors: they print stickers).
pub async fn get_public_url(
    _: EditorUser,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<PublicUrl>, ApiError> {
    Ok(Json(public_url(&state, &headers).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicUrlInput {
    /// `null` or empty clears it.
    pub public_base_url: Option<String>,
}

/// `PUT /api/settings/public-url` `{public_base_url}` (admins).
pub async fn put_public_url(
    user: AdminUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<PublicUrlInput>,
) -> Result<Json<PublicUrl>, ApiError> {
    let value = input
        .public_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_base_url)
        .transpose()?;
    let proxies = !state.config.trusted_proxies.is_empty();
    db(&state, move |conn| {
        super::write_tx(conn, |tx| {
            let admins_before = crate::signin::admin_access(tx, proxies)?;
            match &value {
                Some(v) => settings::set(tx, PUBLIC_BASE_URL, v)?,
                None => {
                    settings::delete(tx, PUBLIC_BASE_URL)?;
                }
            }
            // Passkeys (relying party) and OIDC (redirect URI) depend on
            // the address: some admin must keep a way in.
            crate::signin::check_admin_access(tx, proxies, admins_before)
        })
    })
    .await?;
    state.oidc.forget_provider();
    tracing::info!(by = %user.user.username, "public base URL changed");
    Ok(Json(public_url(&state, &headers).await?))
}

// ------------------------------------------------------------------ CRUD --

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// Only labels of this device and its pinned pages.
    pub device: Option<i64>,
}

/// `GET /api/labels[?device=]`.
/// A label as `hidden` allows: one on a pinned page of a hidden document
/// (a receipt or warranty paper, for the home network) shows as a label of
/// the device, without the page or its title.
fn label_for(mut l: Label, hidden: &std::collections::HashSet<i64>) -> Label {
    if l.document_id.is_some_and(|d| hidden.contains(&d)) {
        l.target = l.device_id.map(|_| "device");
        l.pin_id = None;
        l.pin_title = None;
        l.document_id = None;
        l.page_no = None;
    }
    l
}

pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Label>>, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            let hidden = crate::lan::hidden_for(conn, &current)?;
            let spaces = if p.device.is_some() {
                current.spaces.readable()
            } else {
                current.spaces.view()
            };
            let list = match p.device {
                Some(d) => labels::for_device(conn, d)?,
                None => labels::list(conn)?,
            };
            Ok(list
                .into_iter()
                .filter(|l| spaces.contains(&l.space_id))
                .map(|l| label_for(l, &hidden))
                .collect())
        })
        .await?,
    ))
}

/// 404 for a target in a space the caller cannot see, 403 for one it may
/// only read.
fn check_target_space(access: &crate::spaces::SpaceAccess, space: i64) -> Result<(), ApiError> {
    if !access.can_read(space) {
        return Err(ApiError::not_found("device not found"));
    }
    access.check_write(space)
}

/// `GET /api/labels/{id}` (any spelling of the code: `7k2q`, `7K-2Q`).
pub async fn get(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(raw): ApiPath<String>,
) -> Result<Json<Label>, ApiError> {
    let id = label_id(&raw)?;
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            let hidden = crate::lan::hidden_for(conn, &current)?;
            Ok(label_for(labels::get(conn, &id)?, &hidden))
        })
        .await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelInput {
    /// Create only: use this code (one already printed) instead of a new one.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub device_id: Option<i64>,
    #[serde(default)]
    pub pin_id: Option<i64>,
    #[serde(default)]
    pub caption: Option<String>,
}

impl LabelInput {
    fn target(&self) -> LabelTarget {
        LabelTarget {
            device_id: self.device_id,
            pin_id: self.pin_id,
        }
    }
}

/// `POST /api/labels` `{id?, device_id? | pin_id?, caption?}` → 201.
pub async fn create(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<LabelInput>,
) -> Result<(StatusCode, Json<Label>), ApiError> {
    let access = user.spaces.clone();
    let label = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let space = match labels::check_target(tx, &input.target())? {
                Some(s) => {
                    check_target_space(&access, s)?;
                    s
                }
                None => access.write_space(None)?,
            };
            Ok(labels::create_in(
                tx,
                space,
                input.id.as_deref(),
                &input.target(),
                input.caption.as_deref(),
            )?)
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(label)))
}

/// `PUT /api/labels/{id}` `{device_id? | pin_id?, caption?}`: re-points the
/// label (neither target: unassigned) and sets its caption.
pub async fn update(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(raw): ApiPath<String>,
    ApiJson(input): ApiJson<LabelInput>,
) -> Result<Json<Label>, ApiError> {
    let id = label_id(&raw)?;
    if input.id.is_some() {
        return Err(ApiError::bad_request("a label's code cannot be changed"));
    }
    let access = user.spaces.clone();
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                // A new target may be in another space the caller edits:
                // the label moves there with it.
                if let Some(s) = labels::check_target(tx, &input.target())? {
                    check_target_space(&access, s)?;
                }
                Ok(labels::update(
                    tx,
                    &id,
                    &input.target(),
                    input.caption.as_deref(),
                )?)
            })
        })
        .await?,
    ))
}

/// `DELETE /api/labels/{id}` → 204.
pub async fn delete(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(raw): ApiPath<String>,
) -> Result<StatusCode, ApiError> {
    let id = label_id(&raw)?;
    db(&state, move |conn| Ok(labels::delete(conn, &id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------- sheet --

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetParams {
    /// Comma-separated codes, printed in this order (repeats allowed).
    pub ids: String,
    /// `avery-l7160` (default) or `brother-ql-62`.
    pub layout: Option<String>,
    /// 1-based position of the first sticker on the first sheet.
    pub start: Option<usize>,
    /// Overrides the saved public base URL (the address the user confirmed).
    pub base_url: Option<String>,
}

/// `GET /api/labels/sheet.pdf?ids=7K2Q,AB12&layout=&start=&base_url=`.
pub async fn sheet(
    user: EditorUser,
    State(state): State<AppState>,
    query: Result<Query<SheetParams>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let layout = match p.layout.as_deref() {
        None | Some("") => Layout::AveryL7160,
        Some(s) => Layout::parse(s)
            .ok_or_else(|| ApiError::bad_request("layout must be avery-l7160 or brother-ql-62"))?,
    };
    let ids: Vec<String> = p
        .ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            labels::normalize_id(s)
                .ok_or_else(|| ApiError::bad_request(format!("{s} is not a label code")))
        })
        .collect::<Result<_, _>>()?;
    if ids.is_empty() || ids.len() > MAX_STICKERS {
        return Err(ApiError::bad_request(format!(
            "ids must list 1 to {MAX_STICKERS} label codes"
        )));
    }
    let given = p
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_base_url)
        .transpose()?;
    let access = user.spaces.clone();
    let (base, found) = db(&state, move |conn| {
        let base = match given {
            Some(b) => Some(b),
            None => saved_base_url(conn)?,
        };
        let found = ids
            .iter()
            .map(|id| match labels::get(conn, id) {
                Ok(l) if !access.can_read(l.space_id) => {
                    Err(ApiError::not_found("label not found"))
                }
                Ok(l) => Ok(l),
                Err(e) => Err(e.into()),
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        Ok((base, found))
    })
    .await?;
    let base = base.ok_or_else(|| {
        ApiError::bad_request("set the public address first (Manage → Settings) or pass base_url")
    })?;
    let stickers: Vec<Sticker> = found
        .iter()
        .map(|l| Sticker {
            url: format!("{base}/go/{}", l.id),
            caption: l.print_caption(),
            code: l.id.clone(),
        })
        .collect();
    let first = stickers.first().map(|s| s.code.clone()).unwrap_or_default();
    let pdf = tokio::task::spawn_blocking(move || {
        labelsheet::render(&stickers, layout, p.start.unwrap_or(1))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let filename = format!("manualhive-stickers-{first}.pdf");
    Response::builder()
        .header(header::CONTENT_TYPE, "application/pdf")
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename=\"{filename}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(pdf))
        .map_err(ApiError::internal)
}

// -------------------------------------------------------------------- go --

/// Where a scanned code goes, relative to the app root.
fn go_target(label: Option<&Label>, code: &str) -> String {
    match label {
        Some(Label {
            target: Some("device"),
            device_id: Some(d),
            ..
        }) => format!("device/{d}"),
        Some(Label {
            target: Some("page"),
            document_id: Some(doc),
            page_no: Some(page),
            ..
        }) => format!("view/{doc}#page={page}"),
        _ => format!("label/{code}"),
    }
}

fn redirect(location: &str) -> Response {
    let mut res = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    // Labels can be re-pointed: never cache where a code went.
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Whether `user` is a real sign-in (not the home-network reader, not
/// anonymous): only then may a sticker lead to a hidden document's page.
fn signed_in(user: &Result<CurrentUser, ApiError>) -> bool {
    user.as_ref().is_ok_and(|u| u.via != AuthVia::Lan)
}

async fn go_resolve(
    state: AppState,
    raw: String,
    up: &str,
    user: Result<CurrentUser, ApiError>,
) -> Response {
    let signed_in = signed_in(&user);
    // A caller who is known (signed in, or the home network's guest) and
    // may not see the label's space gets the landing page, as for an
    // unknown code.
    let access = user.ok().map(|u| u.spaces);
    let Some(code) = labels::normalize_id(&raw) else {
        // Not a code at all: the landing page explains (only safe characters
        // are passed on).
        let shown: String = raw
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(12)
            .collect();
        let shown = if shown.is_empty() { "-".into() } else { shown };
        return redirect(&format!("{up}label/{shown}"));
    };
    let lookup = code.clone();
    let label = db(&state, move |conn| match labels::get(conn, &lookup) {
        // Without a sign-in a sticker on a receipt's or warranty paper's page
        // leads to the device: the page (and the document's id) is not for
        // guests.
        Ok(l) if access.as_ref().is_some_and(|a| !a.can_read(l.space_id)) => Ok(None),
        Ok(l) if !signed_in => Ok(Some(label_for(l, &crate::lan::hidden_documents(conn)?))),
        Ok(l) => Ok(Some(l)),
        Err(manualhive_db::DbError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    })
    .await;
    match label {
        Ok(label) => redirect(&format!("{up}{}", go_target(label.as_ref(), &code))),
        Err(e) => e.into_response(),
    }
}

/// `GET /go/{code}`: 303 to the label's device (`device/<id>`) or pinned page
/// (`view/<doc>#page=N`), or to the landing page (`label/<code>`) when the
/// code is unknown or unassigned (a label on a pinned page that was removed
/// points at the pin's device instead). The redirect is relative (`../device/5`)
/// so it stays under a reverse-proxy or Home Assistant Ingress prefix. No
/// sign-in is needed to resolve; the app then asks for one as usual.
pub async fn go(
    user: Result<CurrentUser, ApiError>,
    State(state): State<AppState>,
    Path(raw): Path<String>,
) -> Response {
    go_resolve(state, raw, "../", user).await
}

/// `GET /go/{code}/` (a trailing slash adds one level to undo).
pub async fn go_slash(
    user: Result<CurrentUser, ApiError>,
    State(state): State<AppState>,
    Path(raw): Path<String>,
) -> Response {
    go_resolve(state, raw, "../../", user).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls() {
        assert_eq!(
            normalize_base_url(" https://Manuals.Example.com/ ").unwrap(),
            "https://manuals.example.com"
        );
        assert_eq!(
            normalize_base_url("http://192.168.1.5:8080/manuals/").unwrap(),
            "http://192.168.1.5:8080/manuals"
        );
        for bad in [
            "",
            "manuals.example.com",
            "ftp://x.example",
            "https://u:p@x.example",
            "https://x.example/?a=1",
            "https://x.example/#a",
            "http://ha.local:8123/api/hassio_ingress/abc123/",
        ] {
            assert!(normalize_base_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn suggestions() {
        let mut h = HeaderMap::new();
        h.insert("host", HeaderValue::from_static("nas.local:8080"));
        assert_eq!(suggest(&h), (Some("http://nas.local:8080".into()), false));
        h.insert("x-forwarded-proto", HeaderValue::from_static("https, http"));
        h.insert(
            "x-forwarded-host",
            HeaderValue::from_static("manuals.example.com"),
        );
        assert_eq!(
            suggest(&h),
            (Some("https://manuals.example.com".into()), false)
        );
        h.insert(
            "x-ingress-path",
            HeaderValue::from_static("/api/hassio_ingress/abc"),
        );
        assert_eq!(suggest(&h), (None, true));
    }
}
