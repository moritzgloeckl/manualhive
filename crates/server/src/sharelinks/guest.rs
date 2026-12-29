//! The guest view of a share link (`/s/{secret}`): small server-rendered
//! pages without scripts, cookies or third-party anything.
//!
//! - `GET /s/{secret}`: the shared page (house essentials, then each
//!   device's notes, official links and, when included, its manuals);
//! - `GET /s/{secret}/manual/{doc}`: one manual as rendered page images,
//!   [`PAGES_PER_SCREEN`] at a time;
//! - `GET /s/{secret}/manual/{doc}/page/{n}`: one page as a JPEG, rendered
//!   on request (nothing is cached, in memory or on disk);
//! - `GET /s/{secret}/manual/{doc}/file`: the PDF, only when the creator
//!   allowed the download;
//! - `GET /s/{secret}/nameplate`: a technician pass's nameplate photo,
//!   re-encoded without metadata on every request.
//!
//! A technician pass shows its one device's facts with the serial
//! number and nameplate photo, the creator's note, the fault history from
//! the device log, the pinned pages, the official links and, when
//! included, the manuals; nothing of another device, no house essentials
//! and no household notes.
//!
//! Every response carries [`guest_headers`]: `X-Robots-Tag: noindex,
//! nofollow`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store`,
//! a strict CSP (no scripts; the one inline style sheet by hash; images
//! from this origin only) and `Cross-Origin-Resource-Policy: same-origin`;
//! no cookie is ever set. An unknown, expired, revoked or switched-off
//! link, an item outside the shared set and any malformed address all get
//! the same 404 ([`not_found`]), and count as a miss for the address's
//! guessing limit ([`super::Guard`]). Any method but GET and HEAD gets the
//! same 404 too ([`other_method`]).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use manualhive_core::{DocKind, DocType};
use manualhive_db::documents::{self, Document};
use manualhive_db::share_links::{self, Target};
use manualhive_ingest::pdf;
use sha2::{Digest, Sha256};

use super::Shared;
use crate::AppState;
use crate::api::{ApiError, db};
use crate::auth::ClientIp;
use crate::handover::Scope;
use crate::handover::build::{Library, plain_markdown};
use crate::handover::redact;
use crate::ownership::names::html;

/// Pages shown on one screen of a manual.
pub const PAGES_PER_SCREEN: i64 = 20;
/// Largest rendered page (pixels): readable on a phone and on paper,
/// within a few MB of memory while it is drawn.
pub const PAGE_MAX_PX: (u32, u32) = (1000, 1400);
/// JPEG quality of the rendered pages.
const PAGE_QUALITY: u8 = 82;

/// The one style sheet of the guest pages (inline; allowed by its hash).
const CSS: &str = r#"
:root { color-scheme: light; --text: #1d1b16; --muted: #55504a; --line: #d9d3c7; --bg: #fbfaf7; --card: #ffffff; --accent: #7a4d00; }
* { box-sizing: border-box; }
html { -webkit-text-size-adjust: 100%; }
body { margin: 0; font: 1rem/1.5 system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; color: var(--text); background: var(--bg); }
a { color: var(--accent); text-underline-offset: 0.15em; }
a:focus-visible { outline: 3px solid var(--accent); outline-offset: 2px; }
.skip { position: absolute; left: -999px; top: 0; background: var(--card); padding: 0.5rem 1rem; }
.skip:focus { left: 0.5rem; z-index: 1; }
header.top, main, footer { max-width: 46rem; margin: 0 auto; padding: 0 1rem; }
header.top { padding-top: 0.75rem; color: var(--muted); font-size: 0.9rem; }
h1 { font-size: 1.6rem; line-height: 1.25; margin: 0.5rem 0; }
h2 { font-size: 1.25rem; margin: 2rem 0 0.75rem; }
h3 { font-size: 1.1rem; margin: 0 0 0.25rem; }
h4 { font-size: 1rem; margin: 1rem 0 0.35rem; }
.meta, .sub, .hint, .src { color: var(--muted); }
.sub, .src, .hint { font-size: 0.95rem; }
.card { background: var(--card); border: 1px solid var(--line); border-radius: 0.6rem; padding: 1rem; margin: 0 0 1rem; }
.text { white-space: pre-wrap; overflow-wrap: anywhere; margin: 0.25rem 0; }
ul.plain { list-style: none; padding: 0; margin: 0; }
ul.plain > li { padding: 0.45rem 0; border-top: 1px solid var(--line); overflow-wrap: anywhere; }
ul.plain > li:first-child { border-top: 0; }
nav.toc ul { padding-left: 1.2rem; }
nav.pager { display: flex; flex-wrap: wrap; gap: 0.5rem 1.5rem; margin: 1rem 0; }
nav.pager a, .actions a { display: inline-block; padding: 0.6rem 0; min-height: 44px; }
ol.pages { list-style: none; padding: 0; margin: 0; }
ol.pages li { margin: 0 0 1.25rem; }
figure { margin: 0; }
figure img { display: block; width: 100%; max-width: 100%; height: auto; border: 1px solid var(--line); background: #fff; }
figcaption { color: var(--muted); font-size: 0.9rem; margin-top: 0.25rem; }
dl.facts { display: grid; grid-template-columns: max-content 1fr; gap: 0.3rem 1rem; margin: 0 0 1rem; }
dl.facts dt { color: var(--muted); }
dl.facts dd { margin: 0; font-weight: 600; overflow-wrap: anywhere; }
footer { margin-top: 2.5rem; padding-bottom: 2rem; color: var(--muted); font-size: 0.9rem; border-top: 1px solid var(--line); }
@media (min-width: 900px) { h1 { font-size: 2rem; } }
@media print {
  body { background: #fff; font-size: 11pt; }
  .skip, nav.pager, nav.toc, .actions, header.top { display: none; }
  .card { border: 0; padding: 0; break-inside: avoid; }
  a { color: inherit; }
  a[href^="http"]::after { content: " (" attr(href) ")"; font-size: 0.85em; overflow-wrap: anywhere; }
  ol.pages li { break-inside: avoid; break-after: page; }
  figure img { border: 0; }
}
"#;

/// CSP source of [`CSS`].
static CSS_HASH: LazyLock<String> = LazyLock::new(|| {
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(CSS.as_bytes()))
    )
});

/// CSP of the guest HTML pages: nothing runs, nothing loads from
/// elsewhere, no forms, no framing.
pub fn page_csp() -> String {
    format!(
        "default-src 'none'; img-src 'self'; style-src {}; base-uri 'none'; \
         form-action 'none'; frame-ancestors 'none'",
        *CSS_HASH
    )
}

/// CSP of the guest images, files and error pages without styles.
pub const FILE_CSP: &str = "default-src 'none'; base-uri 'none'; form-action 'none'; \
                            frame-ancestors 'none'; sandbox";

/// Adds the guest headers to `res` (and removes any cookie).
pub fn guest_headers(mut res: Response, csp: &str) -> Response {
    let h = res.headers_mut();
    h.remove(header::SET_COOKIE);
    h.insert(
        "x-robots-tag",
        HeaderValue::from_static("noindex, nofollow, noarchive"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    if let Ok(v) = HeaderValue::from_str(csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    res
}

fn html_response(status: StatusCode, body: String) -> Response {
    let res = (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response();
    guest_headers(res, &page_csp())
}

/// The page around `body`.
fn document(title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"robots\" content=\"noindex, nofollow\">\n\
         <meta name=\"referrer\" content=\"no-referrer\">\n\
         <title>{title}</title>\n<style>{CSS}</style>\n</head>\n<body>\n\
         <a class=\"skip\" href=\"#main\">Skip to the content</a>\n\
         <header class=\"top\"><p>Shared from a household&#39;s Manual Hive · read only</p></header>\n\
         <main id=\"main\">\n{body}</main>\n\
         <footer><p>This page was shared with you on purpose and stops working when the \
         link expires or is withdrawn. Manuals remain the work of their manufacturers. \
         To print it, use your browser&#39;s print command.</p></footer>\n\
         </body>\n</html>\n",
        title = html(title),
    )
}

/// The one answer for every link or item a guest may not open.
pub fn not_found() -> Response {
    html_response(
        StatusCode::NOT_FOUND,
        document(
            "Link not available",
            "<h1>This link is not available</h1>\n<p>It may have expired or been \
             withdrawn, or the address is not complete. Ask the person who shared it \
             with you for a new link.</p>\n",
        ),
    )
}

fn too_many(after: std::time::Duration) -> Response {
    let mut res = html_response(
        StatusCode::TOO_MANY_REQUESTS,
        document(
            "Too many attempts",
            "<h1>Too many attempts</h1>\n<p>Too many addresses that do not work were \
             opened from your network. Please try again later.</p>\n",
        ),
    );
    res.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(after.as_secs().max(1)),
    );
    res
}

fn failed(status: StatusCode, message: &str) -> Response {
    html_response(
        status,
        document(
            "Not available right now",
            &format!(
                "<h1>Not available right now</h1>\n<p>{}</p>\n",
                html(message)
            ),
        ),
    )
}

fn internal(e: ApiError) -> Response {
    tracing::warn!(error = %e.message, "share link page failed");
    failed(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong. Please try again later.",
    )
}

/// Checks the address's guessing limit and the link: the shared set, or
/// the response to send (429 or the 404, which also counts as a miss).
async fn admit(state: &AppState, client: &str, secret: Option<&str>) -> Result<Shared, Response> {
    if let Some(after) = state.share_guard.limited(client) {
        return Err(too_many(after));
    }
    let found = match secret.and_then(super::secret_hash) {
        Some(hash) => db(state, move |conn| {
            super::resolve(conn, &hash, manualhive_db::now_ms())
        })
        .await
        .map_err(internal)?,
        None => None,
    };
    found.ok_or_else(|| miss(state, client))
}

/// The 404 for something outside the shared set (counted as a miss).
fn miss(state: &AppState, client: &str) -> Response {
    state.share_guard.miss(client);
    not_found()
}

/// Logs a view (the only write a guest causes); a failure is logged, not
/// shown.
async fn log_view(state: &AppState, link: i64, what: &'static str, headers: &HeaderMap) {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let r = db(state, move |conn| {
        let (browser, os) = super::coarse_client(ua.as_deref());
        crate::api::write_tx(conn, |tx| {
            Ok(share_links::record_view(
                tx,
                link,
                manualhive_db::now_ms(),
                what,
                browser,
                os,
            )?)
        })
    })
    .await;
    if let Err(e) = r {
        tracing::warn!(link, error = %e.message, "share link view not logged");
    }
}

/// `2026-12-23 14:05 UTC`.
fn utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = manualhive_core::intervals::civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        s / 3600,
        (s % 3600) / 60
    )
}

/// An `http(s)` URL and its host, or `None` (nothing else becomes a link).
fn web_link(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim_start_matches("www.").to_owned();
    Some((parsed.into(), host))
}

fn doc_title(doc: &Document) -> String {
    doc.title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| doc.original_filename.clone())
}

/// Multi-line text as an escaped paragraph.
fn text_block(text: &str) -> String {
    format!("<p class=\"text\">{}</p>", html(text.trim()))
}

/// What the overview reads from the database: a finished page, or a
/// technician pass still to be rendered once its photo file is checked.
enum Prepared {
    Page((String, String)),
    Technician(Box<TechnicianPage>),
}

struct TechnicianPage {
    shared: Shared,
    lib: Library,
    facts: redact::TechnicianFacts,
    photo: Option<super::GuestPhoto>,
    device: i64,
}

/// `GET /s/{secret}`: the shared page.
pub async fn overview(
    State(state): State<AppState>,
    ClientIp(client): ClientIp,
    method: Method,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let secret = path.ok().map(|Path(s)| s);
    let shared = match admit(&state, &client, secret.as_deref()).await {
        Ok(s) => s,
        Err(res) => return res,
    };
    let link_id = shared.link.id;
    let secret = secret.unwrap_or_default();
    let store_dir = state.config.store_dir();
    let page_secret = secret.clone();
    let prepared = db(&state, move |conn| {
        let space = shared.link.space_id;
        if let (true, Target::Device(device)) = (shared.link.is_technician(), shared.link.target())
        {
            // A technician pass: the guest library, plus this one device's
            // serial number, fault history and nameplate photo.
            let lib = redact::for_guests(Library::load(conn, &[space])?);
            let dev = manualhive_db::devices::get(conn, device)?;
            let names = redact::private_names(&dev, &manualhive_db::users::list(conn)?);
            let facts =
                redact::for_technician(&dev, manualhive_db::warranty::log(conn, device)?, &names);
            let photo = super::nameplate_photo(conn, device)?;
            return Ok(Prepared::Technician(Box::new(TechnicianPage {
                shared,
                lib,
                facts,
                photo,
                device,
            })));
        }
        let space_name = manualhive_db::spaces::get(conn, space)?.name;
        let mut lib = Library::load(conn, &[space])?;
        lib.load_notes(conn)?;
        let lib = redact::for_guests(lib);
        Ok(Prepared::Page(render_overview(
            &shared,
            &lib,
            &space_name,
            &page_secret,
        )))
    })
    .await;
    let page = match prepared {
        Ok(Prepared::Page(page)) => Ok(page),
        Ok(Prepared::Technician(t)) => {
            // Decided here, from the image header alone: no <img> for a
            // photo the photo route would refuse.
            let photo = match t.photo {
                Some(p) => super::servable_photo(store_dir, p).await.map(|(p, _)| p),
                None => None,
            };
            Ok(render_technician(
                &t.shared, &t.lib, &t.facts, photo, t.device, &secret,
            ))
        }
        Err(e) => Err(e),
    };
    let body = match page {
        Ok((title, body)) => document(&format!("{title} · shared with you"), &body),
        Err(e) => return internal(e),
    };
    if method == Method::GET {
        log_view(&state, link_id, "overview", &headers).await;
    }
    html_response(StatusCode::OK, body)
}

/// The address of a shared manual (at `page`), relative to `/s/{secret}`
/// (its last segment is the secret), so the pages also work behind a path
/// prefix.
fn manual_href(secret: &str, doc: i64, page: Option<i64>) -> String {
    let base = html(secret);
    match page {
        Some(p) => {
            let from = ((p - 1) / PAGES_PER_SCREEN) * PAGES_PER_SCREEN + 1;
            format!("{base}/manual/{doc}?from={from}#page-{p}")
        }
        None => format!("{base}/manual/{doc}"),
    }
}

/// The official links (`<li>`s) and, when included, the shared manuals
/// (`<li>`s) of device `id`.
fn device_links(
    shared: &Shared,
    docs: &HashMap<i64, &Document>,
    by_device: &HashMap<i64, Vec<i64>>,
    id: i64,
    secret: &str,
) -> (String, String) {
    let ids = by_device.get(&id).map(Vec::as_slice).unwrap_or(&[]);
    let mut links = String::new();
    let mut manuals = String::new();
    for doc_id in ids {
        let Some(doc) = docs.get(doc_id) else {
            continue;
        };
        match doc.kind {
            DocKind::Link => {
                let Some(info) = &doc.link else { continue };
                let Some((url, host)) = web_link(&info.url) else {
                    continue;
                };
                let what = if doc.doc_type == DocType::Video {
                    "Video"
                } else {
                    "Web page"
                };
                let origin = if doc.provenance.official {
                    "the manufacturer's site"
                } else {
                    "saved by the household"
                };
                let _ = write!(
                    links,
                    "<li><a href=\"{}\" rel=\"noopener noreferrer nofollow\">{}</a>\
                     <br><span class=\"src\">{what} on {} · {origin}</span>",
                    html(&url),
                    html(&doc_title(doc)),
                    html(&host)
                );
                if !info.notes.trim().is_empty() {
                    links.push_str(&text_block(&info.notes));
                }
                links.push_str("</li>\n");
            }
            DocKind::File => {
                if doc.provenance.official
                    && let Some((url, host)) =
                        doc.provenance.source_url.as_deref().and_then(web_link)
                {
                    let _ = writeln!(
                        links,
                        "<li><a href=\"{}\" rel=\"noopener noreferrer nofollow\">{}</a>\
                         <br><span class=\"src\">Download on {} · the manufacturer's \
                         site</span></li>",
                        html(&url),
                        html(&doc_title(doc)),
                        html(&host)
                    );
                }
                if shared.documents.contains(doc_id) {
                    let pages = doc.page_count.unwrap_or(0);
                    let _ = writeln!(
                        manuals,
                        "<li><a href=\"{}\">{}</a> <span class=\"src\">({pages} {})</span></li>",
                        manual_href(secret, *doc_id, None),
                        html(&doc_title(doc)),
                        if pages == 1 { "page" } else { "pages" }
                    );
                }
            }
            DocKind::Paperless => {}
        }
    }
    (links, manuals)
}

/// The shared page's title and body; `secret` makes the relative links.
fn render_overview(
    shared: &Shared,
    lib: &Library,
    space_name: &str,
    secret: &str,
) -> (String, String) {
    let link = &shared.link;
    let title = match link.target() {
        Target::Device(id) => lib
            .catalog
            .devices
            .iter()
            .find(|d| d.device.id == id)
            .map(|d| d.device.name.clone())
            .unwrap_or_default(),
        Target::Location(id) => lib.scope_name(Scope::Location(id)).unwrap_or_default(),
        Target::Space(_) => format!("House manual: {space_name}"),
    };
    let docs: HashMap<i64, &Document> = lib.catalog.documents.iter().map(|d| (d.id, d)).collect();
    let by_device = lib.catalog.documents_by_device();
    let mut s = String::new();
    let _ = writeln!(s, "<h1>{}</h1>", html(&title));
    let _ = writeln!(
        s,
        "<p class=\"meta\">Shared with {} · works until {}</p>",
        html(&redact::scrub(&link.recipient)),
        html(&utc(link.expires_at))
    );

    let devices: Vec<_> = shared
        .devices
        .iter()
        .filter_map(|id| lib.catalog.devices.iter().find(|d| d.device.id == *id))
        .collect();
    let essentials: Vec<_> = shared
        .essentials
        .iter()
        .filter_map(|id| lib.essentials.iter().find(|e| e.id == *id))
        .collect();

    if devices.len() > 1 {
        s.push_str("<nav class=\"toc\" aria-label=\"On this page\"><ul>\n");
        if !essentials.is_empty() {
            s.push_str("<li><a href=\"#essentials\">House essentials</a></li>\n");
        }
        for d in &devices {
            let _ = writeln!(
                s,
                "<li><a href=\"#device-{}\">{}</a></li>",
                d.device.id,
                html(&d.device.name)
            );
        }
        s.push_str("</ul></nav>\n");
    }

    let manual_href = |doc: i64, page: Option<i64>| manual_href(secret, doc, page);

    if !essentials.is_empty() {
        s.push_str(
            "<section aria-labelledby=\"essentials\">\n<h2 id=\"essentials\">House essentials</h2>\n",
        );
        for e in &essentials {
            s.push_str("<article class=\"card\">\n");
            let _ = writeln!(s, "<h3>{}</h3>", html(&e.title));
            if !e.body.trim().is_empty() {
                s.push_str(&text_block(&plain_markdown(&e.body)));
                s.push('\n');
            }
            if let (Some(doc), Some(page)) = (e.document_id, e.page_no)
                && shared.documents.contains(&doc)
                && let Some(d) = docs.get(&doc)
            {
                let _ = writeln!(
                    s,
                    "<p><a href=\"{}\">See page {page} of {}</a></p>",
                    manual_href(doc, Some(page)),
                    html(&doc_title(d))
                );
            }
            s.push_str("</article>\n");
        }
        s.push_str("</section>\n");
    }

    if !matches!(link.target(), Target::Device(_)) {
        s.push_str("<h2 id=\"devices\">Devices</h2>\n");
        if devices.is_empty() {
            s.push_str("<p class=\"meta\">No devices are shared here yet.</p>\n");
        }
    }
    let heading = if matches!(link.target(), Target::Device(_)) {
        "h2"
    } else {
        "h3"
    };
    let sub = if heading == "h2" { "h3" } else { "h4" };
    for d in &devices {
        let id = d.device.id;
        let _ = writeln!(
            s,
            "<article class=\"card\" id=\"device-{id}\" aria-labelledby=\"device-{id}-h\">"
        );
        if heading == "h3" {
            let _ = writeln!(s, "<h3 id=\"device-{id}-h\">{}</h3>", html(&d.device.name));
        } else {
            let _ = writeln!(
                s,
                "<h2 id=\"device-{id}-h\" class=\"sub\">About this device</h2>"
            );
        }
        let mut facts = Vec::new();
        let bm = d.brand_model();
        if bm != d.device.name {
            facts.push(bm);
        }
        if let Some(loc) = d.location_label() {
            facts.push(loc);
        }
        if !facts.is_empty() {
            let _ = writeln!(s, "<p class=\"sub\">{}</p>", html(&facts.join(" · ")));
        }

        // Notes first.
        let notes = lib.notes.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        if !notes.is_empty() {
            let _ = writeln!(s, "<{sub}>Notes from the household</{sub}>");
            s.push_str("<ul class=\"plain\">\n");
            for n in notes {
                let _ = writeln!(s, "<li>{}</li>", text_block(&n.body));
            }
            s.push_str("</ul>\n");
        }

        // Official links, with where they lead.
        let (links, manuals) = device_links(shared, &docs, &by_device, id, secret);
        if !links.is_empty() {
            let _ = writeln!(s, "<{sub}>Official links</{sub}>");
            s.push_str(LINKS_HINT);
            let _ = write!(s, "<ul class=\"plain\">\n{links}</ul>\n");
        }
        if !manuals.is_empty() {
            let _ = writeln!(s, "<{sub}>Manuals</{sub}>");
            let _ = write!(s, "<ul class=\"plain\">\n{manuals}</ul>\n");
            let pins: Vec<_> = lib
                .pins
                .get(&id)
                .map(|p| {
                    p.iter()
                        .filter(|p| shared.documents.contains(&p.document_id))
                        .collect()
                })
                .unwrap_or_default();
            if !pins.is_empty() {
                let _ = writeln!(s, "<{sub}>Important pages</{sub}>");
                s.push_str("<ul class=\"plain\">\n");
                for p in pins {
                    let doc = docs.get(&p.document_id).map(|d| doc_title(d));
                    let _ = writeln!(
                        s,
                        "<li><a href=\"{}\">{}</a> <span class=\"src\">({}, page {})</span></li>",
                        manual_href(p.document_id, Some(p.page_no)),
                        html(&p.title),
                        html(&doc.unwrap_or_default()),
                        p.page_no
                    );
                }
                s.push_str("</ul>\n");
            }
        }
        if notes.is_empty() && links.is_empty() && manuals.is_empty() {
            s.push_str("<p class=\"meta\">Nothing more is shared for this device.</p>\n");
        }
        s.push_str("</article>\n");
    }
    (title, s)
}

/// The explanation above every list of official links.
const LINKS_HINT: &str = "<p class=\"hint\">These open other websites: the manufacturer's own \
                          pages and pages the household saved. Each link says which site it \
                          opens and where it comes from.</p>\n";

/// A technician pass's page: the device's facts with its serial
/// number and nameplate photo, the creator's note, the fault history, the
/// pinned pages, the official links and, when included, the manuals.
/// Nothing of another device: `device` is the link's own.
fn render_technician(
    shared: &Shared,
    lib: &Library,
    facts: &redact::TechnicianFacts,
    photo: Option<super::GuestPhoto>,
    device: i64,
    secret: &str,
) -> (String, String) {
    let link = &shared.link;
    let Some(d) = lib.catalog.devices.iter().find(|d| d.device.id == device) else {
        return (String::new(), String::new());
    };
    let docs: HashMap<i64, &Document> = lib.catalog.documents.iter().map(|d| (d.id, d)).collect();
    let by_device = lib.catalog.documents_by_device();
    // The device name and location are labels a household writes ("Ben's
    // room"): household names in them are taken out.
    let name = redact::without_names(&d.device.name, &facts.names);
    let mut s = String::new();
    let _ = writeln!(s, "<h1>{}</h1>", html(&name));
    let _ = writeln!(
        s,
        "<p class=\"meta\">Technician pass for {} · works until {}</p>",
        html(&redact::scrub(&link.recipient)),
        html(&utc(link.expires_at))
    );

    if let Some(note) = &link.note {
        s.push_str(
            "<section class=\"card\" aria-labelledby=\"note-h\">\n\
             <h2 id=\"note-h\">Note from the household</h2>\n",
        );
        s.push_str(&text_block(note));
        s.push_str("\n</section>\n");
    }

    s.push_str("<section class=\"card\" aria-labelledby=\"device-h\">\n<h2 id=\"device-h\">Device</h2>\n<dl class=\"facts\">\n");
    let mut fact = |label: &str, value: Option<&str>| {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
            let _ = writeln!(s, "<dt>{label}</dt><dd>{}</dd>", html(v));
        }
    };
    fact("Brand", d.brand.as_deref());
    fact("Model", d.device.model.as_deref());
    fact("Serial number", facts.serial.as_deref());
    fact("Type", d.device.device_type.as_deref());
    let location = d
        .location_label()
        .map(|l| redact::without_names(&l, &facts.names));
    fact("Location", location.as_deref());
    s.push_str("</dl>\n");
    if let Some(photo) = photo {
        // The device photo stands in when there is no nameplate photo.
        let caption = if photo.nameplate {
            "Nameplate photo"
        } else {
            "Device photo"
        };
        let _ = writeln!(
            s,
            "<figure><img class=\"plate\" src=\"{}/nameplate\" alt=\"{caption} of {}\">\
             <figcaption>{caption}</figcaption></figure>",
            html(secret),
            html(&name)
        );
    }
    s.push_str("</section>\n");

    s.push_str("<section aria-labelledby=\"faults-h\">\n<h2 id=\"faults-h\">Fault history</h2>\n");
    if facts.log.is_empty() {
        s.push_str("<p class=\"meta\">Nothing is recorded in the device log.</p>\n");
    } else {
        s.push_str("<ul class=\"plain\">\n");
        for e in &facts.log {
            let kind = match e.kind {
                manualhive_db::warranty::LogKind::Fault => "Fault",
                manualhive_db::warranty::LogKind::Repair => "Repair",
                manualhive_db::warranty::LogKind::Maintenance => "Maintenance",
            };
            let _ = writeln!(
                s,
                "<li><strong>{}</strong> · {kind}{}</li>",
                html(&e.date),
                text_block(&e.description)
            );
        }
        s.push_str("</ul>\n");
    }
    s.push_str("</section>\n");

    let pins = lib.pins.get(&device).map(Vec::as_slice).unwrap_or(&[]);
    if !pins.is_empty() {
        s.push_str(
            "<section aria-labelledby=\"pins-h\">\n<h2 id=\"pins-h\">Important pages</h2>\n\
             <ul class=\"plain\">\n",
        );
        for p in pins {
            let doc = docs
                .get(&p.document_id)
                .map(|d| doc_title(d))
                .unwrap_or_default();
            let where_ = format!("{}, page {}", doc, p.page_no);
            if shared.documents.contains(&p.document_id) {
                let _ = writeln!(
                    s,
                    "<li><a href=\"{}\">{}</a> <span class=\"src\">({})</span></li>",
                    manual_href(secret, p.document_id, Some(p.page_no)),
                    html(&p.title),
                    html(&where_)
                );
            } else {
                let _ = writeln!(
                    s,
                    "<li>{} <span class=\"src\">({})</span></li>",
                    html(&p.title),
                    html(&where_)
                );
            }
        }
        s.push_str("</ul>\n</section>\n");
    }

    let (links, manuals) = device_links(shared, &docs, &by_device, device, secret);
    if !links.is_empty() {
        s.push_str(
            "<section aria-labelledby=\"links-h\">\n<h2 id=\"links-h\">Official links</h2>\n",
        );
        s.push_str(LINKS_HINT);
        let _ = write!(s, "<ul class=\"plain\">\n{links}</ul>\n</section>\n");
    }
    if !manuals.is_empty() {
        s.push_str("<section aria-labelledby=\"manuals-h\">\n<h2 id=\"manuals-h\">Manuals</h2>\n");
        let _ = write!(s, "<ul class=\"plain\">\n{manuals}</ul>\n</section>\n");
    }
    (name, s)
}

/// The query's `from` (first page shown), at least 1.
fn from_page(query: Option<&str>) -> i64 {
    query
        .unwrap_or("")
        .split('&')
        .find_map(|kv| kv.strip_prefix("from="))
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1)
}

/// The shared manual `doc`, or the miss response.
async fn shared_manual(
    state: &AppState,
    client: &str,
    shared: &Shared,
    doc: Option<&str>,
) -> Result<Document, Response> {
    let Some(id) = doc.and_then(|d| d.parse::<i64>().ok()) else {
        return Err(miss(state, client));
    };
    if !shared.documents.contains(&id) {
        return Err(miss(state, client));
    }
    let found = db(state, move |conn| Ok(documents::get(conn, id)?))
        .await
        .ok()
        .and_then(redact::guest_document)
        .filter(|d| d.kind == DocKind::File && d.page_count.is_some());
    found.ok_or_else(|| miss(state, client))
}

/// `GET /s/{secret}/manual/{doc}`: one manual, page images
/// [`PAGES_PER_SCREEN`] at a time.
pub async fn manual(
    State(state): State<AppState>,
    ClientIp(client): ClientIp,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let (secret, doc) = match path {
        Ok(Path((s, d))) => (Some(s), Some(d)),
        Err(_) => (None, None),
    };
    let shared = match admit(&state, &client, secret.as_deref()).await {
        Ok(s) => s,
        Err(res) => return res,
    };
    let doc = match shared_manual(&state, &client, &shared, doc.as_deref()).await {
        Ok(d) => d,
        Err(res) => return res,
    };
    let secret = secret.unwrap_or_default();
    let count = doc.page_count.unwrap_or(0);
    let from = from_page(query.as_deref()).min(count.max(1));
    let to = (from + PAGES_PER_SCREEN - 1).min(count);
    let title = doc_title(&doc);
    let id = doc.id;
    let mut s = String::new();
    let _ = writeln!(s, "<h1>{}</h1>", html(&title));
    let _ = writeln!(
        s,
        "<p class=\"meta\">{count} {} · shared with {} · works until {}</p>",
        if count == 1 { "page" } else { "pages" },
        html(&redact::scrub(&shared.link.recipient)),
        html(&utc(shared.link.expires_at))
    );
    let _ = write!(
        s,
        "<p class=\"actions\"><a href=\"../../{}\">Back to the shared page</a>",
        html(&secret)
    );
    if shared.link.allow_download {
        let _ = write!(s, " · <a href=\"{id}/file\" download>Download the PDF</a>");
    }
    s.push_str("</p>\n");
    let pager = {
        let mut p = String::new();
        if count > PAGES_PER_SCREEN {
            let _ = write!(
                p,
                "<nav class=\"pager\" aria-label=\"Pages\"><span>Pages {from}–{to} of {count}</span>"
            );
            if from > 1 {
                let prev = (from - PAGES_PER_SCREEN).max(1);
                let _ = write!(p, "<a href=\"{id}?from={prev}\">Previous pages</a>");
            }
            if to < count {
                let _ = write!(p, "<a href=\"{id}?from={}\">Next pages</a>", to + 1);
            }
            p.push_str("</nav>\n");
        }
        p
    };
    s.push_str(&pager);
    s.push_str("<ol class=\"pages\">\n");
    for n in from..=to {
        let _ = writeln!(
            s,
            "<li id=\"page-{n}\"><figure><img src=\"{id}/page/{n}\" alt=\"Page {n} of {t}\" \
             loading=\"lazy\"><figcaption>Page {n}</figcaption></figure></li>",
            t = html(&title)
        );
    }
    s.push_str("</ol>\n");
    s.push_str(&pager);
    let body = document(&format!("{title} · shared manual"), &s);
    if method == Method::GET {
        log_view(&state, shared.link.id, "manual", &headers).await;
    }
    html_response(StatusCode::OK, body)
}

/// `GET /s/{secret}/manual/{doc}/page/{n}`: one page as a JPEG.
pub async fn page_image(
    State(state): State<AppState>,
    ClientIp(client): ClientIp,
    path: Result<Path<(String, String, String)>, PathRejection>,
) -> Response {
    let (secret, doc, page) = match path {
        Ok(Path((s, d, p))) => (Some(s), Some(d), Some(p)),
        Err(_) => (None, None, None),
    };
    let shared = match admit(&state, &client, secret.as_deref()).await {
        Ok(s) => s,
        Err(res) => return res,
    };
    let doc = match shared_manual(&state, &client, &shared, doc.as_deref()).await {
        Ok(d) => d,
        Err(res) => return res,
    };
    let count = doc.page_count.unwrap_or(0);
    let Some(page_no) = page
        .as_deref()
        .and_then(|p| p.parse::<i64>().ok())
        .filter(|p| (1..=count).contains(p))
    else {
        return miss(&state, &client);
    };
    if !pdf::available() {
        return failed(
            StatusCode::SERVICE_UNAVAILABLE,
            "The pages cannot be shown right now.",
        );
    }
    let Ok(_permit) = state.render_permits.acquire().await else {
        return failed(StatusCode::SERVICE_UNAVAILABLE, "Please try again.");
    };
    let ingest = state.ingest.clone();
    let rendered = tokio::task::spawn_blocking(move || render_jpeg(&ingest, &doc, page_no)).await;
    let jpeg = match rendered {
        Ok(Ok(j)) => j,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "share link page not rendered");
            return failed(
                StatusCode::UNPROCESSABLE_ENTITY,
                "This page cannot be shown.",
            );
        }
        Err(e) => return internal(ApiError::internal(e)),
    };
    let res = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CONTENT_LENGTH, jpeg.len())
        .body(Body::from(jpeg));
    match res {
        Ok(r) => guest_headers(r, FILE_CSP),
        Err(e) => internal(ApiError::internal(e)),
    }
}

/// Longest side of the nameplate photo a technician pass serves (pixels):
/// small print stays readable, the re-encoded file stays small.
pub const NAMEPLATE_MAX_SIDE: u32 = 2000;
/// JPEG quality of the served nameplate photo.
const NAMEPLATE_QUALITY: u8 = 85;

/// `GET /s/{secret}/nameplate`: the nameplate photo of a technician pass's
/// device, decoded and re-encoded on every request (no EXIF, no GPS
/// position, nothing cached). Any other link, or a device without a photo,
/// gets the 404.
pub async fn nameplate(
    State(state): State<AppState>,
    ClientIp(client): ClientIp,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let secret = path.ok().map(|Path(s)| s);
    let shared = match admit(&state, &client, secret.as_deref()).await {
        Ok(s) => s,
        Err(res) => return res,
    };
    let device = match (shared.link.is_technician(), shared.link.target()) {
        (true, Target::Device(d)) if shared.devices == [d] => d,
        _ => return miss(&state, &client),
    };
    let store_dir = state.config.store_dir();
    let photo = match db(&state, move |conn| super::nameplate_photo(conn, device)).await {
        Ok(p) => p,
        Err(e) => return internal(e),
    };
    let found = match photo {
        Some(p) => super::servable_photo(store_dir, p).await,
        None => None,
    };
    // No photo, or one too large to decode safely (checked by its header).
    let Some((_, file)) = found else {
        return miss(&state, &client);
    };
    let Ok(_permit) = state.photo_permits.acquire().await else {
        return failed(StatusCode::SERVICE_UNAVAILABLE, "Please try again.");
    };
    let encoded = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > super::GUEST_PHOTO_MAX_BYTES {
            return Err("the stored photo is too large".into());
        }
        manualhive_ingest::nameplate::reencode_photo(&bytes, NAMEPLATE_MAX_SIDE, NAMEPLATE_QUALITY)
            .map(|p| p.jpeg)
            .map_err(|e| e.to_string())
    })
    .await;
    let jpeg = match encoded {
        Ok(Ok(j)) => j,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "technician pass photo not shown");
            return failed(
                StatusCode::UNPROCESSABLE_ENTITY,
                "This photo cannot be shown.",
            );
        }
        Err(e) => return internal(ApiError::internal(e)),
    };
    let res = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CONTENT_LENGTH, jpeg.len())
        .body(Body::from(jpeg));
    match res {
        Ok(r) => guest_headers(r, FILE_CSP),
        Err(e) => internal(ApiError::internal(e)),
    }
}

/// Any method but GET and HEAD on a guest address: the same 404 as an
/// unknown link, with the guest headers (a 405 would tell that the
/// address exists).
pub async fn other_method() -> Response {
    not_found()
}

/// Renders page `page_no` of `doc` within [`PAGE_MAX_PX`] as a JPEG.
fn render_jpeg(
    ingest: &manualhive_ingest::Ingest,
    doc: &Document,
    page_no: i64,
) -> Result<Vec<u8>, String> {
    let index = usize::try_from(page_no - 1).map_err(|e| e.to_string())?;
    let source = ingest.source_pdf(doc).map_err(|e| e.to_string())?;
    let rgb = {
        let engine = pdf::engine().map_err(|e| e.to_string())?;
        let pdf = engine.open(&source).map_err(|e| e.to_string())?;
        if index >= pdf.page_count() {
            return Err(format!("page {page_no} does not exist"));
        }
        pdf.render(index, PAGE_MAX_PX.0, PAGE_MAX_PX.1)
            .map_err(|e| e.to_string())?
    };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, PAGE_QUALITY)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// `GET /s/{secret}/manual/{doc}/file`: the PDF, when the creator allowed
/// the download (else the 404).
pub async fn file(
    State(state): State<AppState>,
    ClientIp(client): ClientIp,
    method: Method,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let (secret, doc) = match path {
        Ok(Path((s, d))) => (Some(s), Some(d)),
        Err(_) => (None, None),
    };
    let shared = match admit(&state, &client, secret.as_deref()).await {
        Ok(s) => s,
        Err(res) => return res,
    };
    if !shared.link.allow_download {
        return miss(&state, &client);
    }
    let doc = match shared_manual(&state, &client, &shared, doc.as_deref()).await {
        Ok(d) => d,
        Err(res) => return res,
    };
    let ingest = state.ingest.clone();
    let d = doc.clone();
    let path = match tokio::task::spawn_blocking(move || ingest.source_pdf(&d)).await {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return internal(ApiError::internal(e)),
        Err(e) => return internal(ApiError::internal(e)),
    };
    let name = crate::api::documents::download_name(&doc, "pdf");
    let etag = format!("\"{}-guest\"", doc.sha256);
    let mut res = match crate::api::documents::send_file(
        &path,
        &etag,
        "application/pdf",
        &name,
        &headers,
        doc.id,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    if let Ok(v) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        name.replace(['"', '\\'], "")
    )) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    if method == Method::GET && !headers.contains_key(header::RANGE) && res.status().is_success() {
        log_view(&state, shared.link.id, "download", &headers).await;
    }
    guest_headers(res, FILE_CSP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_pages() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_766_000_000_000), "2025-12-17 19:33 UTC");
        assert_eq!(from_page(None), 1);
        assert_eq!(from_page(Some("from=21")), 21);
        assert_eq!(from_page(Some("x=1&from=-3")), 1);
        assert_eq!(from_page(Some("from=abc")), 1);
    }

    #[test]
    fn only_web_links_are_links() {
        assert_eq!(
            web_link("https://www.bosch-home.com/manual.pdf"),
            Some((
                "https://www.bosch-home.com/manual.pdf".into(),
                "bosch-home.com".into()
            ))
        );
        assert_eq!(web_link("javascript:alert(1)"), None);
        assert_eq!(web_link("data:text/html,x"), None);
        assert_eq!(web_link("not a url"), None);
    }

    #[test]
    fn the_style_sheet_is_allowed_by_hash() {
        let csp = page_csp();
        assert!(csp.contains(CSS_HASH.as_str()));
        assert!(!csp.contains("unsafe-inline"));
        assert!(!csp.contains("script-src"));
        assert!(csp.starts_with("default-src 'none'"));
    }
}
