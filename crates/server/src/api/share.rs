//! The PWA share target: "Share → Manual Hive" on a phone.
//!
//! The manifest's `share_target` posts `multipart/form-data` (title, text,
//! url, files) to `share`, relative to the app — so under Home Assistant
//! Ingress it stays inside the ingress prefix. That POST is a top-level
//! navigation, so it carries the session cookie but no CSRF header; it is
//! therefore not an API mutation:
//!
//! - `POST /share` (outside `/api`) only *parks* the shared files for the
//!   signed-in editor, in memory and the temporary directory, for at most
//!   [`SHARE_TTL`] (one parked share per user; a new one replaces it), then
//!   redirects (303, relative `Location`) to the import screen
//!   `import?share=<id>`. A share with only a link redirects to
//!   `import?url=…&title=…` and parks nothing. Nothing is imported yet.
//! - The import screen shows what was shared; only the user's click
//!   imports it, through `POST /api/share/{id}/import`, which goes through
//!   the normal `/api` CSRF guard.
//!
//! A cross-site page cannot import anything: the session cookie is
//! `SameSite=Lax` (not sent with cross-site POSTs), a request that says
//! `Sec-Fetch-Site: cross-site` is refused outright, and even a parked
//! share needs the CSRF-protected confirmation, by the same user, within
//! the hour. Expired shares are swept every few minutes
//! ([`Shares::start_upkeep`]), so their temporary files never outlive
//! [`SHARE_TTL`] by more than [`SHARE_SWEEP`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_core::Role;
use manualhive_core::store::{FileKind, clean_filename};
use manualhive_db::documents::Provenance;
use serde::Serialize;

use super::documents::{MAX_FILES_PER_UPLOAD, Rejected, UploadResult, Uploaded, store_document};
use super::{ApiError, ApiPath};
use crate::AppState;
use crate::auth::{CurrentUser, EditorUser};
use crate::store::{Received, Upload};

/// How long shared files wait for the user's confirmation.
pub const SHARE_TTL: Duration = Duration::from_secs(3600);
/// How often expired shares are swept.
pub const SHARE_SWEEP: Duration = Duration::from_secs(300);
/// Longest kept title/text/url field (bytes).
const MAX_FIELD: usize = 4096;

struct ParkedFile {
    name: String,
    received: Received,
    kind: FileKind,
}

struct Parked {
    user_id: i64,
    created: Instant,
    title: String,
    text: String,
    url: String,
    files: Vec<ParkedFile>,
    rejected: Vec<Rejected>,
}

/// Parked shares by id (in memory: a restart drops them, and their
/// temporary files are deleted with them).
#[derive(Clone)]
pub struct Shares {
    map: Arc<Mutex<HashMap<String, Parked>>>,
    /// [`SHARE_TTL`], shorter in tests.
    ttl: Duration,
}

impl Default for Shares {
    fn default() -> Self {
        Self::with_ttl(SHARE_TTL)
    }
}

impl std::fmt::Debug for Shares {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shares")
    }
}

impl Shares {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Parked>> {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Shares that wait `ttl` instead of [`SHARE_TTL`].
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            map: Arc::default(),
            ttl,
        }
    }

    /// Drops expired shares (their temporary files go with them).
    fn purge(&self, map: &mut HashMap<String, Parked>) {
        map.retain(|_, p| p.created.elapsed() < self.ttl);
    }

    /// Drops expired shares now; returns how many.
    pub fn purge_expired(&self) -> usize {
        // Dropped outside the lock: deleting temporary files is I/O.
        let expired: Vec<Parked> = {
            let mut map = self.lock();
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, p)| p.created.elapsed() >= self.ttl)
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        expired.len()
    }

    /// Sweeps expired shares every [`SHARE_SWEEP`] (needs a Tokio runtime).
    pub fn start_upkeep(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SHARE_SWEEP).await;
                let shares = this.clone();
                match tokio::task::spawn_blocking(move || shares.purge_expired()).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(removed = n, "expired shares removed"),
                    Err(e) => tracing::warn!("share upkeep task failed: {e}"),
                }
            }
        });
    }

    /// Number of parked shares (for tests and diagnostics).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no share is parked.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn park(&self, p: Parked) -> String {
        let id = random_id();
        let mut map = self.lock();
        self.purge(&mut map);
        let user = p.user_id;
        map.retain(|_, old| old.user_id != user);
        map.insert(id.clone(), p);
        id
    }

    fn take(&self, id: &str, user_id: i64) -> Option<Parked> {
        let mut map = self.lock();
        self.purge(&mut map);
        if map.get(id).is_some_and(|p| p.user_id == user_id) {
            map.remove(id)
        } else {
            None
        }
    }

    fn view(&self, id: &str, user_id: i64) -> Option<SharedView> {
        let mut map = self.lock();
        self.purge(&mut map);
        let p = map.get(id).filter(|p| p.user_id == user_id)?;
        Some(SharedView {
            id: id.to_owned(),
            title: p.title.clone(),
            text: p.text.clone(),
            url: p.url.clone(),
            files: p
                .files
                .iter()
                .map(|f| SharedFile {
                    name: f.name.clone(),
                    size: f.received.size,
                    mime: f.kind.mime(),
                })
                .collect(),
            rejected: p.rejected.clone(),
            expires_in_s: self.ttl.saturating_sub(p.created.elapsed()).as_secs(),
        })
    }
}

fn random_id() -> String {
    use std::fmt::Write;
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

#[derive(Debug, Serialize)]
pub struct SharedFile {
    pub name: String,
    pub size: u64,
    pub mime: &'static str,
}

/// What was shared, for the import screen.
#[derive(Debug, Serialize)]
pub struct SharedView {
    pub id: String,
    pub title: String,
    pub text: String,
    pub url: String,
    pub files: Vec<SharedFile>,
    /// Files that are not PDFs or supported images.
    pub rejected: Vec<Rejected>,
    pub expires_in_s: u64,
}

/// A `303 See Other` to `location` (relative to `/share`, so it stays
/// under any path prefix).
fn see_other(location: &str) -> Response {
    let mut res = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn query_escape(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// The first http(s) URL in a shared text (apps often share "Look at this
/// https://…" as text).
pub fn url_in_text(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '"' | '\'' | ',')))
        .find(|w| {
            (w.starts_with("https://") || w.starts_with("http://"))
                && manualhive_core::links::parse_link_url(w).is_ok()
        })
        .map(str::to_owned)
}

fn cut(mut s: String) -> String {
    if s.len() > MAX_FIELD {
        let mut end = MAX_FIELD;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s.trim().to_owned()
}

/// `GET /share`: nothing to receive; go to the import screen.
pub async fn share_get() -> Response {
    see_other("import")
}

/// `POST /share` (the share target): parks shared files for the signed-in
/// editor and redirects to the import screen (see the module docs).
pub async fn share_post(
    user: Result<CurrentUser, ApiError>,
    State(state): State<AppState>,
    req: Request,
) -> Response {
    // Defence in depth on top of SameSite=Lax: a browser that says the
    // form came from another site is refused (same-origin, same-site,
    // none — the OS share sheet — and absent headers are fine).
    if req
        .headers()
        .get("sec-fetch-site")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return see_other("import?share_error=cross_site");
    }
    let user = match user {
        Ok(u) => u,
        Err(_) => return see_other("import?share_error=signin"),
    };
    if !user.user.role.allows(Role::Editor) {
        return see_other("import?share_error=forbidden");
    }
    match receive(&state, user.user.id, req).await {
        Ok(location) => see_other(&location),
        Err(e) => {
            tracing::info!(user = user.user.id, "share not received: {}", e.message);
            let code = if e.status == StatusCode::PAYLOAD_TOO_LARGE {
                "too_large"
            } else {
                "invalid"
            };
            see_other(&format!("import?share_error={code}"))
        }
    }
}

async fn receive(state: &AppState, user_id: i64, req: Request) -> Result<String, ApiError> {
    let mut form = Multipart::from_request(req, state)
        .await
        .map_err(|e| ApiError::new(e.status(), "invalid", e.body_text()))?;
    let limit = state.config.max_upload_bytes;
    let (mut title, mut text, mut url) = (String::new(), String::new(), String::new());
    let mut files = Vec::new();
    let mut rejected = Vec::new();
    let mut total = 0u64;
    let bad = |e: axum::extract::multipart::MultipartError| {
        ApiError::new(e.status(), "invalid", e.body_text())
    };
    while let Some(mut field) = form.next_field().await.map_err(bad)? {
        if let Some(raw) = field.file_name().map(str::to_owned) {
            if files.len() + rejected.len() >= MAX_FILES_PER_UPLOAD {
                return Err(ApiError::bad_request("too many files"));
            }
            let name = clean_filename(&raw, "shared");
            let mut up = Upload::new(&state.config.tmp_dir())
                .await
                .map_err(ApiError::internal)?;
            let mut refused = false;
            while let Some(chunk) = field.chunk().await.map_err(bad)? {
                total += chunk.len() as u64;
                if total > limit {
                    return Err(ApiError::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "payload_too_large",
                        "too large",
                    ));
                }
                up.write(&chunk).await.map_err(ApiError::internal)?;
                if up.early_kind() == Some(None) {
                    refused = true;
                    break;
                }
            }
            let received = if refused {
                None
            } else {
                Some(up.finish().await.map_err(ApiError::internal)?)
            };
            match received {
                Some(r) if r.size > 0 && r.kind.is_some() => {
                    let kind = r.kind.expect("checked");
                    files.push(ParkedFile {
                        name,
                        received: r,
                        kind,
                    });
                }
                Some(r) if r.size == 0 => rejected.push(Rejected {
                    filename: name,
                    error: "empty",
                    message: "the file is empty".into(),
                }),
                _ => rejected.push(Rejected {
                    filename: name,
                    error: "unsupported_type",
                    message: "not a PDF, JPEG, PNG, WebP or TIFF file".into(),
                }),
            }
            continue;
        }
        let name = field.name().unwrap_or("").to_owned();
        let mut value = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(bad)? {
            if value.len() + chunk.len() > MAX_FIELD * 4 {
                return Err(ApiError::bad_request("field too long"));
            }
            value.extend_from_slice(&chunk);
        }
        let value = cut(String::from_utf8_lossy(&value).into_owned());
        match name.as_str() {
            "title" => title = value,
            "text" => text = value,
            "url" => url = value,
            _ => {}
        }
    }
    if url.is_empty()
        && let Some(found) = url_in_text(&text)
    {
        url = found;
    }
    if files.is_empty() && rejected.is_empty() {
        if url.is_empty() {
            return Ok("import?share_error=empty".into());
        }
        let mut loc = format!("import?url={}", query_escape(&url));
        if !title.is_empty() {
            loc.push_str("&title=");
            loc.push_str(&query_escape(&title));
        }
        return Ok(loc);
    }
    let id = state.shares.park(Parked {
        user_id,
        created: Instant::now(),
        title,
        text,
        url,
        files,
        rejected,
    });
    Ok(format!("import?share={id}"))
}

/// `GET /api/share/{id}` (editors, own shares): what was shared.
pub async fn get(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SharedView>, ApiError> {
    state
        .shares
        .view(&id, user.user.id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("the shared files are gone (they wait one hour)"))
}

/// `DELETE /api/share/{id}` (editors, own shares).
pub async fn discard(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<StatusCode, ApiError> {
    state
        .shares
        .take(&id, user.user.id)
        .map(|_| StatusCode::NO_CONTENT)
        .ok_or_else(|| ApiError::not_found("the shared files are gone"))
}

/// `POST /api/share/{id}/import` (editors, own shares; CSRF-guarded like
/// every API mutation): stores the shared files like an upload; new
/// documents land in the Inbox. 201 if any is new, 200 if all were known.
pub async fn import(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<(StatusCode, Json<UploadResult>), ApiError> {
    let space = user.spaces.write_space(None)?;
    let parked = state
        .shares
        .take(&id, user.user.id)
        .ok_or_else(|| ApiError::not_found("the shared files are gone (they wait one hour)"))?;
    let mut result = UploadResult {
        documents: Vec::new(),
        rejected: parked.rejected,
    };
    for f in parked.files {
        // One file failing (disk full, …) does not lose the others: it is
        // reported like a refused file.
        let name = f.name.clone();
        match store_document(
            &state,
            f.received,
            f.kind,
            f.name,
            Provenance::default(),
            &user.user.username,
            super::documents::Placement::user(space, &user.spaces),
        )
        .await
        {
            Ok((document, created)) => result.documents.push(Uploaded { document, created }),
            Err(e) if e.code == "stored_elsewhere" => result.rejected.push(Rejected {
                filename: name,
                error: "stored_elsewhere",
                message: e.message,
            }),
            Err(e) => {
                tracing::warn!(file = %name, "shared file not imported: {}", e.message);
                result.rejected.push(Rejected {
                    filename: name,
                    error: "import_failed",
                    // The detail (paths, OS errors) stays in the log.
                    message: "the file could not be stored; try again".into(),
                });
            }
        }
    }
    let status = if result.documents.iter().any(|d| d.created) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    tracing::info!(by = %user.user.username, files = result.documents.len(), "shared files imported");
    Ok((status, Json(result)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expired_shares_are_swept_with_their_files() {
        let tmp = tempfile::tempdir().unwrap();
        let park = || async {
            let mut up = Upload::new(tmp.path()).await.unwrap();
            up.write(b"%PDF-1.4 shared").await.unwrap();
            Parked {
                user_id: 1,
                created: Instant::now(),
                title: String::new(),
                text: String::new(),
                url: String::new(),
                files: vec![ParkedFile {
                    name: "a.pdf".into(),
                    received: up.finish().await.unwrap(),
                    kind: FileKind::Pdf,
                }],
                rejected: Vec::new(),
            }
        };
        let ttl = Duration::from_millis(500);
        let shares = Shares::with_ttl(ttl);
        let id = shares.park(park().await);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        // Still waiting: kept.
        assert_eq!(shares.purge_expired(), 0);
        assert!(shares.view(&id, 1).is_some());
        tokio::time::sleep(ttl + Duration::from_millis(50)).await;
        assert_eq!(shares.purge_expired(), 1);
        assert!(shares.is_empty());
        assert!(shares.view(&id, 1).is_none());
        assert_eq!(
            std::fs::read_dir(tmp.path()).unwrap().count(),
            0,
            "temp file deleted"
        );
        // The real default is an hour.
        assert_eq!(Shares::default().ttl, SHARE_TTL);
    }

    #[test]
    fn urls_in_shared_text() {
        assert_eq!(
            url_in_text("Look at this (https://example.com/a?b=1), nice").as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert_eq!(url_in_text("no link here"), None);
        assert_eq!(url_in_text("ftp://x.example/y"), None);
    }
}
