//! HTTP hardening and request logging shared by every route.
//!
//! Security headers (every response):
//! - `X-Content-Type-Options: nosniff`;
//! - `Referrer-Policy: same-origin` — no URL (an ingress token path, a
//!   search query) leaks to other sites, while same-origin requests keep
//!   their referrer;
//! - `X-Frame-Options: SAMEORIGIN` and CSP `frame-ancestors 'self'` — the
//!   app may only be framed by a page of its own origin. Home Assistant
//!   Ingress embeds the app in an iframe on Home Assistant's origin, which is
//!   also the origin the browser sees for the app (`/api/hassio_ingress/…`),
//!   so ingress keeps working while other sites cannot frame it;
//! - `Content-Security-Policy`: [`app_csp`] for the web app (pages, scripts,
//!   workers), [`API_CSP`] for everything under `/api` and `/go` (JSON,
//!   files, redirects: nothing there needs to run or load anything).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::extract::Request;
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use tracing::Instrument;

/// CSP for API responses (JSON, stored files, sticker redirects).
pub const API_CSP: &str =
    "default-src 'none'; frame-ancestors 'self'; base-uri 'none'; form-action 'none'";

/// CSP for the web app. `script_hashes` are `'sha256-…'` sources of the
/// inline scripts of an HTML page (the SvelteKit bootstrap).
///
/// - scripts and workers only from the app's own origin (pdf.js worker,
///   service worker), plus `'wasm-unsafe-eval'` for pdf.js' JBIG2/JPEG 2000
///   decoders; no `eval`;
/// - `style-src 'unsafe-inline'`: Svelte and pdf.js set inline styles and
///   Svelte transitions insert `<style>` elements; styles cannot run code;
/// - images from the app plus `data:`/`blob:` (canvas exports, previews of
///   files picked for upload), fonts from the app plus `data:` (pdf.js);
/// - `connect-src 'self'`: the API and pdf.js' range requests, fonts, CMaps.
pub fn app_csp(script_hashes: &[String]) -> String {
    let mut script_src = String::from("'self' 'wasm-unsafe-eval'");
    for h in script_hashes {
        script_src.push(' ');
        script_src.push_str(h);
    }
    format!(
        "default-src 'self'; script-src {script_src}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; \
         worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'self'; \
         form-action 'self'; frame-ancestors 'self'"
    )
}

fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/") || path.starts_with("/go/")
}

/// Adds the security headers; a CSP or Referrer-Policy set by the handler
/// (an HTML page with its script hashes, a sandboxed snapshot with
/// `no-referrer`) is kept.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let api = is_api_path(req.uri().path());
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if !h.contains_key(header::REFERRER_POLICY) {
        h.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
    }
    h.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        let csp = if api {
            HeaderValue::from_static(API_CSP)
        } else {
            HeaderValue::from_str(&app_csp(&[])).expect("CSP is a valid header value")
        };
        h.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    res
}

/// Crates whose warnings are noise for us: html5ever warns once per
/// misnested element of a saved web page (hundreds of thousands of lines
/// for a sloppy page).
const QUIET_CRATES: &[&str] = &["html5ever", "markup5ever"];

/// The log filter directives: `RUST_LOG` when set (default `info`), with
/// the parser crates at `error` unless `RUST_LOG` names them itself.
pub fn log_filter(rust_log: Option<&str>) -> String {
    let base = rust_log
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("info");
    let mut out = base.to_owned();
    for c in QUIET_CRATES {
        if !base.contains(c) {
            out.push_str(&format!(",{c}=error"));
        }
    }
    out
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// The path as the request log shows it: a share link's secret
/// (`/s/<secret>/…`) and a one-time upload ticket (`/mcp/upload/<ticket>`)
/// are replaced by `<redacted>`, so the log never holds an address that
/// opens a link or takes a file.
pub fn loggable_path(path: &str) -> std::borrow::Cow<'_, str> {
    if path.starts_with("/mcp/upload/") {
        return std::borrow::Cow::Borrowed("/mcp/upload/<redacted>");
    }
    match path.strip_prefix("/s/") {
        Some(rest) if !rest.is_empty() => {
            let tail = rest.find('/').map_or("", |i| &rest[i..]);
            std::borrow::Cow::Owned(format!("/s/<redacted>{tail}"))
        }
        _ => std::borrow::Cow::Borrowed(path),
    }
}

/// Logs every request as one event with method, path (no query string: it
/// can hold search terms; a share link's secret redacted, [`loggable_path`]),
/// status and duration, inside a `request` span
/// with a per-process request id that handler logs inherit. API requests
/// and failures log at INFO (5xx at WARN), web assets at DEBUG.
pub async fn log_requests(req: Request, next: Next) -> Response {
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let method = req.method().clone();
    let path = loggable_path(req.uri().path()).into_owned();
    let span = tracing::info_span!("request", id, method = %method, path = %path);
    let started = Instant::now();
    let res = next.run(req).instrument(span.clone()).await;
    let status = res.status().as_u16();
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    span.in_scope(|| {
        if status >= 500 {
            tracing::warn!(status, ms, "request failed");
        } else if is_api_path(&path) {
            tracing::info!(status, ms, "request");
        } else {
            tracing::debug!(status, ms, "request");
        }
    });
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_policy_has_hashes_and_no_eval() {
        let csp = app_csp(&["'sha256-abc='".to_owned()]);
        assert!(csp.contains("script-src 'self' 'wasm-unsafe-eval' 'sha256-abc='"));
        assert!(!csp.contains("'unsafe-eval'"));
        assert!(csp.contains("frame-ancestors 'self'"));
        assert!(API_CSP.starts_with("default-src 'none'"));
        assert!(is_api_path("/api/health") && is_api_path("/go/ABC"));
        assert!(!is_api_path("/apiary") && !is_api_path("/view/1"));
    }

    #[test]
    fn share_link_secrets_never_reach_the_log() {
        let s = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_abcd";
        assert_eq!(loggable_path(&format!("/s/{s}")), "/s/<redacted>");
        assert_eq!(
            loggable_path(&format!("/s/{s}/manual/3/page/1")),
            "/s/<redacted>/manual/3/page/1"
        );
        assert_eq!(
            loggable_path(&format!("/s/{s}/nameplate")),
            "/s/<redacted>/nameplate"
        );
        assert_eq!(loggable_path("/s/"), "/s/");
        assert_eq!(
            loggable_path(&format!("/mcp/upload/{s}")),
            "/mcp/upload/<redacted>"
        );
        assert_eq!(loggable_path("/api/devices"), "/api/devices");
        assert_eq!(loggable_path("/search"), "/search");
    }
}

#[cfg(test)]
mod log_filter_tests {
    use super::log_filter;

    #[test]
    fn parser_warnings_are_quiet_unless_asked_for() {
        assert_eq!(log_filter(None), "info,html5ever=error,markup5ever=error");
        assert_eq!(
            log_filter(Some("debug")),
            "debug,html5ever=error,markup5ever=error"
        );
        assert_eq!(
            log_filter(Some("info,html5ever=warn")),
            "info,html5ever=warn,markup5ever=error"
        );
        for f in [log_filter(None), log_filter(Some("warn,tower_http=debug"))] {
            assert!(tracing_subscriber::EnvFilter::try_new(&f).is_ok(), "{f}");
        }
    }
}
