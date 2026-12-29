//! Paperless-ngx and Homebox, see [`crate::integrations`].
//!
//! Settings (admins; the Paperless token and the Homebox password/token
//! are write-only, and changing a server's address while a secret is stored
//! needs it entered again):
//! `GET/PUT /api/settings/paperless`, `GET/PUT /api/settings/homebox`.
//!
//! Editors: `GET /api/integrations` (what is set up),
//! `GET /api/paperless/documents` (search),
//! `POST /api/paperless/documents/{pid}/import` (copy the original file
//! through the normal pipeline), `POST /api/paperless/documents/{pid}/link`
//! (a `paperless` document), `POST /api/documents/{id}/paperless/import`
//! (link → import), `GET /api/homebox/items`, `POST /api/homebox/preview`
//! (device drafts), `POST /api/homebox/import` (create the confirmed
//! devices), `POST /api/homebox/items/{item}/attachments/{att}/import`.
//!
//! Readers (signed in; never the home-network guest):
//! `GET /api/documents/{id}/paperless/file`, the linked file proxied from
//! Paperless and cached.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use manualhive_core::store::clean_filename;
use manualhive_core::{DocKind, DocType};
use manualhive_db::documents::{self, Document, DocumentMeta, ImportOrigin, Provenance};
use manualhive_db::integrations::{
    self as store_int, HOMEBOX_PASSWORD, HOMEBOX_TOKEN, HomeboxSettings, NewPaperlessLink,
    PAPERLESS_TOKEN, PaperlessSettings,
};
use manualhive_db::rusqlite::{Connection, TransactionBehavior};
use manualhive_db::{brands, devices, locations, outbound};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{AdminUser, AuthVia, EditorUser, ReaderUser};
use crate::integrations::homebox::{self, Credentials, DeviceDraft};
use crate::integrations::{self, Ctx, Error, Server, cache, paperless};

/// Most Homebox items previewed or imported per request.
pub const MAX_ITEMS: usize = 50;
/// Longest search text.
const MAX_QUERY: usize = 500;

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::Disabled => ApiError::forbidden_code("feature_disabled", e.to_string()),
            Error::NotConfigured(m) => ApiError::new(StatusCode::CONFLICT, "not_configured", m),
            Error::Upstream(m) => ApiError::new(StatusCode::BAD_GATEWAY, "upstream_error", m),
            Error::Fetch(f, m) => {
                let mut a = ApiError::from(f);
                a.message = m;
                a
            }
        }
    }
}

// ---------------------------------------------------------- settings --

/// An admin-entered base URL ("" removes it).
pub(super) fn base_or_empty(raw: &str, what: &str) -> Result<String, ApiError> {
    if raw.trim().is_empty() {
        Ok(String::new())
    } else {
        super::finder::base_url(raw, what)
    }
}

pub(super) fn origin(raw: Option<&str>) -> Option<String> {
    raw.and_then(|r| url::Url::parse(r).ok())
        .map(|u| u.origin().ascii_serialization())
}

pub(super) fn check_secret(name: &str, v: Option<&String>) -> Result<(), ApiError> {
    if v.is_some_and(|s| s.len() > 1000 || s.chars().any(char::is_control)) {
        return Err(ApiError::bad_request(format!("{name} is not valid")));
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct PaperlessView {
    pub url: Option<String>,
    /// Whether an API token is stored (it is never shown).
    pub token_set: bool,
}

fn paperless_view(conn: &Connection) -> Result<PaperlessView, ApiError> {
    Ok(PaperlessView {
        url: store_int::paperless(conn)?.url,
        token_set: store_int::secret(conn, PAPERLESS_TOKEN)?.is_some(),
    })
}

/// `GET /api/settings/paperless` (admins).
pub async fn get_paperless(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<PaperlessView>, ApiError> {
    Ok(Json(db(&state, |conn| paperless_view(conn)).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaperlessInput {
    /// `""` removes the server.
    pub url: Option<String>,
    /// Write-only: absent keeps, `""` removes, a value replaces.
    pub token: Option<String>,
}

/// `PUT /api/settings/paperless` (admins). Changing the address while a
/// token is stored needs the token again (400).
pub async fn put_paperless(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<PaperlessInput>,
) -> Result<Json<PaperlessView>, ApiError> {
    let url = match input.url.as_deref() {
        Some(u) => Some(base_or_empty(u, "The Paperless-ngx address")?),
        None => None,
    };
    check_secret("token", input.token.as_ref())?;
    let token = input.token;
    let out = db(&state, move |conn| {
        let tx = conn.transaction()?;
        let mut s = store_int::paperless(&tx)?;
        if let Some(u) = url {
            let new = (!u.is_empty()).then_some(u);
            if origin(new.as_deref()) != origin(s.url.as_deref())
                && store_int::secret(&tx, PAPERLESS_TOKEN)?.is_some()
                && token.is_none()
            {
                return Err(ApiError::bad_request(
                    "enter the Paperless-ngx API token again when changing its address \
                     (or send an empty token to remove it)",
                ));
            }
            s.url = new;
        }
        store_int::set_paperless(&tx, &s)?;
        if let Some(t) = token.as_deref() {
            store_int::set_secret(&tx, PAPERLESS_TOKEN, Some(t))?;
        }
        let v = paperless_view(&tx)?;
        tx.commit()?;
        Ok(v)
    })
    .await?;
    tracing::info!(by = %user.user.username, "Paperless-ngx settings changed");
    Ok(Json(out))
}

#[derive(Debug, Serialize)]
pub struct HomeboxView {
    pub url: Option<String>,
    pub username: Option<String>,
    /// Whether a password is stored (never shown).
    pub password_set: bool,
    /// Whether an API token is stored (never shown).
    pub token_set: bool,
}

fn homebox_view(conn: &Connection) -> Result<HomeboxView, ApiError> {
    let s = store_int::homebox(conn)?;
    Ok(HomeboxView {
        url: s.url,
        username: s.username,
        password_set: store_int::secret(conn, HOMEBOX_PASSWORD)?.is_some(),
        token_set: store_int::secret(conn, HOMEBOX_TOKEN)?.is_some(),
    })
}

/// `GET /api/settings/homebox` (admins).
pub async fn get_homebox(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<HomeboxView>, ApiError> {
    Ok(Json(db(&state, |conn| homebox_view(conn)).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HomeboxInput {
    /// `""` removes the server.
    pub url: Option<String>,
    /// `""` removes it.
    pub username: Option<String>,
    /// Write-only: absent keeps, `""` removes, a value replaces.
    pub password: Option<String>,
    /// Write-only, like `password`; used instead of signing in when set.
    pub token: Option<String>,
}

/// `PUT /api/settings/homebox` (admins). Changing the address while a
/// password or token is stored needs it again (400).
pub async fn put_homebox(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<HomeboxInput>,
) -> Result<Json<HomeboxView>, ApiError> {
    let url = match input.url.as_deref() {
        Some(u) => Some(base_or_empty(u, "The Homebox address")?),
        None => None,
    };
    check_secret("password", input.password.as_ref())?;
    check_secret("token", input.token.as_ref())?;
    if input
        .username
        .as_ref()
        .is_some_and(|u| u.len() > 200 || u.chars().any(char::is_control))
    {
        return Err(ApiError::bad_request("username is not valid"));
    }
    let (password, token) = (input.password, input.token);
    let username = input.username;
    let out = db(&state, move |conn| {
        let tx = conn.transaction()?;
        let mut s: HomeboxSettings = store_int::homebox(&tx)?;
        if let Some(u) = url {
            let new = (!u.is_empty()).then_some(u);
            let stored = store_int::secret(&tx, HOMEBOX_PASSWORD)?.is_some()
                || store_int::secret(&tx, HOMEBOX_TOKEN)?.is_some();
            if origin(new.as_deref()) != origin(s.url.as_deref())
                && stored
                && password.is_none()
                && token.is_none()
            {
                return Err(ApiError::bad_request(
                    "enter the Homebox password or token again when changing its address \
                     (or send empty ones to remove them)",
                ));
            }
            // A secret meant for the old server never goes to the new one.
            if origin(new.as_deref()) != origin(s.url.as_deref()) {
                if password.is_none() {
                    store_int::set_secret(&tx, HOMEBOX_PASSWORD, None)?;
                }
                if token.is_none() {
                    store_int::set_secret(&tx, HOMEBOX_TOKEN, None)?;
                }
            }
            s.url = new;
        }
        if let Some(u) = username {
            s.username = Some(u.trim().to_owned()).filter(|u| !u.is_empty());
        }
        store_int::set_homebox(&tx, &s)?;
        if let Some(p) = password.as_deref() {
            store_int::set_secret(&tx, HOMEBOX_PASSWORD, Some(p))?;
        }
        if let Some(t) = token.as_deref() {
            store_int::set_secret(&tx, HOMEBOX_TOKEN, Some(t))?;
        }
        let v = homebox_view(&tx)?;
        tx.commit()?;
        Ok(v)
    })
    .await?;
    tracing::info!(by = %user.user.username, "Homebox settings changed");
    Ok(Json(out))
}

// ------------------------------------------------------------ status --

#[derive(Debug, Serialize)]
pub struct Status {
    /// The `integrations` outbound switch.
    pub enabled: bool,
    /// Address and token set.
    pub paperless: bool,
    /// Address and a password (with a username) or token set.
    pub homebox: bool,
    /// Home Assistant: address and access token set.
    pub home_assistant: bool,
}

/// `GET /api/integrations` (editors): what the Import page can offer.
pub async fn status(
    _: EditorUser,
    State(state): State<AppState>,
) -> Result<Json<Status>, ApiError> {
    Ok(Json(
        db(&state, |conn| {
            Ok(Status {
                enabled: outbound::feature_enabled(conn, outbound::INTEGRATIONS)?,
                paperless: paperless_server(conn).is_ok(),
                homebox: homebox_server(conn).is_ok(),
                home_assistant: super::home_assistant::server(conn).is_ok(),
            })
        })
        .await?,
    ))
}

// ----------------------------------------------------------- context --

fn paperless_server(conn: &Connection) -> Result<Server, Error> {
    let url = store_int::paperless(conn)
        .ok()
        .and_then(|s: PaperlessSettings| s.url)
        .ok_or(Error::NotConfigured(
            "Paperless-ngx is not set up (Manage → Integrations)",
        ))?;
    let token = store_int::secret(conn, PAPERLESS_TOKEN)
        .ok()
        .flatten()
        .ok_or(Error::NotConfigured("no Paperless-ngx API token is stored"))?;
    Server::new(&url, token)
}

fn homebox_server(conn: &Connection) -> Result<(Server, Credentials), Error> {
    let s = store_int::homebox(conn).unwrap_or_default();
    let url = s.url.ok_or(Error::NotConfigured(
        "Homebox is not set up (Manage → Integrations)",
    ))?;
    if let Some(token) = store_int::secret(conn, HOMEBOX_TOKEN).ok().flatten() {
        return Ok((Server::new(&url, token.clone())?, Credentials::Token(token)));
    }
    let password = store_int::secret(conn, HOMEBOX_PASSWORD).ok().flatten();
    match (s.username, password) {
        (Some(username), Some(password)) => Ok((
            Server::new(&url, password.clone())?,
            Credentials::Password { username, password },
        )),
        _ => Err(Error::NotConfigured(
            "no Homebox username and password (or token) are stored",
        )),
    }
}

/// The call context; 403 `feature_disabled` when the switch is off.
pub(super) async fn context(state: &AppState, user_id: i64) -> Result<Ctx, ApiError> {
    let database = state.db.clone();
    let tmp_dir = state.config.tmp_dir();
    let max = state.config.max_upload_bytes;
    db(state, move |conn| {
        if !outbound::feature_enabled(conn, outbound::INTEGRATIONS)? {
            return Err(Error::Disabled.into());
        }
        Ok(Ctx {
            db: database,
            user_id: Some(user_id),
            allow_private: outbound::allow_private(conn)?,
            allow_aggregators: outbound::allow_aggregators(conn)?,
            check: crate::fetch::check_ip,
            timeout: integrations::REQUEST_TIMEOUT,
            max_file_bytes: max,
            tmp_dir,
        })
    })
    .await
}

async fn paperless_ctx(state: &AppState, user_id: i64) -> Result<(Ctx, Server), ApiError> {
    let ctx = context(state, user_id).await?;
    let srv = db(state, |conn| Ok(paperless_server(conn)?)).await?;
    Ok((ctx, srv))
}

async fn homebox_ctx(
    state: &AppState,
    user_id: i64,
) -> Result<(Ctx, Server, homebox::Session), ApiError> {
    let ctx = context(state, user_id).await?;
    let (srv, creds) = db(state, |conn| Ok(homebox_server(conn)?)).await?;
    let session = homebox::sign_in(&ctx, &srv, &creds).await?;
    Ok((ctx, srv, session))
}

fn busy() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "busy",
        "other downloads are running; try again shortly",
    )
    .with_retry_after(std::time::Duration::from_secs(5))
}

fn permit(state: &AppState) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    state
        .import_permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())
}

fn query_text(q: Option<String>) -> Result<String, ApiError> {
    let q = q.unwrap_or_default();
    if q.len() > MAX_QUERY {
        return Err(ApiError::bad_request(format!(
            "the search is longer than {MAX_QUERY} characters"
        )));
    }
    Ok(q)
}

/// The space an import goes to: the target device's (which the
/// caller must be able to edit), else the one shown, else the first the
/// caller may edit.
async fn check_device(
    state: &AppState,
    user: &EditorUser,
    id: Option<i64>,
) -> Result<i64, ApiError> {
    let Some(id) = id else {
        return user.spaces.write_space(None);
    };
    let space = db(state, move |conn| Ok(devices::get(conn, id)?.space_id)).await?;
    if !user.spaces.can_read(space) {
        return Err(ApiError::not_found("device not found"));
    }
    user.spaces.check_write(space)?;
    Ok(space)
}

/// `device` when the caller may see it: an item imported into
/// another space is neither named nor linked.
fn visible_device(
    conn: &manualhive_db::rusqlite::Connection,
    access: &crate::spaces::SpaceAccess,
    device: Option<i64>,
) -> Result<Option<i64>, ApiError> {
    let Some(d) = device else { return Ok(None) };
    Ok(manualhive_db::spaces::of_device(conn, d)?
        .filter(|s| access.can_read(*s))
        .map(|_| d))
}

/// `document` when the caller may see it.
fn visible_document(
    conn: &manualhive_db::rusqlite::Connection,
    access: &crate::spaces::SpaceAccess,
    document: Option<i64>,
) -> Result<Option<i64>, ApiError> {
    let Some(d) = document else { return Ok(None) };
    Ok(manualhive_db::spaces::of_document(conn, d)?
        .filter(|s| access.can_read(*s))
        .map(|_| d))
}

// ---------------------------------------------------------- Paperless --

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub page: Option<u32>,
}

/// `GET /api/paperless/documents?query=&page=` (editors): Paperless's
/// full-text search (the newest documents without a query), each result
/// with the document type it maps to and whether it is in the library.
pub async fn paperless_search(
    user: EditorUser,
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<paperless::SearchPage>, ApiError> {
    let text = query_text(q.query)?;
    let (ctx, srv) = paperless_ctx(&state, user.user.id).await?;
    let mut page = paperless::search(&ctx, &srv, &text, q.page.unwrap_or(1).min(10_000)).await?;
    let ids: Vec<i64> = page.results.iter().map(|d| d.id).collect();
    let access = user.spaces.clone();
    let known = db(&state, move |conn| {
        ids.into_iter()
            .map(|pid| {
                // Only documents the caller may see are named.
                if let Some(id) = store_int::find_paperless_link(conn, pid)? {
                    let id = visible_document(conn, &access, Some(id))?;
                    return Ok((id, id.is_some()));
                }
                Ok((
                    visible_document(
                        conn,
                        &access,
                        store_int::find_external(conn, &format!("paperless:{pid}"))?,
                    )?,
                    false,
                ))
            })
            .collect::<Result<Vec<_>, ApiError>>()
    })
    .await?;
    for (d, (id, linked)) in page.results.iter_mut().zip(known) {
        d.in_library = id;
        d.linked = linked;
    }
    Ok(Json(page))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Target {
    /// Link the document to this device.
    pub device_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Imported {
    pub document: Document,
    /// `false` when it was already in the library.
    pub created: bool,
}

fn created_status(created: bool) -> StatusCode {
    if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    }
}

/// `POST /api/paperless/documents/{pid}/import` `{device_id?}` (editors):
/// downloads the original file and stores it like an upload (one copy per
/// content hash, processing queue), with Paperless's title, the mapped
/// type and the provenance "Paperless-ngx document N". A linked document is
/// converted instead. 201 new, 200 already in the library.
pub async fn paperless_import(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(pid): ApiPath<i64>,
    ApiJson(target): ApiJson<Target>,
) -> Result<(StatusCode, Json<Imported>), ApiError> {
    if pid <= 0 {
        return Err(ApiError::bad_request("invalid Paperless document id"));
    }
    let _permit = permit(&state)?;
    let space = check_device(&state, &user, target.device_id).await?;
    let linked = db(&state, move |conn| {
        Ok(store_int::find_paperless_link(conn, pid)?)
    })
    .await?;
    if let Some(id) = linked {
        // Converting changes the document: it must be one the caller may
        // edit; one in an unseen space is not named.
        let doc_space = db(&state, move |conn| {
            Ok(manualhive_db::spaces::of_document(conn, id)?)
        })
        .await?
        .ok_or_else(|| ApiError::not_found("document not found"))?;
        if !user.spaces.can_read(doc_space) {
            return Err(crate::spaces::stored_elsewhere("Paperless-ngx document"));
        }
        user.spaces.check_write(doc_space)?;
        if target.device_id.is_some() && doc_space != space {
            // Checked before downloading (the target space was checked
            // above): only an Inbox document can move.
            let in_use = db(&state, move |conn| {
                Ok(!documents::devices_of(conn, id)?.is_empty())
            })
            .await?;
            if in_use {
                return Err(ApiError::bad_request(
                    "device and document are in different spaces",
                ));
            }
        }
        let doc = convert(&state, &user, id).await?;
        link_device(&state, &user, doc.id, target.device_id).await?;
        return Ok((
            StatusCode::OK,
            Json(Imported {
                document: doc,
                created: false,
            }),
        ));
    }
    let (ctx, srv) = paperless_ctx(&state, user.user.id).await?;
    let meta = paperless::document(&ctx, &srv, pid).await?;
    let fetched = paperless::download(&ctx, &srv, pid, true).await?;
    let filename = clean_filename(
        meta.original_file_name
            .as_deref()
            .or(fetched.filename.as_deref())
            .unwrap_or(""),
        &format!("paperless-{pid}"),
    );
    let origin = ImportOrigin {
        source: "paperless".into(),
        detail: format!("Paperless-ngx document {pid}: {}", meta.title),
        device_hint: None,
    };
    let (document, created) = super::documents::store_document_from(
        &state,
        fetched.received,
        fetched.kind,
        filename,
        Provenance::default(),
        Some(origin),
        &user.user.username,
        super::documents::Placement::user(space, &user.spaces),
    )
    .await?;
    let (title, doc_type, device) = (meta.title.clone(), meta.doc_type, target.device_id);
    let access = user.spaces.clone();
    let document = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut doc = document;
        if created {
            doc = documents::update_meta(
                &tx,
                doc.id,
                &DocumentMeta {
                    title: Some(title),
                    doc_type,
                    provenance: doc.provenance.clone(),
                },
            )?;
            store_int::set_external_ref(&tx, doc.id, &format!("paperless:{pid}"))?;
            doc = documents::get(&tx, doc.id)?;
        }
        if let Some(d) = device {
            crate::spaces::link_document(&tx, Some(&access), d, doc.id)?;
        }
        tx.commit()?;
        Ok(doc)
    })
    .await?;
    state.search.notify();
    tracing::info!(by = %user.user.username, document = document.id, paperless = pid, created, "Paperless-ngx document imported");
    Ok((
        created_status(created),
        Json(Imported { document, created }),
    ))
}

/// `POST /api/paperless/documents/{pid}/link` `{device_id?}` (editors): a
/// `paperless` document that keeps the file in Paperless (fetched on
/// demand for viewing) and indexes Paperless's content text. 201 new, 200
/// when the Paperless document is already linked or imported.
pub async fn paperless_link(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(pid): ApiPath<i64>,
    ApiJson(target): ApiJson<Target>,
) -> Result<(StatusCode, Json<Imported>), ApiError> {
    if pid <= 0 {
        return Err(ApiError::bad_request("invalid Paperless document id"));
    }
    let space = check_device(&state, &user, target.device_id).await?;
    let existing = db(&state, move |conn| {
        Ok(store_int::find_paperless_link(conn, pid)?
            .or(store_int::find_external(conn, &format!("paperless:{pid}"))?))
    })
    .await?;
    let (document, created) = if let Some(id) = existing {
        // Already in the library: returned only to someone who may see it;
        // linking it to a device may move it (an Inbox document),
        // which `link_device` checks.
        let doc = db(&state, move |conn| Ok(documents::get(conn, id)?)).await?;
        if !user.spaces.can_read(doc.space_id) {
            return Err(crate::spaces::stored_elsewhere("Paperless-ngx document"));
        }
        (doc, false)
    } else {
        let (ctx, srv) = paperless_ctx(&state, user.user.id).await?;
        let meta = paperless::document(&ctx, &srv, pid).await?;
        let new = NewPaperlessLink {
            space_id: space,
            paperless_id: pid,
            origin: srv.origin().ascii_serialization(),
            title: meta.title,
            original_filename: meta.original_file_name.unwrap_or_default(),
            doc_type: meta.doc_type,
            content: meta.content,
            mime: meta.mime_type,
        };
        db(&state, move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = store_int::create_paperless_link(&tx, &new)?;
            tx.commit()?;
            Ok(out)
        })
        .await?
    };
    link_device(&state, &user, document.id, target.device_id).await?;
    state.search.notify();
    if created {
        state.notifier.wake();
        tracing::info!(by = %user.user.username, document = document.id, paperless = pid, "Paperless-ngx document linked");
    }
    let document = db(&state, move |conn| Ok(documents::get(conn, document.id)?)).await?;
    Ok((
        created_status(created),
        Json(Imported { document, created }),
    ))
}

/// Links `doc` to `device` (when given); an Inbox document in another
/// space moves only for an editor of both spaces.
async fn link_device(
    state: &AppState,
    user: &EditorUser,
    doc: i64,
    device: Option<i64>,
) -> Result<(), ApiError> {
    if let Some(d) = device {
        let access = user.spaces.clone();
        db(state, move |conn| {
            super::write_tx(conn, |tx| {
                crate::spaces::link_document(tx, Some(&access), d, doc)
            })
        })
        .await?;
        state.search.notify();
    }
    Ok(())
}

/// The link of a `paperless` document (400 for other documents).
async fn link_of(
    state: &AppState,
    id: i64,
) -> Result<(Document, store_int::PaperlessLink), ApiError> {
    let doc = db(state, move |conn| Ok(documents::get(conn, id)?)).await?;
    if doc.kind != DocKind::Paperless {
        return Err(ApiError::bad_request(
            "this document is not linked to Paperless-ngx",
        ));
    }
    let link = doc
        .paperless
        .clone()
        .ok_or_else(|| ApiError::internal("Paperless document without its link row"))?;
    Ok((doc, link))
}

/// The configured server, which must still be the one the link was made
/// against (409 `server_changed`): a linked file is only ever fetched from
/// that origin.
fn same_server(srv: &Server, link: &store_int::PaperlessLink) -> Result<(), ApiError> {
    if srv.origin().ascii_serialization() != link.origin {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "server_changed",
            "this document is linked to another Paperless-ngx server than the one set up now",
        ));
    }
    Ok(())
}

/// Link → import: downloads the original and turns the document into a
/// stored file (same id, devices, pins and notes; pages rebuilt by the
/// pipeline).
async fn convert(state: &AppState, user: &EditorUser, id: i64) -> Result<Document, ApiError> {
    let (doc, link) = link_of(state, id).await?;
    // Changes the document: only in a space the caller may edit.
    if !user.spaces.can_read(doc.space_id) {
        return Err(ApiError::not_found("document not found"));
    }
    user.spaces.check_write(doc.space_id)?;
    let (ctx, srv) = paperless_ctx(state, user.user.id).await?;
    same_server(&srv, &link)?;
    let fetched = paperless::download(&ctx, &srv, link.paperless_id, true).await?;
    let filename = clean_filename(
        fetched
            .filename
            .as_deref()
            .unwrap_or(&doc.original_filename),
        &format!("paperless-{}", link.paperless_id),
    );
    let received = fetched.received;
    let sha = received.sha256.clone();
    let size = i64::try_from(received.size).map_err(ApiError::internal)?;
    let mime = fetched.kind.mime().to_owned();
    let guard = state.store_lock.lock().await;
    let check = sha.clone();
    if let Some(other) = db(state, move |conn| {
        Ok(documents::get_by_sha256(conn, &check)?)
    })
    .await?
    {
        // Named only to someone who may see it.
        if !user.spaces.can_read(other.space_id) {
            return Err(crate::spaces::stored_elsewhere("file"));
        }
        return Err(ApiError::conflict(format!(
            "this file is already in the library as document {}",
            other.id
        ))
        .with_document(other.id));
    }
    let (_, placed) = crate::store::commit(&state.config.store_dir(), received)
        .await
        .map_err(ApiError::internal)?;
    let stored = sha.clone();
    let res = db(state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let doc = store_int::convert_paperless_link(&tx, id, &sha, size, &mime, &filename)?;
        manualhive_ingest::pipeline::enqueue_document(&tx, id).map_err(ApiError::internal)?;
        tx.commit()?;
        Ok(doc)
    })
    .await;
    let doc = match res {
        Ok(d) => d,
        Err(e) => {
            // Do not leave a file behind that no document refers to.
            if placed
                && let Err(rm) = crate::store::remove(&state.config.store_dir(), &stored).await
            {
                tracing::warn!(sha256 = %stored, "could not remove orphaned file: {rm}");
            }
            return Err(e);
        }
    };
    drop(guard);
    cache::forget(
        &state.config.cache_dir(),
        &cache::key(link.paperless_id, &link.origin),
    )
    .await;
    state.ingest.notify();
    state.search.notify();
    tracing::info!(by = %user.user.username, document = id, "Paperless-ngx link converted to an import");
    Ok(doc)
}

/// `POST /api/documents/{id}/paperless/import` (editors): keeps a copy of
/// a Paperless-linked document (link → import). 409 when the same file is
/// already another document (`document_id` names it).
pub async fn paperless_convert(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Document>, ApiError> {
    let _permit = permit(&state)?;
    Ok(Json(convert(&state, &user, id).await?))
}

/// `GET /api/documents/{id}/paperless/file` (signed-in readers): the
/// linked file (Paperless's archived PDF when it has one), fetched from
/// Paperless on first view and then served from the cache, with byte
/// ranges. Never for the home-network guest.
pub async fn paperless_file(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if user.0.via == AuthVia::Lan {
        return Err(ApiError::unauthorized("sign in to open this document"));
    }
    let (doc, link) = link_of(&state, id).await?;
    let cache_dir = state.config.cache_dir();
    let key = cache::key(link.paperless_id, &link.origin);
    let entry = match cache::get(&cache_dir, &key).await {
        Some(e) => e,
        None => {
            let (ctx, srv) = paperless_ctx(&state, user.user.id).await?;
            same_server(&srv, &link)?;
            // One fetch per file at a time (other files are fetched in
            // parallel); whoever waited finds it cached.
            let lock = state.paperless_fill.get(&key);
            let _fill = lock.lock().await;
            match cache::get(&cache_dir, &key).await {
                Some(e) => e,
                None => {
                    let fetched = paperless::download(&ctx, &srv, link.paperless_id, false).await?;
                    let kind = fetched.kind;
                    let entry =
                        cache::put(&cache_dir, &key, fetched.received, kind, cache::CAP_BYTES)
                            .await
                            .map_err(ApiError::internal)?;
                    let (mime, size) = (
                        kind.mime().to_owned(),
                        i64::try_from(entry.size).unwrap_or(0),
                    );
                    db(&state, move |conn| {
                        Ok(store_int::set_paperless_file(conn, id, &mime, size)?)
                    })
                    .await?;
                    entry
                }
            }
        }
    };
    let ext = entry
        .path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("pdf")
        .to_owned();
    let etag = format!("\"paperless-{key}-{}-{}\"", entry.tag, entry.size);
    super::documents::send_file(
        &entry.path,
        &etag,
        entry.kind.mime(),
        &super::documents::download_name(&doc, &ext),
        &headers,
        id,
    )
    .await
}

// ------------------------------------------------------------ Homebox --

#[derive(Debug, Deserialize)]
pub struct ItemsQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub page: Option<u32>,
}

/// `GET /api/homebox/items?q=&page=` (editors).
pub async fn homebox_items(
    user: EditorUser,
    State(state): State<AppState>,
    Query(q): Query<ItemsQuery>,
) -> Result<Json<homebox::ItemPage>, ApiError> {
    let text = query_text(q.q)?;
    let (ctx, srv, session) = homebox_ctx(&state, user.user.id).await?;
    let mut page =
        homebox::items(&ctx, &srv, &session, &text, q.page.unwrap_or(1).min(10_000)).await?;
    let ids: Vec<String> = page.items.iter().map(|i| i.id.clone()).collect();
    let access = user.spaces.clone();
    let known = db(&state, move |conn| {
        ids.iter()
            .map(|i| visible_device(conn, &access, store_int::device_for_homebox(conn, i)?))
            .collect::<Result<Vec<_>, ApiError>>()
    })
    .await?;
    for (item, dev) in page.items.iter_mut().zip(known) {
        item.device_id = dev;
    }
    Ok(Json(page))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewInput {
    pub item_ids: Vec<String>,
}

/// A device draft as previewed.
#[derive(Debug, Serialize)]
pub struct DraftView {
    #[serde(flatten)]
    pub draft: DeviceDraft,
    /// The existing location of that name, if any.
    pub location_id: Option<i64>,
    /// Whether the location will be created.
    pub new_location: bool,
    /// A device already created from this item.
    pub device_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Preview {
    pub drafts: Vec<DraftView>,
}

fn item_ids(list: &[String]) -> Result<Vec<String>, ApiError> {
    if list.is_empty() || list.len() > MAX_ITEMS {
        return Err(ApiError::bad_request(format!(
            "choose 1 to {MAX_ITEMS} Homebox items"
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for i in list {
        let id = homebox::valid_id(i)
            .ok_or_else(|| ApiError::bad_request(format!("invalid Homebox item id {i:?}")))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

/// The location named `name` (compared without case), if any.
pub(super) fn find_location(
    conn: &Connection,
    space: i64,
    name: &str,
) -> Result<Option<i64>, ApiError> {
    let wanted = name.trim().to_lowercase();
    Ok(locations::list(conn, space)?
        .into_iter()
        .find(|l| l.name.trim().to_lowercase() == wanted)
        .map(|l| l.id))
}

async fn drafts(
    ctx: &Ctx,
    srv: &Server,
    session: &homebox::Session,
    ids: &[String],
) -> Result<Vec<DeviceDraft>, ApiError> {
    let currency = homebox::currency(ctx, srv, session).await;
    let mut out = Vec::new();
    for id in ids {
        let item = homebox::item(ctx, srv, session, id).await?;
        let d = homebox::draft(srv, &item, currency.as_deref())
            .filter(|d| d.homebox_id == *id)
            .ok_or_else(|| Error::Upstream(format!("Homebox item {id} could not be read")))?;
        out.push(d);
    }
    Ok(out)
}

/// `POST /api/homebox/preview` `{item_ids}` (editors): the device each item
/// would become (name, brand, model, serial, purchase, warranty, location,
/// attachments), for the user to check and edit. Nothing is created.
pub async fn homebox_preview(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<PreviewInput>,
) -> Result<Json<Preview>, ApiError> {
    let ids = item_ids(&input.item_ids)?;
    let space = user.spaces.write_space(None)?;
    let (ctx, srv, session) = homebox_ctx(&state, user.user.id).await?;
    let list = drafts(&ctx, &srv, &session, &ids).await?;
    let access = user.spaces.clone();
    let views = db(&state, move |conn| {
        list.into_iter()
            .map(|draft| {
                let location_id = match draft.location.as_deref() {
                    Some(n) => find_location(conn, space, n)?,
                    None => None,
                };
                Ok(DraftView {
                    new_location: draft.location.is_some() && location_id.is_none(),
                    location_id,
                    device_id: visible_device(
                        conn,
                        &access,
                        store_int::device_for_homebox(conn, &draft.homebox_id)?,
                    )?,
                    draft,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()
    })
    .await?;
    Ok(Json(Preview { drafts: views }))
}

/// One confirmed draft (as previewed, possibly edited).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmedItem {
    pub homebox_id: String,
    pub name: String,
    #[serde(default)]
    pub brand: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub purchase_date: Option<String>,
    #[serde(default)]
    pub price_cents: Option<i64>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub seller: Option<String>,
    #[serde(default)]
    pub warranty_end: Option<String>,
    #[serde(default)]
    pub warranty_notes: Option<String>,
    /// Location name: an existing one (without case) or a new one.
    #[serde(default)]
    pub location: Option<String>,
    /// Attachment ids to import as documents of the device.
    #[serde(default)]
    pub attachments: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmInput {
    pub items: Vec<ConfirmedItem>,
}

#[derive(Debug, Serialize)]
pub struct CreatedDevice {
    pub homebox_id: String,
    pub device_id: i64,
    /// Documents imported from its attachments.
    pub documents: Vec<i64>,
    /// Attachments that could not be imported, with why.
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct SkippedItem {
    pub homebox_id: String,
    /// The device already created from it; `null` when it is in a space
    /// the caller cannot see.
    pub device_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct ConfirmResult {
    pub created: Vec<CreatedDevice>,
    pub skipped: Vec<SkippedItem>,
    /// Locations created on the way.
    pub locations_created: Vec<String>,
}

/// `POST /api/homebox/import` `{items: [draft]}` (editors): creates the
/// confirmed devices (missing locations are created, the Homebox item link
/// is stored, purchase price and seller go into the device's purchase
/// fields) and imports the chosen attachments as their documents (receipts
/// as receipts). Items already turned into a device are skipped. 201.
pub async fn homebox_import(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<ConfirmInput>,
) -> Result<(StatusCode, Json<ConfirmResult>), ApiError> {
    let space = user.spaces.write_space(None)?;
    let ids: Vec<String> = input.items.iter().map(|i| i.homebox_id.clone()).collect();
    let checked = item_ids(&ids)?;
    if checked.len() != ids.len() {
        return Err(ApiError::bad_request("an item is listed twice"));
    }
    let _permit = permit(&state)?;
    let (ctx, srv, session) = homebox_ctx(&state, user.user.id).await?;
    // Every item must exist in Homebox before its id is stored: a made-up
    // id would hold the unique link and block the real item's import later.
    // Items already imported are skipped below anyway.
    let known = {
        let ids = checked.clone();
        db(&state, move |conn| {
            ids.iter()
                .map(|i| Ok(store_int::device_for_homebox(conn, i)?.is_some()))
                .collect::<Result<Vec<bool>, ApiError>>()
        })
        .await?
    };
    for (id, done) in checked.iter().zip(known) {
        if done {
            continue;
        }
        let item = homebox::item(&ctx, &srv, &session, id).await?;
        if homebox::draft(&srv, &item, None).is_none_or(|d| d.homebox_id != *id) {
            return Err(ApiError::bad_request(format!(
                "Homebox has no item {id} (it may have been deleted)"
            )));
        }
    }
    let base = srv.clone();
    let items = input.items;
    let access = user.spaces.clone();
    let (created, skipped, locations_created) = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut created: Vec<(String, i64, Vec<String>)> = Vec::new();
        let mut skipped = Vec::new();
        let mut new_locations = Vec::new();
        for item in items {
            let id = homebox::valid_id(&item.homebox_id).unwrap_or_default();
            if let Some(device_id) = store_int::device_for_homebox(&tx, &id)? {
                skipped.push(SkippedItem {
                    homebox_id: id,
                    device_id: visible_device(&tx, &access, Some(device_id))?,
                });
                continue;
            }
            let location_id = match item
                .location
                .as_deref()
                .map(str::trim)
                .filter(|l| !l.is_empty())
            {
                Some(name) => Some(match find_location(&tx, space, name)? {
                    Some(l) => l,
                    None => {
                        let l = locations::create(&tx, space, None, name)?;
                        new_locations.push(l.name.clone());
                        l.id
                    }
                }),
                None => None,
            };
            let brand_id = match item
                .brand
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
            {
                Some(b) => Some(brands::get_or_create(&tx, b)?.id),
                None => None,
            };
            let device = devices::create(
                &tx,
                space,
                &devices::DeviceInput {
                    location_id,
                    brand_id,
                    name: item.name,
                    model: item.model,
                    serial: item.serial,
                    purchase_date: item.purchase_date,
                    price_cents: item.price_cents.filter(|c| *c >= 0),
                    currency: item.currency,
                    seller: item.seller,
                    warranty_end: item.warranty_end,
                    warranty_notes: item.warranty_notes,
                    ..Default::default()
                },
            )?;
            store_int::set_device_homebox(&tx, device.id, &id, &homebox::item_url(&base, &id))?;
            created.push((id, device.id, item.attachments));
        }
        tx.commit()?;
        Ok((created, skipped, new_locations))
    })
    .await?;
    let mut out = Vec::new();
    for (item_id, device_id, attachments) in created {
        let mut documents = Vec::new();
        let mut errors = Vec::new();
        if !attachments.is_empty() {
            match attachment_types(&ctx, &srv, &session, &item_id).await {
                Ok(known) => {
                    for att in attachments {
                        let Some(found) = known.iter().find(|a| a.id == att) else {
                            errors.push(format!("attachment {att} is not part of this item"));
                            continue;
                        };
                        match import_attachment(
                            &state,
                            &user,
                            &ctx,
                            &srv,
                            &session,
                            &item_id,
                            found,
                            Some(device_id),
                            space,
                        )
                        .await
                        {
                            Ok((doc, _)) => documents.push(doc.id),
                            Err(e) => errors.push(format!("{}: {}", found.title, e.message)),
                        }
                    }
                }
                Err(e) => errors.push(e.message),
            }
        }
        out.push(CreatedDevice {
            homebox_id: item_id,
            device_id,
            documents,
            errors,
        });
    }
    state.search.notify();
    tracing::info!(by = %user.user.username, devices = out.len(), skipped = skipped.len(), "Homebox items imported");
    Ok((
        StatusCode::CREATED,
        Json(ConfirmResult {
            created: out,
            skipped,
            locations_created,
        }),
    ))
}

async fn attachment_types(
    ctx: &Ctx,
    srv: &Server,
    session: &homebox::Session,
    item_id: &str,
) -> Result<Vec<homebox::Attachment>, ApiError> {
    let item = homebox::item(ctx, srv, session, item_id).await?;
    Ok(homebox::draft(srv, &item, None)
        .map(|d| d.attachments)
        .unwrap_or_default())
}

/// Downloads one attachment and stores it as a document (type from the
/// attachment's Homebox type, provenance `homebox`), linked to `device`.
#[allow(clippy::too_many_arguments)]
async fn import_attachment(
    state: &AppState,
    user: &EditorUser,
    ctx: &Ctx,
    srv: &Server,
    session: &homebox::Session,
    item_id: &str,
    att: &homebox::Attachment,
    device: Option<i64>,
    space: i64,
) -> Result<(Document, bool), ApiError> {
    let fetched = homebox::attachment(ctx, srv, session, item_id, &att.id).await?;
    let filename = clean_filename(
        fetched.filename.as_deref().unwrap_or(&att.title),
        &format!("homebox-{}", att.id),
    );
    let origin = ImportOrigin {
        source: "homebox".into(),
        detail: format!("Homebox item {item_id}: {}", att.title),
        device_hint: None,
    };
    let (document, created) = super::documents::store_document_from(
        state,
        fetched.received,
        fetched.kind,
        filename,
        Provenance::default(),
        Some(origin),
        &user.user.username,
        super::documents::Placement::user(space, &user.spaces),
    )
    .await?;
    let (doc_type, title, reference) = (
        att.doc_type,
        att.title.clone(),
        format!("homebox:{item_id}/{}", att.id),
    );
    let access = user.spaces.clone();
    let document = db(state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut doc = document;
        if created {
            doc = documents::update_meta(
                &tx,
                doc.id,
                &DocumentMeta {
                    title: Some(title),
                    doc_type,
                    provenance: doc.provenance.clone(),
                },
            )?;
            store_int::set_external_ref(&tx, doc.id, &reference)?;
        } else if doc_type == DocType::Receipt
            && doc.doc_type != DocType::Receipt
            && access.can_write(doc.space_id)
        {
            // Known content that Homebox calls a receipt stays hidden from
            // guests.
            doc = documents::update_meta(
                &tx,
                doc.id,
                &DocumentMeta {
                    title: doc.title.clone(),
                    doc_type,
                    provenance: doc.provenance.clone(),
                },
            )?;
        }
        if let Some(d) = device {
            crate::spaces::link_document(&tx, Some(&access), d, doc.id)?;
        }
        let doc = documents::get(&tx, doc.id)?;
        tx.commit()?;
        Ok(doc)
    })
    .await?;
    Ok((document, created))
}

/// `POST /api/homebox/items/{item}/attachments/{att}/import`
/// `{device_id?}` (editors): one attachment as a document. 201 new, 200
/// already in the library.
pub async fn homebox_attachment(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath((item, att)): ApiPath<(String, String)>,
    ApiJson(target): ApiJson<Target>,
) -> Result<(StatusCode, Json<Imported>), ApiError> {
    let (Some(item), Some(att)) = (homebox::valid_id(&item), homebox::valid_id(&att)) else {
        return Err(ApiError::bad_request(
            "invalid Homebox item or attachment id",
        ));
    };
    let _permit = permit(&state)?;
    let space = check_device(&state, &user, target.device_id).await?;
    let (ctx, srv, session) = homebox_ctx(&state, user.user.id).await?;
    let known = attachment_types(&ctx, &srv, &session, &item).await?;
    let found = known
        .into_iter()
        .find(|a| a.id == att)
        .ok_or_else(|| ApiError::not_found("no such attachment on this Homebox item"))?;
    let (document, created) = import_attachment(
        &state,
        &user,
        &ctx,
        &srv,
        &session,
        &item,
        &found,
        target.device_id,
        space,
    )
    .await?;
    state.search.notify();
    Ok((
        created_status(created),
        Json(Imported { document, created }),
    ))
}
