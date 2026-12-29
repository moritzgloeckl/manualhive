//! Manual Hive HTTP server: JSON API under `/api` plus the embedded SPA.

pub mod ai;
pub mod api;
pub mod assets;
pub mod auth;
pub mod cheat;
pub mod fetch;
pub mod finder;
pub mod ha_app;
pub mod handover;
pub mod http;
pub mod integrations;
pub mod lan;
pub mod linkcheck;
pub mod logging;
pub mod mcp;
pub mod notify;
pub mod ownership;
pub mod pdffolder;
pub mod recall;
pub mod sharelinks;
pub mod signin;
pub mod slim;
pub mod snapshot;
pub mod sources;
pub mod spaces;
pub mod store;
pub mod test_roots;

use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use manualhive_core::Config;
use manualhive_db::Database;
use manualhive_ingest::{Ingest, IngestConfig};
use manualhive_search::{Search, SearchError};

/// Shared application state handed to handlers.
#[derive(Debug, Clone)]
pub struct AppState {
    pub config: Config,
    pub db: Database,
    /// Failed-login throttle (in memory; resets on restart).
    pub login_limiter: Arc<auth::LoginLimiter>,
    /// Serialises "store file + insert document row" against "delete row +
    /// remove file", so a concurrent upload of the same content as a document
    /// being deleted cannot end up with a row whose file is gone.
    pub store_lock: Arc<tokio::sync::Mutex<()>>,
    /// The ingest pipeline (workers are started by the binary, not here).
    pub ingest: Arc<Ingest>,
    /// Bounds on-demand thumbnail rendering.
    pub render_permits: Arc<tokio::sync::Semaphore>,
    /// The page index (its indexer thread is started by the binary; tests
    /// call [`Search::sync`]).
    pub search: Search,
    /// Readable mirror and export upkeep (its tasks are started by the
    /// binary).
    pub ownership: ownership::Ownership,
    /// Copies of the PDF folder on a share or WebDAV server (its tasks are
    /// started by the binary; tests call [`pdffolder::PdfFolder::tick`]).
    pub pdf_folder: pdffolder::PdfFolder,
    /// Serialises decoding of uploaded photos (nameplates, manual covers):
    /// one at a time, so the worst accepted photo (up to
    /// `manualhive_ingest::nameplate::MAX_DECODE_ALLOC`) is decoded once.
    pub photo_permits: Arc<tokio::sync::Semaphore>,
    /// Bounds concurrent URL imports ([`api::import_slots`]: never more than
    /// the sanitiser children, so imports are refused before snapshots are).
    pub import_permits: Arc<tokio::sync::Semaphore>,
    /// One HTTP backup at a time.
    pub backup_lock: Arc<tokio::sync::Mutex<()>>,
    /// Print & handover jobs (binder, bundles, continuity kit).
    pub handover: handover::Jobs,
    /// Notification scheduler (its minute tick is started by the binary;
    /// tests call [`notify::Notifier::tick_at`]).
    pub notifier: notify::Notifier,
    /// Provenance and link-rot watch (its scheduler is started by the
    /// binary; tests call [`linkcheck::Watcher::tick_at`]).
    pub linkcheck: linkcheck::Watcher,
    /// Recall alerts (its scheduler is started by the binary and does
    /// nothing while the `recall` switch is off; tests call
    /// [`recall::Checker::run_now`]).
    pub recall: recall::Checker,
    /// Watch folder and e-mail import (pollers started by the binary;
    /// tests call [`sources::watch::poll`] / [`sources::email::poll`]).
    pub sources: sources::Sources,
    /// Files shared to the app (PWA share target), waiting for the user's
    /// confirmation.
    pub shares: api::share::Shares,
    /// Runs the web-page snapshot sanitiser in a resource-limited child
    /// process (this binary by default; tests point it at the built
    /// `manualhive` binary).
    pub sanitizer: snapshot::isolate::Sanitizer,
    /// OIDC provider cache and sign-ins waiting for their callback.
    pub oidc: signin::oidc::Oidc,
    /// Passkey ceremonies in progress.
    pub passkeys: signin::passkey::Passkeys,
    /// Per-address limit on anonymous sign-in starts (OIDC, passkeys).
    pub sign_in_starts: signin::StartLimiter,
    /// One Paperless-ngx fetch per cached file at a time.
    pub paperless_fill: integrations::cache::FillLocks,
    /// Largest Home Assistant WebSocket message read (tests lower
    /// it).
    pub ha_max_message: usize,
    /// How long one Home Assistant registry read may take (tests
    /// lower it).
    pub ha_timeout: std::time::Duration,
    /// The AI provider layer and job queue. Its worker is started by
    /// the binary, and only while AI is switched on; tests call
    /// [`ai::Ai::run_pending`].
    pub ai: ai::Ai,
    /// The MCP server's per-caller rate limit.
    pub mcp: mcp::Mcp,
    /// Failed share-link lookups per client address.
    pub share_guard: sharelinks::Guard,
}

impl AppState {
    /// Opens the search index of the data directory (falling back to an
    /// in-memory index, rebuilt from SQLite, when it cannot be used). Fails
    /// with [`SearchError::Locked`] when another process owns the index.
    pub fn new(config: Config, db: Database) -> Result<Self, SearchError> {
        let search = Search::open_or_in_ram(&config.data_dir, db.clone())?;
        let ingest = Ingest::new(db.clone(), IngestConfig::from_config(&config));
        let ownership =
            ownership::Ownership::new(config.data_dir.clone(), db.clone(), config.export_hours);
        let pdf_folder = pdffolder::PdfFolder::new(config.clone(), db.clone());
        let notifier = notify::Notifier::new(db.clone());
        let ai = ai::Ai::new(db.clone());
        ai.attach_ingest(ingest.clone());
        Ok(AppState {
            ai,
            mcp: mcp::Mcp::default(),
            share_guard: sharelinks::Guard::default(),
            linkcheck: linkcheck::Watcher::new(db.clone(), notifier.clone()),
            recall: recall::Checker::new(db.clone(), notifier.clone(), &config),
            notifier,
            sources: sources::Sources::new(),
            shares: api::share::Shares::default(),
            sanitizer: snapshot::isolate::Sanitizer::current_exe()
                .with_max_children(config.sanitize_children)
                .with_limits(snapshot::isolate::Limits {
                    memory_bytes: config.sanitize_memory_bytes,
                    ..Default::default()
                }),
            oidc: signin::oidc::Oidc::default(),
            passkeys: signin::passkey::Passkeys::default(),
            sign_in_starts: signin::StartLimiter::default(),
            paperless_fill: integrations::cache::FillLocks::default(),
            ha_max_message: integrations::home_assistant::MAX_MESSAGE_BYTES,
            ha_timeout: integrations::REQUEST_TIMEOUT,
            ownership,
            pdf_folder,
            ingest,
            search,
            render_permits: Arc::new(tokio::sync::Semaphore::new(
                config.render_concurrency.max(1),
            )),
            photo_permits: Arc::new(tokio::sync::Semaphore::new(1)),
            import_permits: Arc::new(tokio::sync::Semaphore::new(api::import_slots(
                config.sanitize_children,
            ))),
            backup_lock: Arc::new(tokio::sync::Mutex::new(())),
            handover: handover::Jobs::new(handover::dir_in(&config.data_dir)),
            config,
            db,
            login_limiter: Arc::new(auth::LoginLimiter::default()),
            store_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }
}

/// Serves `state` on `listener` until `signal` completes, then shuts down
/// gracefully: running snapshot sanitiser children are killed first (their
/// requests end at once instead of after the sanitiser's wall-clock
/// budget), then in-flight requests are finished. The binary's
/// `serve` command runs this; background workers are stopped by the
/// caller afterwards.
pub async fn serve_until(
    listener: tokio::net::TcpListener,
    state: AppState,
    signal: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let sanitizer = state.sanitizer.clone();
    let app = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            signal.await;
            sanitizer.shutdown();
        })
        .await
}

/// Builds the complete router: `/api/*` (JSON, errors as JSON) and the SPA for
/// every other path.
pub fn router(state: AppState) -> Router {
    router_with(state, api::spec::Routes::new())
}

/// Routes outside `/api`: sticker links (see `api::labels`) and the PWA
/// share target (see `api::share`).
fn root_routes(max_upload: usize) -> api::spec::Routes<AppState> {
    use api::spec::{Access, get as doc_get, post as doc_post};
    api::spec::Routes::new()
        .route(
            "/share",
            axum::routing::post(api::share::share_post)
                .get(api::share::share_get)
                .layer(axum::extract::DefaultBodyLimit::max(max_upload)),
            vec![
                doc_post(
                    "PWA share target: parks shared files for the signed-in editor and \
                     redirects to the import screen (imports nothing by itself)",
                    Access::Public,
                )
                .multipart()
                .status(303)
                .produces("text/plain"),
                doc_get(
                    "Share target without a share: redirects to the import screen",
                    Access::Public,
                )
                .status(303)
                .produces("text/plain"),
            ],
        )
        .route(
            "/mcp",
            // Every method reaches the handler: it answers 404 while MCP is
            // off, 405 for anything but POST while it is on.
            axum::routing::any(mcp::handle),
            vec![
                doc_post(
                    "MCP server (Model Context Protocol 2026-07-28, stateless Streamable \
                     HTTP; legacy initialize also served): tools search_manuals, \
                     lookup_code, list_devices, device_facts and ask_manuals; with an \
                     `mcp-write` token also tools that add and edit manuals and devices. JSON-RPC 2.0 \
                     body; send Accept: application/json, text/event-stream",
                    Access::McpToken,
                )
                .json()
                .produces_any(&["application/json", "text/event-stream"]),
            ],
        )
        .route(
            "/mcp/upload/{ticket}",
            axum::routing::put(mcp::upload::receive).post(mcp::upload::receive),
            {
                const SUMMARY: &str =
                    "One-time upload address handed out by the MCP tool request_manual_upload: \
                     the file is the request body. The ticket authorizes it (once, within 15 \
                     minutes, for the mcp-write token that asked); anything else is 404";
                vec![
                    api::spec::put(SUMMARY, Access::Public).no_body().created(),
                    doc_post(SUMMARY, Access::Public).created(),
                ]
            },
        )
        .merge(dav_routes())
        // Share links: `any` first, so a method other than GET/HEAD gets the
        // guest 404 without an `Allow` header.
        .route(
            "/s/{secret}",
            axum::routing::any(sharelinks::guest::other_method).get(sharelinks::guest::overview),
            vec![
                doc_get(
                    "Share link guest view: notes, house essentials, official links \
                     and, when included, the manuals; a technician pass shows its \
                     device's facts with serial number and nameplate photo, the creator's \
                     note, the fault history, pinned pages and official links. The secret \
                     authorizes it. Unknown, expired, revoked and switched-off links (and \
                     any method but GET and HEAD) answer the same 404",
                    Access::Public,
                )
                .produces("text/html"),
            ],
        )
        .route(
            "/s/{secret}/manual/{doc}",
            axum::routing::any(sharelinks::guest::other_method).get(sharelinks::guest::manual),
            vec![
                doc_get(
                    "Share link: one shared manual as page images (only when the link \
                     includes the files)",
                    Access::Public,
                )
                .query(&[("from", "First page shown")])
                .produces("text/html"),
            ],
        )
        .route(
            "/s/{secret}/manual/{doc}/page/{page}",
            axum::routing::any(sharelinks::guest::other_method).get(sharelinks::guest::page_image),
            vec![
                doc_get(
                    "Share link: one page of a shared manual, rendered as a JPEG",
                    Access::Public,
                )
                .produces("image/jpeg"),
            ],
        )
        .route(
            "/s/{secret}/manual/{doc}/file",
            axum::routing::any(sharelinks::guest::other_method).get(sharelinks::guest::file),
            vec![
                doc_get(
                    "Share link: the shared manual as a PDF (only when the creator allowed \
                     the download)",
                    Access::Public,
                )
                .produces("application/pdf"),
            ],
        )
        .route(
            "/s/{secret}/nameplate",
            axum::routing::any(sharelinks::guest::other_method).get(sharelinks::guest::nameplate),
            vec![
                doc_get(
                    "Technician pass: the device's nameplate photo, re-encoded \
                     without metadata on every request",
                    Access::Public,
                )
                .produces("image/jpeg"),
            ],
        )
        .route(
            "/go/{id}",
            axum::routing::get(api::labels::go),
            vec![
                doc_get(
                    "Sticker link: redirects to the device or page",
                    Access::Public,
                )
                .status(303)
                .produces("text/plain"),
            ],
        )
        .route(
            "/go/{id}/",
            axum::routing::get(api::labels::go_slash),
            vec![
                doc_get("Sticker link (trailing slash)", Access::Public)
                    .status(303)
                    .produces("text/plain"),
            ],
        )
}

/// The PDF folder over WebDAV. Every method reaches the handler (404 while
/// off; PROPFIND and OPTIONS are described in the summary: OpenAPI has no
/// PROPFIND).
fn dav_routes() -> api::spec::Routes<AppState> {
    use api::spec::{Access, get as doc_get};
    let mut routes = api::spec::Routes::new();
    for path in ["/dav", "/dav/", "/dav/{*path}"] {
        routes = routes.route(
            path,
            axum::routing::any(pdffolder::dav::handle),
            vec![
                doc_get(
                    "The manuals as a read-only WebDAV folder (also OPTIONS and PROPFIND); \
                     only with an API token of scope `webdav`, as the password of HTTP Basic \
                     or as Bearer. 404 while off",
                    Access::Public,
                )
                .produces("application/pdf"),
            ],
        );
    }
    routes
}

/// Every route of the server with its documented operations: the `/api`
/// routes (as nested by [`router`]) and the routes outside it. The OpenAPI
/// document is built from this table.
pub fn route_table() -> Vec<api::spec::RouteDoc> {
    let (_, mut docs) = api::routes(0).into_parts("/api");
    let (_, root) = root_routes(0).into_parts("");
    docs.extend(root);
    docs
}

/// [`router`] with `extra` routes merged into the API (mounted under `/api`,
/// behind the same CSRF guard and error handling). Used by tests to exercise
/// the auth extractors on endpoints that later milestones add; they are
/// documented in their own table, which is not part of [`route_table`].
///
/// Every production route must be added through a [`api::spec::Routes`]
/// table ([`api::routes`] or `root_routes`), never with `Router::route` here
/// or elsewhere: the OpenAPI document ([`route_table`]) is built from those
/// tables. Enforced twice: [`documented_only`] answers 404 for any matched
/// route whose path is in no table (so a route added around them is never
/// served), and the `routes_only_come_from_the_route_table` test in
/// `tests/hardening.rs` fails when a `Router` is built anywhere else or
/// anything is added to the router after that guard.
pub fn router_with(state: AppState, extra: api::spec::Routes<AppState>) -> Router {
    let max_upload = usize::try_from(state.config.max_upload_bytes).unwrap_or(usize::MAX);
    let (root, _) = root_routes(max_upload).into_parts("");
    let (extra, extra_docs) = extra.into_parts("/api");
    let documented = Documented::from_docs(route_table().into_iter().chain(extra_docs));
    Router::new()
        .nest("/api", api::router_with(&state, extra, max_upload))
        .merge(root)
        .fallback(fallback)
        // Wraps every route above (and only those: nothing may follow it
        // but the two layers below and the state).
        .layer(axum::middleware::from_fn_with_state(
            std::sync::Arc::new(documented),
            documented_only,
        ))
        .with_state(state)
        // Outermost: every response (errors, assets, fallbacks) gets the
        // security headers, and every request is logged.
        .layer(axum::middleware::from_fn(http::security_headers))
        .layer(axum::middleware::from_fn(http::log_requests))
}

/// Routes whose handler takes every method on purpose and answers the
/// undocumented ones itself: the MCP endpoint and the WebDAV folder (404
/// while off, 405 while on, SECURITY.md). Share-link guest pages under `/s` are not
/// listed: [`documented_only`] answers their undocumented methods with the
/// guest 404 itself.
const ANY_METHOD_ROUTES: &[&str] = &["/mcp", "/dav", "/dav/", "/dav/{*path}"];

/// The documented methods of every documented path (see [`documented_only`]).
#[derive(Debug, Default)]
pub(crate) struct Documented(std::collections::HashMap<String, Vec<Method>>);

impl Documented {
    fn from_docs(docs: impl IntoIterator<Item = api::spec::RouteDoc>) -> Self {
        let mut map: std::collections::HashMap<String, Vec<Method>> =
            std::collections::HashMap::new();
        for d in docs {
            let methods = map.entry(d.path).or_default();
            for op in d.ops {
                if op.method == Method::GET && !methods.contains(&Method::HEAD) {
                    // axum answers HEAD wherever GET is routed.
                    methods.push(Method::HEAD);
                }
                if !methods.contains(&op.method) {
                    methods.push(op.method);
                }
            }
        }
        Documented(map)
    }
}

/// Serves a matched route only when its path is in a route table and the
/// method is documented for it. A route registered on the `Router` around
/// the tables answers the plain 404 of an unknown address and
/// logs an error; an undocumented method on a documented path (r2:
/// one merged onto the path from outside the tables) answers 405, the
/// guest pages under `/s` their 404. Requests no route matched (the SPA
/// and asset fallback, the JSON 404 under `/api`, the guest 404 under
/// `/s`) carry no matched path and pass.
async fn documented_only(
    axum::extract::State(documented): axum::extract::State<std::sync::Arc<Documented>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(matched) = req.extensions().get::<axum::extract::MatchedPath>() else {
        return next.run(req).await;
    };
    let path = req.uri().path();
    let under = |prefix: &str| path == prefix || path.starts_with(&format!("{prefix}/"));
    let Some(methods) = documented.0.get(matched.as_str()) else {
        tracing::error!(
            route = matched.as_str(),
            "a route outside the route tables was refused (add it to a Routes table)"
        );
        return if under("/api") {
            api::not_found().await
        } else if under("/s") {
            sharelinks::guest::not_found()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    };
    if methods.contains(req.method()) || ANY_METHOD_ROUTES.contains(&matched.as_str()) {
        return next.run(req).await;
    }
    if under("/s") {
        return sharelinks::guest::not_found();
    }
    let mut res = if under("/api") {
        api::method_not_allowed().await
    } else {
        StatusCode::METHOD_NOT_ALLOWED.into_response()
    };
    let allow = methods
        .iter()
        .map(Method::as_str)
        .collect::<Vec<_>>()
        .join(",");
    if let Ok(v) = axum::http::HeaderValue::from_str(&allow) {
        res.headers_mut().insert(axum::http::header::ALLOW, v);
    }
    res
}

/// Anything under `/api` that no API route matched is a JSON 404, never the SPA.
async fn fallback(method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return api::not_found().await;
    }
    // Share links: any other address under `/s` is the guest 404,
    // never the app.
    if path == "/s" || path.starts_with("/s/") {
        return sharelinks::guest::not_found();
    }
    assets::serve(method, uri).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    /// The guard serves documented routes, refuses a route that is in no
    /// table (registered on the router directly, nested or not) and lets
    /// the fallback through.
    #[tokio::test]
    async fn a_route_outside_the_tables_is_never_served() {
        let documented = Documented::from_docs([
            api::spec::RouteDoc {
                path: "/api/known/{id}".into(),
                ops: vec![api::spec::get("known", api::spec::Access::Public)],
            },
            api::spec::RouteDoc {
                path: "/known".into(),
                ops: vec![api::spec::get("known", api::spec::Access::Public)],
            },
        ]);
        // An undocumented method merged onto a documented path is refused
        // too.
        let api = Router::new()
            .route(
                "/known/{id}",
                get(|| async { "ok" }).post(|| async { "leak" }),
            )
            .route("/sneaky", get(|| async { "leak" }));
        let app: Router = Router::new()
            .nest("/api", api)
            .route("/known", get(|| async { "ok" }).delete(|| async { "leak" }))
            .route("/sneaky", get(|| async { "leak" }))
            .fallback(|| async { "app" })
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(documented),
                documented_only,
            ));
        for (method, path, status, body) in [
            (Method::GET, "/api/known/1", 200, "ok"),
            (Method::HEAD, "/api/known/1", 200, ""),
            (Method::GET, "/known", 200, "ok"),
            (Method::GET, "/api/sneaky", 404, ""),
            (Method::GET, "/sneaky", 404, ""),
            (Method::GET, "/anything", 200, "app"),
            (Method::POST, "/api/known/1", 405, ""),
            (Method::DELETE, "/known", 405, ""),
        ] {
            let res = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method.clone())
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status().as_u16(), status, "{method} {path}");
            if status == 405 {
                assert_eq!(res.headers()["allow"], "HEAD,GET", "{method} {path}");
            }
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 16)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("leak"), "{path}: {text}");
            if !body.is_empty() {
                assert_eq!(text, body, "{path}");
            }
        }
    }
}
