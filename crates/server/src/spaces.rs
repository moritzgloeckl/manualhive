//! Spaces: which spaces a caller may see and edit, and the route
//! guard that keeps every by-id route inside them.
//!
//! Role model: a global admin sees and edits every space. Everyone
//! else sees the spaces they are a member of, with the lower of the
//! membership's role (editor or reader) and their own role. Tokens and
//! reader devices keep their caps on top (the extractors refuse writes).
//! The home network's guest sees the first space only.
//!
//! The web app narrows lists to one space by sending
//! [`SPACE_HEADER`]; without it a caller sees all of its spaces at once.
//! By-id access never depends on the header, only on membership.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use axum::extract::{FromRequestParts, RawPathParams, Request, State};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use manualhive_core::domain::Role;
use manualhive_db::rusqlite::{Connection, OptionalExtension};
use manualhive_db::spaces::{self, Grant};

use crate::AppState;
use crate::api::spec::Access;
use crate::api::{ApiError, db};
use crate::auth::CurrentUser;

/// Request header naming the space the web app shows (its switcher).
pub const SPACE_HEADER: &str = "x-manualhive-space";

/// What the caller may do in which space.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpaceAccess {
    grants: Vec<Grant>,
    /// The space [`SPACE_HEADER`] chose, when the caller may see it.
    chosen: Option<i64>,
}

impl SpaceAccess {
    pub fn new(grants: Vec<Grant>, chosen: Option<i64>) -> Self {
        let chosen = chosen.filter(|c| grants.iter().any(|g| g.space_id == *c));
        SpaceAccess { grants, chosen }
    }

    /// Every space the caller may see (space order).
    pub fn readable(&self) -> Vec<i64> {
        self.grants.iter().map(|g| g.space_id).collect()
    }

    /// The spaces lists show: the chosen one, else every readable one.
    pub fn view(&self) -> Vec<i64> {
        match self.chosen {
            Some(c) => vec![c],
            None => self.readable(),
        }
    }

    pub fn grants(&self) -> &[Grant] {
        &self.grants
    }

    pub fn role_in(&self, space: i64) -> Option<Role> {
        self.grants
            .iter()
            .find(|g| g.space_id == space)
            .map(|g| g.role)
    }

    pub fn can_read(&self, space: i64) -> bool {
        self.role_in(space).is_some()
    }

    /// Whether the caller's space role is editor there (its own role is
    /// checked by the extractors).
    pub fn can_write(&self, space: i64) -> bool {
        self.role_in(space) == Some(Role::Editor)
    }

    /// The space a new item goes to: `requested`, else the chosen space,
    /// else the first space the caller may edit. 404 for a space the
    /// caller cannot see, 403 for one it can only read.
    pub fn write_space(&self, requested: Option<i64>) -> Result<i64, ApiError> {
        let space = match requested.or(self.chosen) {
            Some(s) => s,
            None => self
                .grants
                .iter()
                .find(|g| g.role == Role::Editor)
                .map(|g| g.space_id)
                .ok_or_else(no_write)?,
        };
        self.check_write(space)?;
        Ok(space)
    }

    /// 404 unless the caller may see `space`.
    pub fn check_read(&self, space: i64) -> Result<(), ApiError> {
        if self.can_read(space) {
            Ok(())
        } else {
            Err(ApiError::not_found("space not found"))
        }
    }

    /// 404 unless the caller may see `space`, 403 unless it may edit it.
    pub fn check_write(&self, space: i64) -> Result<(), ApiError> {
        self.check_read(space)?;
        if self.can_write(space) {
            Ok(())
        } else {
            Err(no_write())
        }
    }

    /// `SQL` for "column is one of the viewed spaces", e.g.
    /// `d.space_id IN (1,2)` (ids are integers: no injection).
    pub fn view_sql(&self, column: &str) -> String {
        in_sql(column, &self.view())
    }

    /// `SQL` for "column is one of the readable spaces".
    pub fn readable_sql(&self, column: &str) -> String {
        in_sql(column, &self.readable())
    }
}

/// `column IN (a,b,…)`; `0` (false) for an empty list.
pub fn in_sql(column: &str, ids: &[i64]) -> String {
    spaces::in_list(column, ids)
}

/// The devices of `spaces`.
pub fn device_ids(
    conn: &Connection,
    spaces: &[i64],
) -> Result<std::collections::HashSet<i64>, ApiError> {
    ids_of(conn, "devices", spaces)
}

/// The documents of `spaces`.
pub fn document_ids(
    conn: &Connection,
    spaces: &[i64],
) -> Result<std::collections::HashSet<i64>, ApiError> {
    ids_of(conn, "documents", spaces)
}

fn ids_of(
    conn: &Connection,
    table: &str,
    spaces: &[i64],
) -> Result<std::collections::HashSet<i64>, ApiError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM {table} WHERE {}",
        in_sql("space_id", spaces)
    ))?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Whether a favorite/recent-like target (device and/or document) lies in
/// the given device and document sets.
pub fn target_visible(
    device: Option<i64>,
    document: Option<i64>,
    devices: &std::collections::HashSet<i64>,
    documents: &std::collections::HashSet<i64>,
) -> bool {
    device.is_none_or(|d| devices.contains(&d)) && document.is_none_or(|d| documents.contains(&d))
}

/// 409 `stored_elsewhere`: what the caller tried to add already exists in
/// a space it cannot see. Neither the item nor its space is named.
pub fn stored_elsewhere(what: &str) -> ApiError {
    ApiError::new(
        axum::http::StatusCode::CONFLICT,
        "stored_elsewhere",
        format!("this {what} is already stored in a space you cannot see; ask an admin"),
    )
}

/// Links document `doc` to `device`. A document in another space than the
/// device (an Inbox document) moves to the device's space first, which
/// takes edit rights in both spaces: 404 when the caller cannot see the
/// document's space, 403 `space_read_only` when it can only read either.
/// `access` is `None` for imports nobody is signed in to. Run it in a
/// transaction.
pub fn link_document(
    conn: &Connection,
    access: Option<&SpaceAccess>,
    device: i64,
    doc: i64,
) -> Result<(), ApiError> {
    let to =
        spaces::of_device(conn, device)?.ok_or_else(|| ApiError::not_found("device not found"))?;
    move_document(conn, access, doc, to)?;
    Ok(manualhive_db::documents::link(conn, device, doc)?)
}

/// Moves document `doc` (linked to no device) to space `to`, after
/// checking that the caller may edit both spaces (see [`link_document`]).
pub fn move_document(
    conn: &Connection,
    access: Option<&SpaceAccess>,
    doc: i64,
    to: i64,
) -> Result<(), ApiError> {
    let from =
        spaces::of_document(conn, doc)?.ok_or_else(|| ApiError::not_found("document not found"))?;
    if from == to {
        return Ok(());
    }
    if let Some(access) = access {
        if !access.can_read(from) {
            return Err(ApiError::not_found("document not found"));
        }
        access.check_write(from)?;
        access.check_write(to)?;
    }
    Ok(manualhive_db::documents::move_unlinked(conn, doc, to)?)
}

fn no_write() -> ApiError {
    ApiError::forbidden_code(
        "space_read_only",
        "you can only read this space; ask an admin to make you an editor there",
    )
}

/// The caller's access, from the database (`chosen`: the header's space).
pub fn load(conn: &Connection, user_id: i64, chosen: Option<i64>) -> Result<SpaceAccess, ApiError> {
    Ok(SpaceAccess::new(spaces::grants(conn, user_id)?, chosen))
}

/// The space named by [`SPACE_HEADER`], if any.
pub fn chosen(headers: &HeaderMap) -> Option<i64> {
    headers
        .get(SPACE_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

/// [`load`] on a blocking thread.
pub async fn load_async(
    state: &AppState,
    user_id: i64,
    chosen: Option<i64>,
) -> Result<Arc<SpaceAccess>, ApiError> {
    db(state, move |conn| load(conn, user_id, chosen))
        .await
        .map(Arc::new)
}

// ------------------------------------------------------------ guard --

/// What a route's path parameter names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Device,
    Document,
    Location,
    Essential,
    Label,
    Note,
    Pin,
    Task,
    LogEntry,
    Consumable,
    CodeCard,
    Attachment,
    AiPageText,
    AiDocumentText,
    AiFigure,
    AiExtraction,
    Nameplate,
    ShareLink,
    Annotation,
    RecallMatch,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Device => "device",
            Kind::Document | Kind::AiDocumentText => "document",
            Kind::Location => "location",
            Kind::Essential => "house essential",
            Kind::Label => "label",
            Kind::Note => "note",
            Kind::Pin => "pin",
            Kind::Task => "task",
            Kind::LogEntry => "log entry",
            Kind::Consumable => "consumable",
            Kind::CodeCard => "code card",
            Kind::Attachment => "attachment",
            Kind::AiPageText => "page text",
            Kind::AiFigure => "figure",
            Kind::AiExtraction => "extraction",
            Kind::Nameplate => "nameplate",
            Kind::ShareLink => "share link",
            Kind::Annotation => "annotation",
            Kind::RecallMatch => "recall",
        }
    }

    /// SQL giving the space of `?1`.
    fn sql(self) -> &'static str {
        match self {
            Kind::Device => "SELECT space_id FROM devices WHERE id = ?1",
            Kind::Document => "SELECT space_id FROM documents WHERE id = ?1",
            Kind::Location => "SELECT space_id FROM locations WHERE id = ?1",
            Kind::Essential => "SELECT space_id FROM house_essentials WHERE id = ?1",
            Kind::Label => "SELECT space_id FROM labels WHERE id = ?1",
            Kind::Nameplate => "SELECT space_id FROM nameplate_drafts WHERE id = ?1",
            Kind::ShareLink => "SELECT space_id FROM share_links WHERE id = ?1",
            // Others' private annotations are left to the handler (404 for
            // everyone but the author), so the guard tells nothing about them.
            Kind::Annotation => {
                "SELECT CASE WHEN t.private = 0
                             THEN (SELECT space_id FROM documents WHERE id = t.document_id) END
                 FROM annotations t WHERE t.id = ?1"
            }
            Kind::RecallMatch => {
                "SELECT (SELECT space_id FROM devices WHERE id = t.device_id)
                 FROM recall_matches t WHERE t.id = ?1"
            }
            Kind::Note => {
                "SELECT coalesce((SELECT space_id FROM devices WHERE id = t.device_id),
                                 (SELECT space_id FROM documents WHERE id = t.document_id))
                 FROM notes t WHERE t.id = ?1"
            }
            Kind::CodeCard => {
                "SELECT coalesce((SELECT space_id FROM devices WHERE id = t.device_id),
                                 (SELECT space_id FROM documents WHERE id = t.document_id))
                 FROM code_cards t WHERE t.id = ?1"
            }
            Kind::Pin => {
                "SELECT (SELECT space_id FROM devices WHERE id = t.device_id)
                 FROM pinned_pages t WHERE t.id = ?1"
            }
            Kind::Task => {
                "SELECT (SELECT space_id FROM devices WHERE id = t.device_id)
                 FROM maintenance_tasks t WHERE t.id = ?1"
            }
            Kind::LogEntry => {
                "SELECT (SELECT space_id FROM devices WHERE id = t.device_id)
                 FROM device_log t WHERE t.id = ?1"
            }
            Kind::Consumable => {
                "SELECT (SELECT space_id FROM devices WHERE id = t.device_id)
                 FROM consumables t WHERE t.id = ?1"
            }
            Kind::Attachment => {
                "SELECT (SELECT space_id FROM devices WHERE id = t.device_id)
                 FROM device_attachments t WHERE t.id = ?1"
            }
            Kind::AiPageText => {
                "SELECT (SELECT space_id FROM documents WHERE id = t.document_id)
                 FROM ai_page_texts t WHERE t.id = ?1"
            }
            Kind::AiDocumentText => {
                "SELECT (SELECT space_id FROM documents WHERE id = t.document_id)
                 FROM ai_document_texts t WHERE t.id = ?1"
            }
            Kind::AiFigure => {
                "SELECT (SELECT space_id FROM documents WHERE id = t.document_id)
                 FROM ai_figures t WHERE t.id = ?1"
            }
            Kind::AiExtraction => {
                "SELECT (SELECT space_id FROM documents WHERE id = t.document_id)
                 FROM ai_extractions t WHERE t.id = ?1"
            }
        }
    }
}

/// The space of item `value` of `kind`; `None` when there is no such
/// item (the handler then answers its own 404).
pub fn space_of(conn: &Connection, kind: Kind, value: &str) -> Result<Option<i64>, ApiError> {
    let found: Option<Option<i64>> = if kind == Kind::Label {
        let Some(code) = manualhive_db::labels::normalize_id(value) else {
            return Ok(None);
        };
        conn.query_row(kind.sql(), [code], |r| r.get(0))
            .optional()?
    } else {
        let Ok(id) = value.parse::<i64>() else {
            return Ok(None);
        };
        conn.query_row(kind.sql(), [id], |r| r.get(0)).optional()?
    };
    Ok(found.flatten())
}

/// The by-id routes and what their parameters name. Every route with a
/// path parameter is either here or in [`UNSCOPED`] (a test checks it).
pub const SCOPED: &[(&str, &[(&str, Kind)])] = {
    use Kind::*;
    &[
        ("/api/ai/document-texts/{id}", &[("id", AiDocumentText)]),
        ("/api/ai/extractions/{id}/accept", &[("id", AiExtraction)]),
        ("/api/ai/extractions/{id}/dismiss", &[("id", AiExtraction)]),
        ("/api/ai/figures/{id}", &[("id", AiFigure)]),
        ("/api/ai/page-texts/{id}", &[("id", AiPageText)]),
        ("/api/annotations/{id}", &[("id", Annotation)]),
        ("/api/attachments/{id}", &[("id", Attachment)]),
        ("/api/code-cards/{id}", &[("id", CodeCard)]),
        ("/api/consumables/{id}", &[("id", Consumable)]),
        ("/api/consumables/{id}/shopping", &[("id", Consumable)]),
        ("/api/devices/{id}", &[("id", Device)]),
        ("/api/devices/{id}/ai/extractions", &[("id", Device)]),
        ("/api/devices/{id}/annotations", &[("id", Device)]),
        ("/api/devices/{id}/attachments", &[("id", Device)]),
        ("/api/devices/{id}/cheat-sheet", &[("id", Device)]),
        ("/api/devices/{id}/cheat-sheet.pdf", &[("id", Device)]),
        ("/api/devices/{id}/cheat-sheet/ai", &[("id", Device)]),
        ("/api/devices/{id}/cheat-sheet/lines", &[("id", Device)]),
        ("/api/devices/{id}/claim-pack", &[("id", Device)]),
        ("/api/devices/{id}/codes", &[("id", Device)]),
        ("/api/devices/{id}/consumables", &[("id", Device)]),
        ("/api/devices/{id}/documents", &[("id", Device)]),
        (
            "/api/devices/{id}/documents/{doc}",
            &[("id", Device), ("doc", Document)],
        ),
        ("/api/devices/{id}/home-assistant", &[("id", Device)]),
        ("/api/devices/{id}/log", &[("id", Device)]),
        ("/api/devices/{id}/notes", &[("id", Device)]),
        ("/api/devices/{id}/photo", &[("id", Device)]),
        ("/api/devices/{id}/slim", &[("id", Device)]),
        ("/api/devices/{id}/space", &[("id", Device)]),
        ("/api/devices/{id}/pins", &[("id", Device)]),
        ("/api/devices/{id}/pins/order", &[("id", Device)]),
        ("/api/devices/{id}/recalls", &[("id", Device)]),
        ("/api/devices/{id}/task-suggestions", &[("id", Device)]),
        (
            "/api/devices/{id}/task-suggestions/approve",
            &[("id", Device)],
        ),
        (
            "/api/devices/{id}/task-suggestions/dismiss",
            &[("id", Device)],
        ),
        ("/api/devices/{id}/tasks", &[("id", Device)]),
        ("/api/documents/{id}", &[("id", Document)]),
        ("/api/documents/{id}/ai", &[("id", Document)]),
        (
            "/api/documents/{id}/ai/figures/approve",
            &[("id", Document)],
        ),
        ("/api/documents/{id}/ai/proposals", &[("id", Document)]),
        ("/api/documents/{id}/ai/rerun", &[("id", Document)]),
        ("/api/documents/{id}/annotations", &[("id", Document)]),
        ("/api/documents/{id}/chapters", &[("id", Document)]),
        ("/api/documents/{id}/file", &[("id", Document)]),
        ("/api/documents/{id}/link", &[("id", Document)]),
        ("/api/documents/{id}/notes", &[("id", Document)]),
        ("/api/documents/{id}/pages/{page}", &[("id", Document)]),
        (
            "/api/documents/{id}/pages/{page}/matches",
            &[("id", Document)],
        ),
        (
            "/api/documents/{id}/pages/{page}/thumb",
            &[("id", Document)],
        ),
        ("/api/documents/{id}/paperless/file", &[("id", Document)]),
        ("/api/documents/{id}/paperless/import", &[("id", Document)]),
        ("/api/documents/{id}/pdf", &[("id", Document)]),
        ("/api/documents/{id}/pins", &[("id", Document)]),
        ("/api/documents/{id}/reprocess", &[("id", Document)]),
        ("/api/documents/{id}/snapshot", &[("id", Document)]),
        ("/api/documents/{id}/source/check", &[("id", Document)]),
        ("/api/documents/{id}/source/dismiss", &[("id", Document)]),
        ("/api/documents/{id}/source/import", &[("id", Document)]),
        ("/api/documents/{id}/status", &[("id", Document)]),
        ("/api/documents/{id}/toc", &[("id", Document)]),
        ("/api/house-essentials/{id}", &[("id", Essential)]),
        ("/api/inbox/{id}/accept", &[("id", Document)]),
        ("/api/labels/{id}", &[("id", Label)]),
        ("/api/locations/{id}", &[("id", Location)]),
        ("/api/log/{id}", &[("id", LogEntry)]),
        ("/api/nameplates/{id}", &[("id", Nameplate)]),
        ("/api/nameplates/{id}/accept", &[("id", Nameplate)]),
        ("/api/nameplates/{id}/merge", &[("id", Nameplate)]),
        ("/api/nameplates/{id}/photo", &[("id", Nameplate)]),
        ("/api/nameplates/{id}/retry", &[("id", Nameplate)]),
        ("/api/notes/{id}", &[("id", Note)]),
        ("/api/pins/{id}", &[("id", Pin)]),
        ("/api/recall-matches/{id}/confirm", &[("id", RecallMatch)]),
        ("/api/recall-matches/{id}/dismiss", &[("id", RecallMatch)]),
        ("/api/recall-matches/{id}/restore", &[("id", RecallMatch)]),
        ("/api/share-links/{id}/revoke", &[("id", ShareLink)]),
        ("/api/share-links/{id}/views", &[("id", ShareLink)]),
        ("/api/tasks/{id}", &[("id", Task)]),
        ("/api/tasks/{id}/done", &[("id", Task)]),
    ]
};

/// Routes with a path parameter that does not name an item of a space:
/// the caller's own things (favorites, answers, sign-ins, uploads waiting
/// in the share target, handover and slim jobs), admin-wide settings, and external
/// ids (Paperless, Homebox, Home Assistant), whose handlers check the
/// space of what they touch.
pub const UNSCOPED: &[&str] = &[
    "/api/ai/providers/{id}",
    "/api/ai/providers/{id}/probe",
    "/api/ai/providers/{id}/test",
    "/api/ask/{id}/rating",
    "/api/backup/{id}",
    "/api/codes/{code}",
    "/api/favorites/{id}",
    "/api/handover/jobs/{id}",
    "/api/handover/jobs/{id}/file",
    "/api/home-assistant/devices/{ha_id}/create",
    "/api/home-assistant/devices/{ha_id}/link",
    "/api/homebox/items/{item}/attachments/{att}/import",
    "/api/import/sources/{source}",
    "/api/import/sources/{source}/poll",
    "/api/me/identities/{id}",
    "/api/me/passkeys/{id}",
    "/api/notify/channels/{id}",
    "/api/notify/channels/{id}/test",
    "/api/notify/me/{id}",
    "/api/paperless/documents/{pid}/import",
    "/api/paperless/documents/{pid}/link",
    "/api/share/{id}",
    "/api/share/{id}/import",
    "/api/slim/{id}",
    "/api/slim/{id}/file",
    "/api/spaces/{id}",
    "/api/synonyms/{id}",
    "/api/tokens/{id}",
    "/api/users/{id}",
    "/api/users/{id}/spaces",
    "/go/{id}",
    "/go/{id}/",
    "/dav/{*path}",
    "/mcp/upload/{ticket}",
    "/s/{secret}",
    "/s/{secret}/manual/{doc}",
    "/s/{secret}/manual/{doc}/file",
    "/s/{secret}/manual/{doc}/page/{page}",
    "/s/{secret}/nameplate",
];

fn scoped() -> &'static HashMap<&'static str, &'static [(&'static str, Kind)]> {
    static MAP: OnceLock<HashMap<&'static str, &'static [(&'static str, Kind)]>> = OnceLock::new();
    MAP.get_or_init(|| SCOPED.iter().copied().collect())
}

/// The documented access of each `(method, route)`.
fn access_of(method: &Method, route: &str) -> Option<Access> {
    static MAP: OnceLock<HashMap<(String, String), Access>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for doc in crate::route_table() {
            for op in doc.ops {
                m.insert((op.method.to_string(), doc.path.clone()), op.access);
            }
        }
        m
    });
    let method = if *method == Method::HEAD {
        Method::GET
    } else {
        method.clone()
    };
    map.get(&(method.to_string(), route.to_owned())).copied()
}

/// Route-layer middleware for `/api`: a by-id route ([`SCOPED`]) answers
/// 404 for an item in a space the caller may not see (as if it did not
/// exist), and 403 `space_read_only` for an editor's operation in a space
/// where the caller is only a reader. Unauthenticated requests pass on to
/// the handler, which refuses them as before.
pub async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let route = crate::auth::route_in(req.extensions());
    let Some(params) = scoped().get(route.as_str()).copied() else {
        return next.run(req).await;
    };
    let needs_editor = matches!(
        access_of(req.method(), &route),
        Some(Access::Editor | Access::Admin)
    );
    let (mut parts, body) = req.into_parts();
    let Ok(current) = CurrentUser::from_request_parts(&mut parts, &state).await else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let raw = match RawPathParams::from_request_parts(&mut parts, &state).await {
        Ok(raw) => raw,
        Err(e) => return e.into_response(),
    };
    let mut targets = Vec::new();
    for (name, value) in &raw {
        if let Some((_, kind)) = params.iter().find(|(n, _)| *n == name) {
            targets.push((*kind, value.to_owned()));
        }
    }
    let access = current.spaces.clone();
    let checked = db(&state, move |conn| {
        for (kind, value) in targets {
            let Some(space) = space_of(conn, kind, &value)? else {
                continue;
            };
            if !access.can_read(space) {
                return Err(ApiError::not_found(format!("{} not found", kind.noun())));
            }
            if needs_editor && !access.can_write(space) {
                return Err(no_write());
            }
        }
        Ok(())
    })
    .await;
    if let Err(e) = checked {
        return e.into_response();
    }
    next.run(Request::from_parts(parts, body)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use std::collections::BTreeSet;

    /// Every `/api` route with a path parameter is classified: either the
    /// guard resolves its space ([`SCOPED`]) or it is listed as naming no
    /// item of a space ([`UNSCOPED`]). A new by-id route cannot slip
    /// through unchecked.
    #[test]
    fn every_route_with_a_parameter_is_classified() {
        let routes: BTreeSet<String> = crate::route_table()
            .into_iter()
            .map(|d| d.path)
            .filter(|p| p.contains('{'))
            .collect();
        let scoped: BTreeSet<String> = SCOPED.iter().map(|(p, _)| p.to_string()).collect();
        let unscoped: BTreeSet<String> = UNSCOPED.iter().map(|p| p.to_string()).collect();
        assert!(scoped.is_disjoint(&unscoped));
        let unclassified: Vec<&String> = routes
            .iter()
            .filter(|p| !scoped.contains(*p) && !unscoped.contains(*p))
            .collect();
        assert!(unclassified.is_empty(), "unclassified: {unclassified:#?}");
        let stale: Vec<&String> = scoped
            .union(&unscoped)
            .filter(|p| !routes.contains(*p))
            .collect();
        assert!(stale.is_empty(), "not routes: {stale:#?}");
        // Each scoped parameter exists in its route.
        for (route, params) in SCOPED {
            for (name, _) in *params {
                assert!(route.contains(&format!("{{{name}}}")), "{route}: {name}");
            }
        }
    }

    #[test]
    fn access_views_and_write_spaces() {
        let grants = vec![
            Grant {
                space_id: 1,
                role: Role::Editor,
            },
            Grant {
                space_id: 2,
                role: Role::Reader,
            },
        ];
        let all = SpaceAccess::new(grants.clone(), None);
        assert_eq!(all.readable(), vec![1, 2]);
        assert_eq!(all.view(), vec![1, 2]);
        assert!(all.can_write(1) && !all.can_write(2) && !all.can_read(3));
        assert_eq!(all.write_space(None).unwrap(), 1);
        assert_eq!(
            all.write_space(Some(2)).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            all.write_space(Some(3)).unwrap_err().status,
            StatusCode::NOT_FOUND
        );
        let one = SpaceAccess::new(grants, Some(2));
        assert_eq!(one.view(), vec![2]);
        assert_eq!(one.readable(), vec![1, 2]);
        // Chosen space read-only: new things need an explicit editable space.
        assert!(one.write_space(None).is_err());
        assert_eq!(one.write_space(Some(1)).unwrap(), 1);
    }
}
