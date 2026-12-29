//! JSON API routes. Every response under `/api`, errors included, is JSON.

pub mod ai;
mod ai_text;
mod annotations;
pub(crate) mod ask;
mod cheat;
pub(crate) mod codes;
mod consumables;
pub mod documents;
mod extract;
pub(crate) mod import;
pub(crate) use import::download as download_url;
mod finder;
mod ha_entities;
mod handover;
mod home_assistant;
mod inbox;
mod integrations;
pub mod labels;
mod lan_reader;
mod library;
mod links;
mod maintenance;
mod marks;
mod mcp;
mod nameplates;
mod notify;
mod outbound;
pub mod ownership;
mod pdf_folder;
mod personal;
mod photos;
mod processing;
mod recalls;
pub mod search;
mod session;
pub mod share;
mod share_links;
pub mod signin;
mod slim;
mod source_watch;
mod sources;
pub mod spaces;
pub mod spec;
mod synonyms;
mod tokens;
mod users;
mod warranty;

use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router, middleware};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{DbError, rusqlite};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{AppState, auth};
use spec::{Access, Routes};

#[derive(Debug, Serialize)]
pub struct Health {
    pub status: &'static str,
    pub name: &'static str,
    pub version: &'static str,
}

/// An API error, rendered as `{"error": <code>, "message": <text>}`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    /// Sent as `Retry-After` (whole seconds, at least 1) when set.
    pub retry_after: Option<std::time::Duration>,
    /// A document the error refers to (e.g. the existing copy of a
    /// duplicate), sent as `document_id`.
    pub document_id: Option<i64>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    document_id: Option<i64>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        ApiError {
            status,
            code,
            message: message.into(),
            retry_after: None,
            document_id: None,
        }
    }

    pub fn with_document(mut self, id: i64) -> Self {
        self.document_id = Some(id);
        self
    }

    pub fn with_retry_after(mut self, after: std::time::Duration) -> Self {
        self.retry_after = Some(after);
        self
    }

    /// Shorthand kept for callers that want a response directly.
    pub fn response(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
    ) -> Response {
        Self::new(status, code, message).into_response()
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid", message)
    }
    pub fn bad_request_code(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }
    pub fn forbidden_code(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }
    /// Logs the detail; the client only sees a generic message.
    pub fn internal(detail: impl std::fmt::Display) -> Self {
        tracing::error!("internal error: {detail}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal server error",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut res = (
            self.status,
            Json(ErrorBody {
                error: self.code,
                message: &self.message,
                document_id: self.document_id,
            }),
        )
            .into_response();
        if let Some(after) = self.retry_after {
            res.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(after.as_secs().max(1)),
            );
        }
        res
    }
}

impl From<DbError> for ApiError {
    fn from(e: DbError) -> Self {
        match e {
            DbError::NotFound(what) => ApiError::not_found(format!("{what} not found")),
            DbError::Invalid(msg) => ApiError::bad_request(msg),
            DbError::Conflict(msg) => ApiError::conflict(msg),
            // A guard of migration 0032: the other thing lives in a
            // space the request does not reach.
            DbError::Sqlite(rusqlite::Error::SqliteFailure(_, Some(msg)))
                if msg.starts_with("cross-space: ") =>
            {
                ApiError::not_found(format!("{} not found", &msg["cross-space: ".len()..]))
            }
            other => ApiError::internal(other),
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        DbError::from(e).into()
    }
}

/// `Json<T>` whose rejections are JSON errors.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(ApiJson(v)),
            Err(e) => Err(json_rejection(e)),
        }
    }
}

fn json_rejection(e: JsonRejection) -> ApiError {
    let code = match e.status() {
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        _ => "invalid",
    };
    ApiError::new(e.status(), code, e.body_text())
}

/// `Path<T>` whose rejections are JSON errors.
#[derive(Debug, Clone, Copy)]
pub struct ApiPath<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(v)) => Ok(ApiPath(v)),
            Err(e) => Err(path_rejection(e)),
        }
    }
}

fn path_rejection(e: PathRejection) -> ApiError {
    ApiError::new(e.status(), "invalid", e.body_text())
}

/// Runs `f` with a fresh connection on a blocking thread.
pub async fn db<T, F>(state: &AppState, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&mut Connection) -> Result<T, ApiError> + Send + 'static,
{
    let database = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let mut conn = database.connect()?;
        f(&mut conn)
    })
    .await
    .map_err(|e| ApiError::internal(format!("database task failed: {e}")))?
}

/// Runs `f` in an immediate (write) transaction and commits it.
pub fn write_tx<T>(
    conn: &mut Connection,
    f: impl FnOnce(&Connection) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Request-body limit for the small JSON endpoints that handle credentials
/// (setup, login, user create/update): room for a maximal password and
/// username even when every character is JSON-escaped, and no more.
pub const AUTH_BODY_LIMIT: usize = 16 * 1024;

/// URL imports running at once at most; more are refused with 503 and
/// Retry-After. The real cap is [`import_slots`].
pub const MAX_CONCURRENT_IMPORTS: usize = 2;

/// URL imports allowed at once: [`MAX_CONCURRENT_IMPORTS`], but never more
/// than the snapshot sanitiser children (`MANUALHIVE_SANITIZE_CHILDREN`),
/// so an accepted import never finds the sanitiser busy.
pub fn import_slots(sanitize_children: usize) -> usize {
    MAX_CONCURRENT_IMPORTS.min(sanitize_children.max(1))
}

/// Request-body limit for small JSON endpoints that have no stricter limit.
pub const JSON_BODY_LIMIT: usize = 1024 * 1024;

/// The API routes (paths relative to `/api`), each with its documentation.
/// `max_upload` limits the body of `POST /api/documents`.
pub fn routes(max_upload: usize) -> Routes<AppState> {
    use Access::{Admin, Editor, Public, Reader, Signed};
    Routes::new()
        .route(
            "/health",
            get(health),
            vec![spec::get("Server health and version", Public)],
        )
        .route(
            "/openapi.json",
            get(openapi),
            vec![spec::get("This OpenAPI document", Public)],
        )
        .route(
            "/setup",
            get(session::setup_status)
                .post(session::setup)
                .layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![
                spec::get("Whether the first admin still has to be created", Public),
                spec::post("Create the first admin (only once) and sign in", Public)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/auth/login",
            post(session::login).layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![spec::post("Sign in (sets the session cookie)", Public).json()],
        )
        .route(
            "/auth/logout",
            post(session::logout),
            vec![spec::post("Sign out (ends the session)", Public).status(204)],
        )
        .route(
            "/me",
            get(session::me),
            vec![spec::get("The signed-in user", Signed)],
        )
        .route(
            "/me/password",
            put(session::change_password).layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![spec::put("Change the own password", Signed).status(204)],
        )
        .route(
            "/me/preferences",
            put(session::put_preferences),
            vec![spec::put(
                "Set the own preferences (\"My language only\": language_only)",
                Signed,
            )],
        )
        .merge(signin_routes())
        .route(
            "/synonyms",
            get(synonyms::list).post(synonyms::create),
            vec![
                spec::get("Household synonym groups", Reader),
                spec::post("Add a synonym group", Editor).json().created(),
            ],
        )
        .route(
            "/synonyms/{id}",
            put(synonyms::update).delete(synonyms::delete),
            vec![
                spec::put("Replace the terms of a synonym group", Editor),
                spec::delete("Delete a synonym group", Editor),
            ],
        )
        .route(
            "/settings/languages",
            get(session::get_languages).put(session::put_languages),
            vec![
                spec::get("OCR and search languages", Signed),
                spec::put("Set the OCR and search languages", Admin),
            ],
        )
        .route(
            "/settings/lan-reader",
            get(lan_reader::get).put(lan_reader::put),
            vec![
                spec::get(
                    "LAN-trusted reader mode: on/off, home-network ranges and host names",
                    Admin,
                ),
                spec::put(
                    "Set the LAN-trusted reader mode (/0 and non-home ranges are refused)",
                    Admin,
                ),
            ],
        )
        .route(
            "/settings/mcp",
            get(mcp::get).put(mcp::put),
            vec![
                spec::get(
                    "MCP server: on/off, home-network access without a token, endpoint URL",
                    Admin,
                ),
                spec::put(
                    "Turn the MCP server and its home-network mode on or off",
                    Admin,
                ),
            ],
        )
        .route(
            "/settings/pdf-folder",
            get(pdf_folder::get).put(pdf_folder::put),
            vec![
                spec::get(
                    "PDF folder: WebDAV address, local folder and WebDAV server it is copied \
                     to, how the copies are doing (password only as *_set)",
                    Admin,
                ),
                spec::put(
                    "Set up the PDF folder (what is left out stays; the password is \
                     write-only and a new server needs it again)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/pdf-folder/sync",
            post(pdf_folder::sync),
            vec![
                spec::post(
                    "Bring a copy of the PDF folder up to date now (in the background); \
                     `confirm` goes on when the last run stopped to ask",
                    Admin,
                )
                .json()
                .status(202),
            ],
        )
        .route(
            "/settings/share-links",
            get(share_links::get_settings).put(share_links::put_settings),
            vec![
                spec::get(
                    "Share links for people outside the household: on/off, and \
                     `last_restore`: what the newest restore revoked (a restore revokes every \
                     share link and technician pass of the backup)",
                    Admin,
                ),
                spec::put(
                    "Turn share links on or off (off: every link answers 404)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/settings/share-links/last-restore",
            delete(share_links::dismiss_restore),
            vec![spec::delete(
                "Dismiss the notice of what the newest restore revoked (the audit record stays)",
                Admin,
            )],
        )
        .route(
            "/share-links",
            get(share_links::list).post(share_links::create),
            vec![
                spec::get(
                    "Share links made for a device, a location or a space, with status, \
                     expiry, last view and view count (editors of that space)",
                    Editor,
                )
                .query(&[
                    ("device", "Links of this device"),
                    ("location", "Links of this location"),
                    ("space", "Links of this whole space (house manual)"),
                ]),
                spec::post(
                    "Create a share link (recipient, expiry of at most 90 days, files yes/no, \
                     PDF download yes/no); the secret is returned this once",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/share-links/{id}/revoke",
            post(share_links::revoke),
            vec![spec::post("Revoke a share link at once", Editor)],
        )
        .route(
            "/share-links/{id}/views",
            get(share_links::views),
            vec![spec::get(
                "A share link's view log: time, what was opened, browser family and OS",
                Editor,
            )],
        )
        .route(
            "/users",
            get(users::list)
                .post(users::create)
                .layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![
                spec::get("List users", Admin),
                spec::post("Create a user", Admin).json().created(),
            ],
        )
        .route(
            "/spaces",
            get(spaces::list).post(spaces::create),
            vec![
                spec::get(
                    "The caller's spaces with its role in each (admins: every space, with \
                     what it holds)",
                    Reader,
                ),
                spec::post("Create a space", Admin).json().created(),
            ],
        )
        .route(
            "/spaces/order",
            put(spaces::reorder),
            vec![spec::put("Put the spaces in this order (every id once)", Admin).json()],
        )
        .route(
            "/spaces/{id}",
            patch(spaces::rename).delete(spaces::delete),
            vec![
                spec::patch("Rename a space", Admin).json(),
                spec::delete(
                    "Delete an empty space (409 space_not_empty, or last_space)",
                    Admin,
                ),
            ],
        )
        .route(
            "/users/{id}/spaces",
            get(spaces::user_spaces).put(spaces::set_user_spaces),
            vec![
                spec::get("A user's space memberships", Admin),
                spec::put(
                    "Replace a user's space memberships (role editor or reader per space)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/users/{id}",
            get(users::get)
                .patch(users::update)
                .delete(users::delete)
                .layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![
                spec::get("Get a user", Admin),
                spec::patch("Update a user (role, name, password, disabled)", Admin),
                spec::delete("Delete a user", Admin),
            ],
        )
        .route(
            "/tokens",
            get(tokens::list).post(tokens::create),
            vec![
                spec::get("List API tokens", Admin),
                spec::post(
                    "Create an API token (shown once); scope `api` (default), `mcp`, \
                     `mcp-write`, `webdav` or `home-assistant`",
                    Admin,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/tokens/{id}",
            delete(tokens::revoke),
            vec![
                spec::delete("Revoke an API token", Admin)
                    .status(200)
                    .produces("application/json"),
            ],
        )
        .merge(library_routes(max_upload))
        .merge(ownership_routes())
        .merge(handover_routes())
        .route(
            "/documents",
            get(documents::list)
                .post(documents::upload)
                .layer(DefaultBodyLimit::max(max_upload)),
            vec![
                spec::get("List documents", Reader),
                spec::post(
                    "Upload files (PDF, JPEG, PNG, WebP, TIFF); 201 if any is new, 200 if all \
                     were known",
                    Editor,
                )
                .multipart()
                .created(),
            ],
        )
}

/// The API routes plus `extra` (tests), with the JSON fallbacks, the CSRF
/// guard and the default body limit.
pub fn router_with(
    state: &AppState,
    extra: Router<AppState>,
    max_upload: usize,
) -> Router<AppState> {
    let (api, _) = routes(max_upload).into_parts("");
    api.merge(extra)
        // Innermost: by-id routes stay inside the caller's spaces.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::spaces::guard,
        ))
        // The guard only wraps matched routes; the fallbacks are added after it so
        // routing errors (404/405) are reported before CSRF failures.
        .route_layer(middleware::from_fn(auth::csrf_guard))
        // `home-assistant` tokens: their two routes only.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::token_scope_guard,
        ))
        // Marks the reads the LAN-trusted reader mode may serve.
        .route_layer(middleware::from_fn(crate::lan::mark))
        // Re-issues sliding reader-device session cookies.
        .route_layer(middleware::from_fn(auth::refresh_cookie))
        // Default for every endpoint; routes with their own limit (upload,
        // credentials) override it.
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(not_found)
}

/// OIDC, passkeys and trusted-header sign-in.
fn signin_routes() -> Routes<AppState> {
    use Access::{Admin, Public, Signed};
    Routes::new()
        .route(
            "/auth/methods",
            get(signin::methods),
            vec![spec::get(
                "Sign-in methods the login page offers (password, OIDC provider, passkeys)",
                Public,
            )],
        )
        .route(
            "/auth/oidc/start",
            get(signin::oidc_start),
            vec![
                spec::get(
                    "Start signing in with the OIDC provider (redirects to it; rate limited \
                     per client address)",
                    Public,
                )
                .query(&[("next", "App path to return to after signing in")])
                .status(303)
                .produces("text/plain"),
            ],
        )
        .route(
            "/auth/oidc/link",
            post(signin::oidc_link),
            vec![spec::post(
                "Start linking the OIDC provider account to the signed-in user: returns \
                 {url} to send the browser to (full browser session)",
                Signed,
            )],
        )
        .route(
            "/auth/oidc/callback",
            get(signin::oidc_callback),
            vec![
                spec::get(
                    "OIDC redirect URI: checks the state, redeems the code, verifies the ID \
                     token and signs in (redirects into the app)",
                    Public,
                )
                .query(&[
                    ("code", "Authorization code"),
                    ("state", "State of the sign-in started here"),
                    ("error", "Error reported by the provider"),
                ])
                .status(303)
                .produces("text/plain"),
            ],
        )
        .route(
            "/auth/passkey/options",
            post(signin::passkey_options).layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![
                spec::post(
                    "A passkey sign-in challenge (optionally for a username)",
                    Public,
                )
                .json(),
            ],
        )
        .route(
            "/auth/passkey",
            post(signin::passkey_login).layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![spec::post("Sign in with a passkey (sets the session cookie)", Public).json()],
        )
        .route(
            "/me/passkeys",
            get(signin::my_passkeys)
                .post(signin::passkey_register)
                .layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
            vec![
                spec::get("The own passkeys", Signed),
                spec::post(
                    "Register a passkey (answer to the options challenge)",
                    Signed,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/me/passkeys/options",
            post(signin::passkey_register_options),
            vec![
                spec::post(
                    "A passkey registration challenge (name, reader_device)",
                    Signed,
                )
                .json(),
            ],
        )
        .route(
            "/me/passkeys/{id}",
            patch(signin::passkey_rename).delete(signin::passkey_delete),
            vec![
                spec::patch("Rename an own passkey", Signed),
                spec::delete("Delete an own passkey", Signed),
            ],
        )
        .route(
            "/me/identities",
            get(signin::my_identities),
            vec![spec::get("The own linked OIDC accounts", Signed)],
        )
        .route(
            "/me/identities/{id}",
            delete(signin::identity_delete),
            vec![spec::delete("Unlink an own OIDC account", Signed)],
        )
        .route(
            "/settings/sign-in",
            get(signin::get_settings).put(signin::put_settings),
            vec![
                spec::get(
                    "Sign-in settings: password policy, OIDC provider, trusted header (the \
                     client secret is never returned)",
                    Admin,
                ),
                spec::put(
                    "Set the sign-in settings (refused when no admin could sign in)",
                    Admin,
                ),
            ],
        )
        .route(
            "/settings/sign-in/recovery",
            get(signin::get_recovery),
            vec![spec::get(
                "Sign-in recovery actions run with `manualhive admin` (audit record, newest \
                 first)",
                Admin,
            )],
        )
        .route(
            "/settings/sign-in/test",
            post(signin::test_settings),
            vec![
                spec::post(
                    "Test the OIDC provider: fetch its discovery document and keys",
                    Admin,
                )
                .json(),
            ],
        )
}

/// Backup download and the open-anywhere export (admins).
fn ownership_routes() -> Routes<AppState> {
    use Access::Admin;
    Routes::new()
        .route(
            "/export",
            get(ownership::status).post(ownership::start),
            vec![
                spec::get("Status of the open-anywhere export", Admin),
                spec::post(
                    "Start an open-anywhere export in the background; optional JSON body \
                     {include_private_annotations: bool} saves whether exports include \
                     private annotations (off by default)",
                    Admin,
                )
                .status(202)
                .produces("application/json"),
            ],
        )
        .route(
            "/backup",
            post(ownership::create_backup),
            vec![
                spec::post(
                    "Create a backup ZIP for download (one at a time; replaces the previous one)",
                    Admin,
                )
                .created(),
            ],
        )
        .route(
            "/backup/{id}",
            get(ownership::download_backup),
            vec![
                spec::get("Download a backup ZIP created by POST /api/backup", Admin)
                    .produces("application/zip"),
            ],
        )
}

/// Print & handover: binder, bundles, continuity kit; slim editions.
fn handover_routes() -> Routes<AppState> {
    use Access::{Admin, Editor, Reader};
    Routes::new()
        .route(
            "/handover/settings",
            get(handover::get_settings).put(handover::put_settings),
            vec![
                spec::get(
                    "Household name and continuity-kit texts for printing",
                    Editor,
                ),
                spec::put("Set the household name and continuity-kit texts", Admin),
            ],
        )
        .route(
            "/handover/jobs",
            post(handover::start_job),
            vec![
                spec::post(
                    "Start making the house binder (kind binder), a handover bundle (bundle, \
                     with location_id or device_id; redact, include_receipts) or the \
                     continuity kit (continuity, admins); runs in the background",
                    Editor,
                )
                .json()
                .status(202)
                .produces("application/json"),
            ],
        )
        .route(
            "/handover/jobs/{id}",
            get(handover::job_status),
            vec![spec::get("Progress of a print & handover job", Editor)],
        )
        .route(
            "/handover/jobs/{id}/file",
            get(handover::job_file),
            vec![
                spec::get("Download the finished binder, bundle or kit", Editor)
                    .produces_any(&["application/pdf", "application/zip"]),
            ],
        )
        .route(
            "/devices/{id}/slim",
            post(slim::start),
            vec![
                spec::post(
                    "Start making the device's slim edition: a PDF with the pages in \
                     the chosen languages (`languages`, default the household's), the pinned \
                     pages first, optionally without generic safety pages \
                     (`leave_out_safety`), with a cover and a page map. Manuals, quick guides, \
                     installation and service manuals (and safety documents unless left out) \
                     the caller can see; never receipts or warranty papers. At most 32 MiB \
                     of stored PDFs per job: larger documents are left out (`too_large`). \
                     Runs in the background in the print job slot (409 `busy`); 429 \
                     `rate_limited` after 6 a hour for non-admins; 422 \
                     `nothing_to_include`",
                    Reader,
                )
                .json()
                .status(202)
                .produces("application/json"),
            ],
        )
        .route(
            "/slim/{id}",
            get(slim::status),
            vec![spec::get(
                "Progress of a slim edition; when done, `result` holds the page map (every \
                 slim page with its document and original page) and what was left out",
                Reader,
            )],
        )
        .route(
            "/slim/{id}/file",
            get(slim::file),
            vec![
                spec::get(
                    "Download a finished slim edition (kept for an hour, for the user who \
                     started it and admins)",
                    Reader,
                )
                .produces("application/pdf"),
            ],
        )
}

/// Locations, devices, documents (except upload), links, pins, notes,
/// essentials, favorites and recents.
fn library_routes(max_upload: usize) -> Routes<AppState> {
    use Access::{Admin, Editor, Reader, Signed};
    const PAGING: &[(&str, &str)] = &[
        ("limit", "Page size"),
        ("before", "Cursor: entries older than this id (next_before)"),
    ];
    const SEARCH: &[(&str, &str)] = &[
        ("q", "Query (words, error codes, model numbers)"),
        ("device", "Only pages of this device's documents"),
        ("document", "Only pages of this document"),
        ("limit", "Page size"),
        ("offset", "Results to skip"),
        (
            "all_languages",
            "true: ignore the own \"My language only\" preference",
        ),
    ];
    Routes::new()
        .route(
            "/locations",
            get(library::list_locations).post(library::create_location),
            vec![
                spec::get("List locations", Reader),
                spec::post("Create a location", Editor).json().created(),
            ],
        )
        .route(
            "/locations/{id}",
            get(library::get_location)
                .put(library::update_location)
                .delete(library::delete_location),
            vec![
                spec::get("Get a location", Reader),
                spec::put("Update a location", Editor),
                spec::delete("Delete a location", Editor),
            ],
        )
        .route(
            "/brands",
            get(library::list_brands),
            vec![spec::get("List brands", Reader)],
        )
        .route(
            "/devices",
            get(library::list_devices).post(library::create_device),
            vec![
                spec::get("List devices", Reader)
                    .query(&[("location_id", "Only devices in this location")]),
                spec::post("Create a device", Editor).json().created(),
            ],
        )
        .route(
            "/devices/{id}",
            get(library::get_device)
                .put(library::update_device)
                .delete(library::delete_device),
            vec![
                spec::get("Get a device with its documents", Reader),
                spec::put("Update a device", Editor),
                spec::delete("Delete a device", Editor),
            ],
        )
        .route(
            "/devices/{id}/space",
            post(spaces::move_device),
            vec![
                spec::post(
                    "Move a device with its documents, stickers and search entries to \
                     another space (editor of both; 409 when a document is shared with a \
                     device that stays)",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/devices/{id}/photo",
            get(photos::get)
                .put(photos::put)
                .delete(photos::delete)
                .layer(DefaultBodyLimit::max(photos::MAX_PHOTO_BYTES + 64 * 1024)),
            vec![
                // Stored as a JPEG thumbnail, or PNG when it has transparency
                // (WebP uploads become one of the two).
                spec::get("The device photo", Reader).produces_any(&["image/jpeg", "image/png"]),
                spec::put(
                    "Set the device photo (JPEG, PNG or WebP, at most 10 MiB)",
                    Editor,
                )
                .multipart(),
                spec::delete("Remove the device photo", Editor),
            ],
        )
        .route(
            "/devices/{id}/attachments",
            get(warranty::list_attachments)
                .post(warranty::add_attachment)
                .layer(DefaultBodyLimit::max(
                    warranty::MAX_ATTACHMENT_BYTES as usize + 64 * 1024,
                )),
            vec![
                spec::get("Receipts and warranty cards of a device", Reader),
                spec::post(
                    "Add a receipt or warranty card (kind; PDF, JPEG, PNG or WebP, at most \
                     25 MiB)",
                    Editor,
                )
                .multipart()
                .created(),
            ],
        )
        .route(
            "/attachments/{id}",
            get(warranty::get_attachment).delete(warranty::delete_attachment),
            vec![
                spec::get("Download a receipt or warranty card", Reader).produces_any(&[
                    "application/pdf",
                    "image/jpeg",
                    "image/png",
                    "image/webp",
                ]),
                spec::delete("Delete a receipt or warranty card", Editor),
            ],
        )
        .route(
            "/nameplates",
            get(nameplates::list)
                .post(nameplates::upload)
                .layer(DefaultBodyLimit::max(max_upload)),
            vec![
                spec::get("Nameplate drafts waiting for review, with matching devices", Reader),
                spec::post(
                    "Add nameplate photos (multipart, at most 50; JPEG, PNG or WebP, at most \
                     25 MiB each): one draft per photo, read by OCR in the background; 201 if \
                     any is new, 200 if all were known",
                    Editor,
                )
                .multipart()
                .created(),
            ],
        )
        .route(
            "/nameplates/{id}",
            get(nameplates::get)
                .put(nameplates::update)
                .delete(nameplates::discard),
            vec![
                spec::get("A nameplate draft", Reader),
                spec::put("Edit a nameplate draft's fields", Editor).json(),
                spec::delete("Discard a nameplate draft and its photo", Editor),
            ],
        )
        .route(
            "/nameplates/{id}/photo",
            get(nameplates::photo),
            vec![spec::get("The photo of a nameplate draft (re-encoded, no metadata)", Reader)
                .produces("image/jpeg")],
        )
        .route(
            "/nameplates/{id}/accept",
            post(nameplates::accept),
            vec![
                spec::post(
                    "Create a device from a nameplate draft (the photo is attached to it)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/nameplates/{id}/merge",
            post(nameplates::merge),
            vec![
                spec::post(
                    "Add a nameplate draft to an existing device (photo attached, missing \
                     facts filled)",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/nameplates/{id}/retry",
            post(nameplates::retry),
            vec![spec::post("Read a nameplate photo again", Editor)],
        )
        .route(
            "/devices/{id}/log",
            get(warranty::list_log).post(warranty::create_log),
            vec![
                spec::get("Fault & repair log of a device, newest first", Reader),
                spec::post("Add a fault or repair", Editor).json().created(),
            ],
        )
        .route(
            "/log/{id}",
            put(warranty::update_log).delete(warranty::delete_log),
            vec![
                spec::put("Replace a fault or repair entry", Editor),
                spec::delete("Delete a fault or repair entry", Editor),
            ],
        )
        .route(
            "/devices/{id}/claim-pack",
            get(warranty::claim_pack),
            vec![
                spec::get(
                    "Warranty claim pack: ZIP with a summary PDF, the nameplate photo, \
                     receipts and warranty cards",
                    Reader,
                )
                .query(&[(
                    "redact_prices",
                    "true: leave prices and repair costs out of the summary",
                )])
                .produces("application/zip"),
            ],
        )
        .route(
            "/warranties",
            get(warranty::ending),
            vec![
                spec::get("Devices whose warranty ends soon, soonest first", Reader).query(&[(
                    "within_days",
                    "Days to look ahead (default 60, at most 3650)",
                )]),
            ],
        )
        .route(
            "/devices/{id}/consumables",
            get(consumables::list).post(consumables::create),
            vec![
                spec::get("Consumables and spare parts of a device", Reader),
                spec::post("Add a consumable or spare part", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/consumables/{id}",
            put(consumables::update).delete(consumables::delete),
            vec![
                spec::put("Replace a consumable", Editor),
                spec::delete("Delete a consumable", Editor),
            ],
        )
        .route(
            "/consumables/{id}/shopping",
            put(consumables::set_shopping),
            vec![spec::put(
                "Put a consumable on the shopping list (needed), check it off (bought) or \
                 take it off (null)",
                Editor,
            )],
        )
        .route(
            "/shopping-list",
            get(consumables::shopping_list),
            vec![spec::get(
                "The shopping list: needed and bought items, grouped by device",
                Reader,
            )],
        )
        .route(
            "/shopping-list/clear",
            post(consumables::clear),
            vec![spec::post(
                "Take the checked-off items off the shopping list",
                Editor,
            )],
        )
        .route(
            "/devices/{id}/tasks",
            get(maintenance::list).post(maintenance::create),
            vec![
                spec::get("Maintenance tasks of a device, soonest due first", Reader),
                spec::post("Add a recurring maintenance task", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/tasks/{id}",
            put(maintenance::update).delete(maintenance::delete),
            vec![
                spec::put("Replace a maintenance task", Editor),
                spec::delete("Delete a maintenance task (its history stays)", Editor),
            ],
        )
        .route(
            "/tasks/{id}/done",
            post(maintenance::done),
            vec![
                spec::post(
                    "Mark a task done (date?, note?): logs it and schedules the next due date",
                    Editor,
                )
                .json()
                .home_assistant(),
            ],
        )
        .route(
            "/maintenance/due",
            get(maintenance::due),
            vec![
                spec::get("Overdue tasks and tasks due soon, soonest first", Reader).query(&[(
                    "within_days",
                    "Days to look ahead (default 14, at most 366)",
                )]),
            ],
        )
        .route(
            "/devices/{id}/task-suggestions",
            get(maintenance::suggestions),
            vec![spec::get(
                "Suggested tasks and consumables of a device (manual pages, category preset)",
                Reader,
            )],
        )
        .route(
            "/devices/{id}/task-suggestions/approve",
            post(maintenance::approve),
            vec![
                spec::post("Approve a suggestion (with edits): creates it", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/devices/{id}/task-suggestions/dismiss",
            post(maintenance::dismiss),
            vec![
                spec::post("Dismiss a suggestion", Editor)
                    .json()
                    .status(204),
            ],
        )
        .route(
            "/presets",
            get(maintenance::list_presets),
            vec![spec::get(
                "Category presets: icon, pinned-page names, tasks, consumables",
                Reader,
            )],
        )
        .route(
            "/assignees",
            get(maintenance::assignees),
            vec![spec::get(
                "Users a task can be assigned to: who sees the device's space (`?device=`) or `?space=`",
                Reader,
            )],
        )
        .route(
            "/devices/{id}/documents",
            get(library::device_documents),
            vec![spec::get("Documents linked to a device", Reader)],
        )
        .route(
            "/devices/{id}/pins",
            get(annotations::device_pins).post(annotations::create_pin),
            vec![
                spec::get("Pinned pages of a device", Reader),
                spec::post("Pin a page to a device", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/devices/{id}/pins/order",
            put(annotations::reorder_pins),
            vec![spec::put("Reorder a device's pins", Editor)],
        )
        .route(
            "/pins/{id}",
            patch(annotations::update_pin).delete(annotations::delete_pin),
            vec![
                spec::patch("Rename a pin", Editor),
                spec::delete("Delete a pin", Editor),
            ],
        )
        .route(
            "/devices/{id}/codes",
            get(codes::device_cards).post(codes::create_card),
            vec![
                spec::get(
                    "Error-code cards of a device (hidden ones included)",
                    Reader,
                ),
                spec::post("Add an error-code card to a device", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/devices/{id}/cheat-sheet",
            get(cheat::get),
            vec![
                spec::get(
                    "A device's one-page cheat sheet: key functions, error codes, maintenance \
                     and consumables, each line with its manual page. Readers get the lines \
                     they may see (AI-written text only once an editor approved it; LAN guests \
                     no AI-derived line); editors every line with its review state, or with \
                     `view=reader` what readers see",
                    Reader,
                )
                .query(&[("view", "`reader`: what readers see (editors' print preview)")]),
            ],
        )
        .route(
            "/devices/{id}/cheat-sheet.pdf",
            get(cheat::pdf),
            vec![
                spec::get(
                    "The cheat sheet as one printable page (as readers see it), with a QR code \
                     to the device",
                    Reader,
                )
                .query(&[("paper", "a4 (default) or letter")])
                .produces("application/pdf"),
            ],
        )
        .route(
            "/devices/{id}/cheat-sheet/lines",
            patch(cheat::update_line),
            vec![
                spec::patch(
                    "Edit (own wording, `text: null` to go back), hide, show or approve one \
                     line of a device's cheat sheet (approving AI text needs the text `seen`, \
                     else 409); edits survive rebuilds and are marked stale when the source \
                     changes; `discard: true` forgets the edit of a line, also one no longer \
                     on the sheet (listed in `orphans` for editors)",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/devices/{id}/cheat-sheet/ai",
            post(cheat::request_ai),
            vec![spec::post(
                "Queue the AI key functions of a device's cheat sheet (feature \
                 `cheat_sheets`; 409 `ai_off` while AI, the feature or the chat model is off)",
                Editor,
            )],
        )
        .route(
            "/code-cards/{id}",
            patch(codes::update_card).delete(codes::delete_card),
            vec![
                spec::patch("Edit, confirm, hide or restore an error-code card", Editor),
                spec::delete("Delete an own error-code card", Editor),
            ],
        )
        .route(
            "/codes/{code}",
            get(codes::code_index),
            vec![spec::get(
                "Where an error code is explained, grouped by device (cards before pages)",
                Reader,
            )],
        )
        .route(
            "/documents/{id}/pins",
            get(annotations::document_pins),
            vec![spec::get("Pins of a document", Reader)],
        )
        .route(
            "/documents/{id}/notes",
            get(annotations::document_notes).post(annotations::create_note),
            vec![
                spec::get("Notes of a document", Reader).query(&[("page", "Only this page")]),
                spec::post("Add a page note", Editor).json().created(),
            ],
        )
        .route(
            "/devices/{id}/notes",
            get(annotations::device_notes).post(annotations::create_device_note),
            vec![
                spec::get("Notes of a device", Reader),
                spec::post("Add a device note", Editor).json().created(),
            ],
        )
        .route(
            "/notes/{id}",
            put(annotations::update_note).delete(annotations::delete_note),
            vec![
                spec::put("Edit a note", Editor),
                spec::delete("Delete a note", Editor),
            ],
        )
        .route(
            "/documents/{id}/annotations",
            get(marks::list).post(marks::create),
            vec![
                spec::get(
                    "Highlights and sticky notes of a document that the caller may see \
                     (the household's and their own private ones), with \
                     `can_create`. Without `page`, at most the first 500 (by page) are \
                     listed, with no truncation flag: ask per page for the rest",
                    Reader,
                )
                .query(&[("page", "Only this page")]),
                spec::post(
                    "Add a highlight (`kind: highlight`, words `from`..`to` of the page's \
                     stored words, optional `quote` to check them: 409 when the page \
                     changed) or a sticky note (`kind: note`, point `x`, `y` in 0..1, \
                     `body`); `private: true` shows it to its author only",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/annotations/{id}",
            patch(marks::update).delete(marks::delete),
            vec![
                spec::patch(
                    "Change an annotation's text (`body`) or, its author only, \
                     `private`",
                    Editor,
                )
                .json(),
                spec::delete("Delete an annotation", Editor),
            ],
        )
        .route(
            "/devices/{id}/annotations",
            get(marks::device_list),
            vec![spec::get(
                "Highlights and sticky notes the caller may see in a device's documents, \
                 by document and page",
                Reader,
            )],
        )
        .route(
            "/devices/{id}/documents/{doc}",
            put(library::link).delete(library::unlink),
            vec![
                spec::put("Link a document to a device", Editor)
                    .no_body()
                    .status(204),
                spec::delete("Unlink a document from a device", Editor),
            ],
        )
        .route(
            "/labels",
            get(labels::list).post(labels::create),
            vec![
                spec::get("List sticker labels", Reader)
                    .query(&[("device", "Only labels of this device and its pins")]),
                spec::post("Create a sticker label", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/labels/sheet.pdf",
            get(labels::sheet),
            vec![
                spec::get("Printable sticker sheet", Editor)
                    .query(&[
                        ("ids", "Comma-separated label codes, in print order"),
                        ("layout", "avery-l7160 (default) or brother-ql-62"),
                        ("start", "1-based position of the first sticker"),
                        ("base_url", "Public base URL encoded in the QR codes"),
                    ])
                    .produces("application/pdf"),
            ],
        )
        .route(
            "/labels/{id}",
            get(labels::get).put(labels::update).delete(labels::delete),
            vec![
                spec::get("Get a sticker label", Reader),
                spec::put("Retarget a sticker label", Editor),
                spec::delete("Delete a sticker label", Editor),
            ],
        )
        .route(
            "/settings/public-url",
            get(labels::get_public_url).put(labels::put_public_url),
            vec![
                spec::get("Public base URL for sticker QR codes", Editor),
                spec::put("Set the public base URL", Admin),
            ],
        )
        .route(
            "/inbox",
            get(inbox::list),
            vec![
                spec::get("Documents waiting to be filed, with suggestions", Reader).query(PAGING),
            ],
        )
        .route(
            "/inbox/{id}/accept",
            post(inbox::accept),
            vec![
                spec::post("File an inbox document (device, type, title)", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/import/url",
            post(import::import_url),
            vec![
                spec::post(
                    "Import a manual from a URL (SSRF-guarded; needs the url_import switch)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/finder/search",
            post(finder::search),
            vec![
                spec::post(
                    "Manual finder: official download links for a scanned code (GS1 Digital \
                     Link, GTIN) or brand and model (brand adapters, Manual Beagle, EPREL); \
                     needs the finder switch; imports nothing",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/finder/cover",
            post(finder::cover).layer(DefaultBodyLimit::max(
                nameplates::MAX_PHOTO_BYTES + 64 * 1024,
            )),
            vec![
                spec::post(
                    "Smart drawer purge: brand and model read from a photo of a paper \
                     manual's cover (multipart, one JPEG, PNG or WebP photo; nothing stored)",
                    Editor,
                )
                .multipart(),
            ],
        )
        .route(
            "/links",
            post(links::create),
            vec![
                spec::post(
                    "Save a web manual or video link as a document (no network request; \
                     snapshot: true also saves a copy of the page)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/documents/{id}/link",
            put(links::update),
            vec![spec::put(
                "Replace URL, title, notes, timestamps and type of a link document",
                Editor,
            )
            .json()],
        )
        .route(
            "/documents/{id}/snapshot",
            get(links::get_snapshot)
                .post(links::create_snapshot)
                .delete(links::delete_snapshot),
            vec![
                spec::get(
                    "The saved copy of a linked web page (sandboxed HTML, scripts removed)",
                    Reader,
                )
                .produces("text/html"),
                spec::post(
                    "Save a copy of the linked web page (one request, no subresources; \
                     needs the url_import switch)",
                    Editor,
                )
                .created(),
                spec::delete("Remove the saved copy of a linked web page", Editor).status(204),
            ],
        )
        .route(
            "/share/{id}",
            get(share::get).delete(share::discard),
            vec![
                spec::get("Files shared to the app (PWA share target), waiting for import", Editor),
                spec::delete("Discard files shared to the app", Editor).status(204),
            ],
        )
        .route(
            "/share/{id}/import",
            post(share::import),
            vec![spec::post("Import files shared to the app into the Inbox", Editor).created()],
        )
        .route(
            "/import/sources",
            get(sources::list),
            vec![spec::get(
                "Import sources (watch folder, e-mail) with settings and status; the password is never returned",
                Admin,
            )],
        )
        .route(
            "/import/sources/{source}",
            put(sources::update),
            vec![
                spec::put(
                    "Change an import source (secret: write-only; null clears it)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/import/sources/{source}/poll",
            post(sources::poll),
            vec![spec::post("Poll an import source now", Admin)],
        )
        .route(
            "/notify/channels",
            get(notify::list).post(notify::create),
            vec![
                spec::get("Notification channels (secrets are never returned)", Admin),
                spec::post("Add a notification channel", Admin)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/notify/channels/{id}",
            patch(notify::update).delete(notify::delete),
            vec![
                spec::patch(
                    "Change a notification channel (secret: write-only; null clears it)",
                    Admin,
                ),
                spec::delete("Delete a notification channel", Admin),
            ],
        )
        .route(
            "/notify/channels/{id}/test",
            post(notify::test),
            vec![spec::post("Send a test message over a channel now", Admin).json()],
        )
        .route(
            "/notify/deliveries",
            get(notify::deliveries),
            vec![
                spec::get("Recent notification messages, newest first", Admin).query(&[
                    ("limit", "At most this many (default 50, at most 500)"),
                    ("channel", "Only this channel"),
                ]),
            ],
        )
        .route(
            "/notify/me",
            get(notify::my_channels),
            vec![spec::get(
                "Notification channels I can opt in to, with my choice",
                Signed,
            )],
        )
        .route(
            "/notify/me/{id}",
            put(notify::subscribe).delete(notify::unsubscribe),
            vec![
                spec::put("Opt in to a channel (address?)", Signed).json(),
                spec::delete("Opt out of a channel", Signed),
            ],
        )
        .route(
            "/outbound",
            get(outbound::list),
            vec![spec::get("Outbound request ledger", Admin).query(&[
                ("limit", "Page size"),
                ("before", "Cursor: entries older than this id (next_before)"),
                ("feature", "Only this outbound feature"),
            ])],
        )
        .route(
            "/settings/outbound",
            get(outbound::get_settings).put(outbound::put_settings),
            vec![
                spec::get("Outbound feature switches", Admin),
                spec::put("Set outbound feature switches", Admin),
            ],
        )
        .route(
            "/settings/source-watch",
            get(source_watch::get_settings).put(source_watch::put_settings),
            vec![
                spec::get("Source watch settings (check interval in days)", Admin),
                spec::put("Set the source watch interval (1-365 days)", Admin).json(),
            ],
        )
        .route(
            "/source-watch",
            get(source_watch::list),
            vec![spec::get(
                "Source watch: every document with a source address, its last check \
                 (unchanged, removed, new revision, skipped, error) and current finding",
                Reader,
            )],
        )
        .route(
            "/documents/{id}/source/check",
            post(source_watch::check),
            vec![spec::post(
                "Check the document's source address now (robots.txt, conditional HEAD or \
                 ranged GET; needs the link_check switch)",
                Editor,
            )],
        )
        .route(
            "/documents/{id}/source/dismiss",
            post(source_watch::dismiss),
            vec![spec::post(
                "Hide the document's current source finding",
                Editor,
            )],
        )
        .route(
            "/documents/{id}/source/import",
            post(source_watch::import),
            vec![
                spec::post(
                    "Import the file at the document's source address as its new version \
                     (the old document is kept and linked; needs the url_import switch)",
                    Editor,
                )
                .created(),
            ],
        )
        .route(
            "/devices/{id}/recalls",
            get(recalls::of_device),
            vec![spec::get(
                "Recalls of a device: confirmed ones; for editors of its space also the \
                 open suggestions (US CPSC and EU Safety Gate, matched locally)",
                Reader,
            )],
        )
        .route(
            "/recalls",
            get(recalls::list),
            vec![
                spec::get(
                    "Recall suggestions (or confirmed recalls) on devices of the spaces the \
                     caller edits",
                    Editor,
                )
                .query(&[(
                    "status",
                    "suggested (default), confirmed or dismissed (admins)",
                )]),
            ],
        )
        .route(
            "/recall-matches/{id}/confirm",
            post(recalls::confirm),
            vec![spec::post(
                "Confirm a recall suggestion: it is shown on the device to everyone who \
                 can see it",
                Editor,
            )],
        )
        .route(
            "/recall-matches/{id}/dismiss",
            post(recalls::dismiss),
            vec![spec::post(
                "Dismiss a recall suggestion (or a confirmed recall); it is never \
                 suggested again for that device",
                Editor,
            )],
        )
        .route(
            "/recall-matches/{id}/restore",
            post(recalls::restore),
            vec![spec::post(
                "Restore a dismissed recall match: it is an open suggestion again",
                Admin,
            )],
        )
        .route(
            "/settings/recalls",
            get(recalls::get_settings).put(recalls::put_settings),
            vec![
                spec::get(
                    "Recall check: sources, their last success and error, next run",
                    Admin,
                ),
                spec::put("Choose the recall sources {cpsc, safety_gate}", Admin).json(),
            ],
        )
        .route(
            "/recalls/check",
            post(recalls::check),
            vec![spec::post(
                "Check for recalls now, in the background (needs the recall switch; at \
                 most every ten minutes)",
                Admin,
            )],
        )
        .route(
            "/settings/finder",
            get(finder::get_settings).put(finder::put_settings),
            vec![
                spec::get(
                    "Manual finder settings (GS1 resolver, brand adapters, Manual Beagle, \
                     EPREL; secrets only as *_set flags)",
                    Admin,
                ),
                spec::put(
                    "Set manual finder settings (eprel_key and manual_beagle_token are \
                     write-only: absent keeps, empty removes)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/settings/ai",
            get(ai::get_settings).put(ai::put_settings),
            vec![
                spec::get(
                    "AI settings: the AI switch, per-feature switches, models per role, \
                     budgets and the providers (API keys only as key_set)",
                    Admin,
                ),
                spec::put(
                    "Set the AI switch, feature switches (switching one off cancels its \
                     jobs), models per role and budgets",
                    Admin,
                ),
            ],
        )
        .route(
            "/ai/providers",
            post(ai::create_provider),
            vec![
                spec::post(
                    "Add an AI provider (openai, ollama or anthropic; api_key write-only)",
                    Admin,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/ai/providers/{id}",
            put(ai::update_provider).delete(ai::delete_provider),
            vec![
                spec::put(
                    "Change an AI provider (api_key write-only: absent keeps, empty removes; \
                     a new address needs it again)",
                    Admin,
                ),
                spec::delete("Remove an AI provider (roles using it are cleared)", Admin),
            ],
        )
        .route(
            "/ai/providers/{id}/test",
            post(ai::test_provider),
            vec![
                spec::post(
                    "Test connection: list the provider's models and run a tiny call with \
                     the chosen or given model (needs AI on)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/ai/providers/{id}/probe",
            post(ai::probe_provider),
            vec![
                spec::post(
                    "Setup probe: list the provider's models with their sizes, measure a \
                     model's prompt and generation speed with a small fixed prompt and say \
                     whether Ask should generate answers or show pages only (needs AI on)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/ai/hardware",
            get(ai::hardware),
            vec![spec::get(
                "This machine's CPU, memory, architecture and GPU (read-only, best effort), \
                 its hardware tier and the suggested features and models per tier",
                Admin,
            )],
        )
        .route(
            "/ai/queue",
            get(ai::queue),
            vec![spec::get(
                "AI job queue: counts by state and feature, budget use, latest jobs",
                Admin,
            )],
        )
        .route(
            "/ai/queue/pause",
            post(ai::pause),
            vec![spec::post("Pause the AI job queue", Admin)],
        )
        .route(
            "/ai/queue/resume",
            post(ai::resume),
            vec![spec::post("Resume the AI job queue", Admin)],
        )
        .route(
            "/ai/queue/test",
            post(ai::test_job),
            vec![
                spec::post(
                    "Queue a test job (a tiny chat call with the chat model; runs once AI \
                     and its feature are on)",
                    Admin,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/ai/delete-all",
            post(ai::delete_all),
            vec![
                spec::post(
                    "Delete all AI data (confirm with the phrase DELETE AI DATA): AI text, \
                     figures (also editor-reviewed figure text), suggestions, the Ask log, \
                     chunks and vectors, jobs, AI cheat sheet edits and the AI ledgers \
                     (this month's usage totals and Ask answer counts are kept); documents, pages, OCR, confirmed \
                     cards/tasks/parts, settings and providers stay. 409 still_stopping when \
                     AI work did not stop in time (nothing deleted)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/ai/usage",
            get(ai::usage),
            vec![spec::get(
                "AI usage: today's calls and tokens, and the latest calls (feature, model, \
                 tokens, duration, outcome)",
                Admin,
            )],
        )
        .route(
            "/settings/paperless",
            get(integrations::get_paperless).put(integrations::put_paperless),
            vec![
                spec::get(
                    "Paperless-ngx settings (address; the API token only as token_set)",
                    Admin,
                ),
                spec::put(
                    "Set the Paperless-ngx address and API token (token write-only: absent \
                     keeps, empty removes; a new address needs the token again)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/settings/homebox",
            get(integrations::get_homebox).put(integrations::put_homebox),
            vec![
                spec::get(
                    "Homebox settings (address, username; password and token only as *_set)",
                    Admin,
                ),
                spec::put(
                    "Set the Homebox address, username, password or API token (secrets \
                     write-only; a new address needs them again)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/settings/home-assistant",
            get(home_assistant::get_settings).put(home_assistant::put_settings),
            vec![
                spec::get(
                    "Home Assistant settings (address; the access token only as token_set)",
                    Admin,
                ),
                spec::put(
                    "Set the Home Assistant address and long-lived access token (token \
                     write-only: absent keeps, empty removes; a new address needs the token \
                     again)",
                    Admin,
                )
                .json(),
            ],
        )
        .route(
            "/settings/home-assistant/instance-id",
            post(home_assistant::new_instance_id),
            vec![spec::post(
                "Give this server a new random instance id (for a restored backup that runs \
                 next to the original: Home Assistant then sees a separate server)",
                Admin,
            )],
        )
        .route(
            "/home-assistant/coverage",
            get(home_assistant::get_coverage),
            vec![spec::get(
                "Home Assistant's devices matched to devices here, with whether each has a \
                 manual (reads the device registry; needs the integrations switch)",
                Editor,
            )],
        )
        .route(
            "/home-assistant/devices/{ha_id}/create",
            post(home_assistant::create_device),
            vec![
                spec::post(
                    "Create a device from a Home Assistant device (name, brand, model, area → \
                     location; name?)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/home-assistant/devices/{ha_id}/link",
            post(home_assistant::link_device),
            vec![
                spec::post(
                    "Link an existing device to a Home Assistant device (device_id)",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/ha/summary",
            get(ha_entities::summary),
            vec![
                spec::get(
                    "Summary for the Home Assistant integration: the server's instance id, \
                     devices with a manual \
                     (location, warranty end, pinned pages, next reminder, app links), household \
                     counts and every reminder; never receipts, warranty papers, saved web links, \
                     prices or sellers. ETag; 304 for a matching If-None-Match",
                    Reader,
                )
                .home_assistant(),
            ],
        )
        .route(
            "/devices/{id}/home-assistant",
            delete(home_assistant::unlink_device),
            vec![spec::delete(
                "Forget the Home Assistant device of a device",
                Editor,
            )],
        )
        .route(
            "/integrations",
            get(integrations::status),
            vec![spec::get(
                "Which integrations are set up and whether the integrations switch is on",
                Editor,
            )],
        )
        .route(
            "/paperless/documents",
            get(integrations::paperless_search),
            vec![
                spec::get(
                    "Search Paperless-ngx (newest documents without a query; needs the \
                     integrations switch)",
                    Editor,
                )
                .query(&[("query", "Full-text query"), ("page", "Page (1-based)")]),
            ],
        )
        .route(
            "/paperless/documents/{pid}/import",
            post(integrations::paperless_import),
            vec![
                spec::post(
                    "Import a Paperless-ngx document's original file (device_id?)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/paperless/documents/{pid}/link",
            post(integrations::paperless_link),
            vec![
                spec::post(
                    "Link a Paperless-ngx document (kept in Paperless, its text indexed; \
                     device_id?)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/documents/{id}/paperless/import",
            post(integrations::paperless_convert),
            vec![spec::post(
                "Keep a copy of a Paperless-linked document (link → import)",
                Editor,
            )],
        )
        .route(
            "/documents/{id}/paperless/file",
            get(integrations::paperless_file),
            vec![
                spec::get(
                    "A Paperless-linked document's file, fetched from Paperless-ngx and \
                     cached (byte ranges supported; signed-in members only)",
                    Reader,
                )
                .produces("application/pdf"),
            ],
        )
        .route(
            "/homebox/items",
            get(integrations::homebox_items),
            vec![
                spec::get("List Homebox items (needs the integrations switch)", Editor)
                    .query(&[("q", "Search text"), ("page", "Page (1-based)")]),
            ],
        )
        .route(
            "/homebox/preview",
            post(integrations::homebox_preview),
            vec![spec::post("Device drafts for Homebox items (item_ids)", Editor).json()],
        )
        .route(
            "/homebox/import",
            post(integrations::homebox_import),
            vec![
                spec::post(
                    "Create devices from confirmed Homebox drafts (items), importing chosen \
                     attachments",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/homebox/items/{item}/attachments/{att}/import",
            post(integrations::homebox_attachment),
            vec![
                spec::post(
                    "Import a Homebox attachment as a document (device_id?)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/search",
            get(search::search),
            vec![spec::get("Full-text search over all pages", Reader).query(SEARCH)],
        )
        .route(
            "/ask",
            get(ask::status).post(ask::ask),
            vec![
                spec::get(
                    "Whether \"Ask your manuals\" is available and writes answers or shows \
                     the best pages only (not for the home network's guests)",
                    Reader,
                ),
                spec::post(
                    "Ask your manuals: a stream of server-sent events, first the best pages \
                     (`pages`), then each answer sentence that cites a retrieved page and \
                     passed the post-check (`sentence`), then the verdict (`done`); \
                     409 while Ask is switched off (ai_deleting while all AI data is being \
                     deleted)",
                    Reader,
                )
                .json()
                .produces("text/event-stream"),
            ],
        )
        .route(
            "/ask/{id}/rating",
            post(ask::rate),
            vec![
                spec::post("Rate one's own answer as helpful or not", Reader)
                    .json()
                    .status(204),
            ],
        )
        .route(
            "/ai/answers",
            get(ask::answers),
            vec![
                spec::get(
                    "The log of Ask answers (question, pages, model, verdict, rating) for \
                     evaluation",
                    Admin,
                )
                .query(&[("limit", "Most answers (1–500, default 100)")]),
            ],
        )
        .route(
            "/search/best",
            get(search::best),
            vec![spec::get("The single best page for a query", Reader).query(SEARCH)],
        )
        .route(
            "/documents/{id}",
            get(documents::get)
                .put(documents::update)
                .delete(documents::delete),
            vec![
                spec::get("Get a document", Reader),
                spec::put("Update a document's metadata", Editor),
                spec::delete("Delete a document and its file", Editor),
            ],
        )
        .route(
            "/documents/{id}/file",
            get(documents::file),
            vec![
                spec::get("The original file (byte ranges supported)", Reader)
                    .produces("application/octet-stream"),
            ],
        )
        .route(
            "/documents/{id}/pdf",
            get(documents::pdf),
            vec![
                spec::get(
                    "The document as PDF (derived PDF for images; byte ranges supported)",
                    Reader,
                )
                .produces("application/pdf"),
            ],
        )
        .route(
            "/documents/{id}/status",
            get(processing::status),
            vec![spec::get("Processing status", Reader)],
        )
        .route(
            "/documents/{id}/toc",
            get(processing::toc),
            vec![spec::get("Table of contents (PDF outline)", Reader)],
        )
        .route(
            "/documents/{id}/chapters",
            get(processing::chapters),
            vec![spec::get("Chapter shortcuts from the PDF outline", Reader)],
        )
        .route(
            "/documents/{id}/ai",
            get(ai_text::get),
            vec![spec::get(
                "A document's AI text for review: page summaries, keywords and questions per \
                 household language, outlines, provenance, grounding drops, re-run proposals \
                 and skipped pages",
                Editor,
            )],
        )
        .route(
            "/documents/{id}/ai/rerun",
            post(ai_text::rerun),
            vec![
                spec::post(
                    "Re-run AI ingest with the current model: results arrive as proposals \
                     shown as a diff before they replace anything (409 while AI works on \
                     the document)",
                    Editor,
                )
                .status(202)
                .produces("application/json"),
            ],
        )
        .route(
            "/documents/{id}/ai/proposals",
            post(ai_text::proposals),
            vec![
                spec::post(
                    "Accept (replace the current AI text) or discard the named re-run \
                     proposals of a document, each named as shown (`{id, generated_at}`)",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/documents/{id}/ai/figures/approve",
            post(ai_text::approve_figures),
            vec![
                spec::post(
                    "Approve all for this manual: shows readers the named figures' AI text, \
                     each named as shown (`{id, generated_at}`, each figure once, else 400); \
                     409 and nothing approved when any of them changed or is no longer \
                     unreviewed",
                    Editor,
                )
                .json(),
            ],
        )
        .route(
            "/ai/page-texts/{id}",
            patch(ai_text::update_page_text),
            vec![spec::patch(
                "Edit, approve, hide or restore a page's AI text (edits survive re-runs)",
                Editor,
            )],
        )
        .route(
            "/ai/figures/{id}",
            patch(ai_text::update_figure),
            vec![spec::patch(
                "Edit, approve, hide or restore a figure's AI description (edits survive \
                 re-runs; approving, or editing an unreviewed figure, needs the \
                 `generated_at` shown, else 409; such an edit sends all three fields)",
                Editor,
            )],
        )
        .route(
            "/devices/{id}/ai/extractions",
            get(extract::list),
            vec![spec::get(
                "The AI's open suggestions for a device (error codes, maintenance intervals, \
                 parts found on its manuals' pages), each with the page's own words it rests \
                 on and provenance; what the device has already is left out",
                Editor,
            )],
        )
        .route(
            "/ai/extractions/{id}/accept",
            post(extract::accept),
            vec![
                spec::post(
                    "Accept an AI suggestion as shown or edited (`generated_at` as shown, else \
                     409): creates a confirmed code card on the manual page, or a task or part \
                     on `device_id`; an existing card is never overwritten (409)",
                    Editor,
                )
                .json()
                .created(),
            ],
        )
        .route(
            "/ai/extractions/{id}/dismiss",
            post(extract::dismiss),
            vec![
                spec::post("Dismiss an AI suggestion (`generated_at` as shown)", Editor)
                    .json()
                    .status(204),
            ],
        )
        .route(
            "/ai/document-texts/{id}",
            patch(ai_text::update_document_text),
            vec![spec::patch(
                "Edit, approve, hide or restore a document's AI outline",
                Editor,
            )],
        )
        .route(
            "/documents/{id}/reprocess",
            post(processing::reprocess),
            vec![
                spec::post("Process a document again", Editor)
                    .status(202)
                    .produces("application/json"),
            ],
        )
        .route(
            "/documents/{id}/pages/{page}",
            get(processing::page),
            vec![spec::get("Text and metadata of a page", Reader)],
        )
        .route(
            "/documents/{id}/pages/{page}/thumb",
            get(processing::thumb),
            vec![spec::get("Page thumbnail", Reader).produces("image/png")],
        )
        .route(
            "/documents/{id}/pages/{page}/matches",
            get(processing::matches),
            vec![
                spec::get("Word boxes of a page matching a query", Reader).query(&[("q", "Query")]),
            ],
        )
        .route(
            "/house-essentials",
            get(library::list_essentials).post(library::create_essential),
            vec![
                spec::get("List house essentials", Reader),
                spec::post("Create a house essential", Editor)
                    .json()
                    .created(),
            ],
        )
        .route(
            "/house-essentials/{id}",
            get(library::get_essential)
                .put(library::update_essential)
                .delete(library::delete_essential),
            vec![
                spec::get("Get a house essential", Reader),
                spec::put("Update a house essential", Editor),
                spec::delete("Delete a house essential", Editor),
            ],
        )
        .route(
            "/favorites",
            get(personal::list_favorites).post(personal::add_favorite),
            vec![
                spec::get("The own favorites", Signed),
                spec::post("Add a favorite", Signed).json().created(),
            ],
        )
        .route(
            "/favorites/{id}",
            delete(personal::remove_favorite),
            vec![spec::delete("Remove a favorite", Signed)],
        )
        .route(
            "/recents",
            get(personal::list_recents).post(personal::record_recent),
            vec![
                spec::get("The own recently viewed pages", Signed)
                    .query(&[("limit", "Most entries")]),
                spec::post("Record a viewed page", Signed).json(),
            ],
        )
}

/// `GET /api/openapi.json`.
async fn openapi() -> Response {
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/json; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        spec::openapi_json(),
    )
        .into_response()
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        name: manualhive_core::NAME,
        version: manualhive_core::VERSION,
    })
}

pub async fn not_found() -> Response {
    ApiError::response(StatusCode::NOT_FOUND, "not_found", "no such API endpoint")
}

pub async fn method_not_allowed() -> Response {
    ApiError::response(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed for this API endpoint",
    )
}
