//! One-time upload addresses for files an assistant adds from the person's
//! computer. A PDF does not fit into a JSON-RPC message, so the tool
//! `request_manual_upload` hands out `/mcp/upload/<ticket>`: the assistant
//! sends the file there (`curl -T manual.pdf <address>`).
//!
//! The ticket is the only credential: 32 random bytes, valid once and for
//! [`TTL`], kept in memory. The upload acts for the token that asked for it,
//! which is checked again when the file arrives (MCP still on, token not
//! revoked or expired, owner enabled and still an editor). Anything wrong
//! with a ticket is the same 404. The ticket is left out of the request log
//! ([`crate::http::loggable_path`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use manualhive_core::{DocType, Role};
use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::documents::Provenance;
use serde_json::json;

use super::write;
use crate::AppState;
use crate::api::documents::{Placement, store_document};
use crate::api::{ApiError, db};
use crate::auth::{AuthVia, CurrentUser, hash_token, random_hex};
use crate::store::Upload;

/// How long an address works.
pub const TTL: Duration = Duration::from_secs(15 * 60);
/// Unused addresses one token may hold.
const MAX_PER_TOKEN: usize = 20;

/// What an upload will become.
#[derive(Debug, Clone)]
pub(crate) struct Ticket {
    pub token_id: i64,
    pub base_url: String,
    pub filename: String,
    pub title: Option<String>,
    pub doc_type: DocType,
    pub device_id: Option<i64>,
}

/// The addresses handed out and not used yet, by the hash of their secret.
#[derive(Debug, Clone, Default)]
pub(crate) struct Tickets(Arc<Mutex<HashMap<String, (Instant, Ticket)>>>);

impl Tickets {
    /// A new address' secret; `None` when the token holds too many.
    pub(crate) fn issue(&self, ticket: Ticket, now: Instant) -> Option<String> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (at, _)| now.duration_since(*at) < TTL);
        let held = map
            .values()
            .filter(|(_, t)| t.token_id == ticket.token_id)
            .count();
        if held >= MAX_PER_TOKEN {
            return None;
        }
        let secret = random_hex(32);
        map.insert(hash_token(&secret), (now, ticket));
        Some(secret)
    }

    /// Takes the ticket out: an address works once.
    fn redeem(&self, secret: &str, now: Instant) -> Option<Ticket> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (at, ticket) = map.remove(&hash_token(secret))?;
        (now.duration_since(at) < TTL).then_some(ticket)
    }
}

fn gone() -> ApiError {
    ApiError::not_found(
        "this upload address is unknown, already used or expired; ask for a new one",
    )
}

/// `PUT` or `POST /mcp/upload/{ticket}`: the file as the request body.
pub async fn receive(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    req: Request,
) -> Response {
    let mut res = match store(state, secret, req).await {
        Ok(res) => res,
        Err(e) => e.into_response(),
    };
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn store(state: AppState, secret: String, req: Request) -> Result<Response, ApiError> {
    let ticket = state
        .mcp
        .uploads
        .redeem(&secret, Instant::now())
        .ok_or_else(gone)?;
    let token_id = ticket.token_id;
    let current = db(&state, move |conn| {
        if !super::load(conn)?.enabled {
            return Err(gone());
        }
        let token = api_tokens::get(conn, token_id)?;
        let user = manualhive_db::users::get(conn, token.user_id)?;
        let live = token.scope == Scope::McpWrite.as_str()
            && token.revoked_at.is_none()
            && token.expires_at.is_none_or(|t| t > manualhive_db::now_ms())
            && !user.disabled
            && user.role.allows(Role::Editor);
        if !live {
            return Err(gone());
        }
        let spaces = Arc::new(crate::spaces::load(conn, user.id, None)?);
        Ok(CurrentUser {
            user,
            via: AuthVia::Token { token_id },
            spaces,
        })
    })
    .await?;

    let limit = state.config.max_upload_bytes;
    let too_large = || {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            format!("upload exceeds the limit of {} MiB", limit / (1024 * 1024)),
        )
    };
    let unsupported = || {
        ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "not a PDF, JPEG, PNG, WebP or TIFF file (send the file itself as the request body)",
        )
    };
    let mut up = Upload::new(&state.config.tmp_dir())
        .await
        .map_err(ApiError::internal)?;
    let mut body = req.into_body().into_data_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| ApiError::bad_request(format!("upload cut off: {e}")))?;
        if up.size() + chunk.len() as u64 > limit {
            return Err(too_large());
        }
        up.write(&chunk).await.map_err(ApiError::internal)?;
        if up.early_kind() == Some(None) {
            return Err(unsupported());
        }
    }
    let received = up.finish().await.map_err(ApiError::internal)?;
    let kind = received.kind.ok_or_else(unsupported)?;

    // The new document's space: its device's (which may be gone by now),
    // else the first the owner may edit.
    let space = match ticket.device_id {
        Some(device) => {
            let space = db(&state, move |conn| {
                Ok(manualhive_db::spaces::of_device(conn, device)?)
            })
            .await?
            .ok_or_else(|| ApiError::not_found("device not found"))?;
            current.spaces.check_write(space)?;
            space
        }
        None => current.spaces.write_space(None)?,
    };
    let (document, created) = store_document(
        &state,
        received,
        kind,
        ticket.filename.clone(),
        Provenance::default(),
        &current.user.username,
        Placement::user(space, &current.spaces),
    )
    .await?;
    let settled = write::settle(
        &state,
        current.spaces.clone(),
        document,
        created,
        ticket.title,
        ticket.doc_type,
        ticket.device_id,
    )
    .await?;
    tracing::info!(
        by = %current.user.username, token = token_id, document = settled.id, created,
        "manual added over MCP (upload)"
    );
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(json!({
            "manual_id": settled.id,
            "created": created,
            "link": format!("{}/view/{}", ticket.base_url, settled.id),
        })),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_works_once_and_expires() {
        let t = Tickets::default();
        let ticket = |token_id| Ticket {
            token_id,
            base_url: String::new(),
            filename: "a.pdf".into(),
            title: None,
            doc_type: DocType::Manual,
            device_id: None,
        };
        let now = Instant::now();
        let a = t.issue(ticket(1), now).unwrap();
        assert!(t.redeem("nope", now).is_none());
        assert_eq!(t.redeem(&a, now).unwrap().token_id, 1);
        assert!(t.redeem(&a, now).is_none(), "used");
        let b = t.issue(ticket(1), now).unwrap();
        assert!(t.redeem(&b, now + TTL).is_none(), "expired");
        for _ in 0..MAX_PER_TOKEN {
            assert!(t.issue(ticket(1), now).is_some());
        }
        assert!(t.issue(ticket(1), now).is_none());
        assert!(t.issue(ticket(2), now).is_some(), "per token");
        assert!(t.issue(ticket(1), now + TTL).is_some());
    }
}
