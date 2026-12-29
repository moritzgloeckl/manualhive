//! The SvelteKit SPA (`web/build`), embedded into the binary.
//!
//! `index.html` is a prerendered shell that references its assets with paths relative
//! to the document (`./_app/...`), so the app works under any path prefix (Home Assistant
//! Ingress). For client-side routes like `/view/abc` the same shell is returned with its
//! relative paths rewritten for the route depth (`../_app/...`).

use std::borrow::Cow;

use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/build"]
#[allow_missing = true]
struct WebBuild;

const INDEX: &str = "index.html";

/// Served when the binary was compiled without a web build (`web/build` missing).
pub const MISSING_UI_HTML: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Manual Hive</title></head>\n<body><h1>Manual Hive</h1><p>The web UI was not built into this binary. Run <code>npm ci &amp;&amp; npm run build</code> in <code>web/</code> and rebuild the server. The API is available under <code>api/</code>.</p></body></html>\n";

const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";
const CACHE_REVALIDATE: &str = "no-cache";

/// Whether the web UI was embedded at compile time.
pub fn ui_available() -> bool {
    WebBuild::get(INDEX).is_some()
}

/// Fallback handler for every non-API path.
pub async fn serve(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        let mut res = StatusCode::METHOD_NOT_ALLOWED.into_response();
        res.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return res;
    }

    let path = uri.path();
    let file = path.trim_start_matches('/');
    if !file.is_empty() && file != INDEX {
        if let Some(asset) = WebBuild::get(file) {
            let mime = mime_guess::from_path(file).first_or_octet_stream();
            let cache = if file.starts_with("_app/immutable/") {
                CACHE_IMMUTABLE
            } else {
                CACHE_REVALIDATE
            };
            return file_response(asset.data, mime.as_ref(), cache);
        }
        // A missing build artifact must not be answered with HTML.
        if is_build_file(file) {
            return StatusCode::NOT_FOUND.into_response();
        }
    }
    index_response(path)
}

/// Paths that only ever name build output (never a client route).
fn is_build_file(file: &str) -> bool {
    ["_app/", "pdfjs/", "icons/"]
        .iter()
        .any(|p| file.starts_with(p))
        || matches!(
            file,
            "sw.js" | "manifest.webmanifest" | "favicon.svg" | "robots.txt" | "200.html"
        )
}

fn index_response(path: &str) -> Response {
    let html = match WebBuild::get(INDEX) {
        Some(index) => {
            let text = String::from_utf8_lossy(&index.data).into_owned();
            rewrite_relative(&text, &relative_root(path))
        }
        None => MISSING_UI_HTML.to_owned(),
    };
    // The page's inline bootstrap script is allowed by its hash, computed
    // after the depth rewrite (which changes the script).
    let csp = crate::http::app_csp(&inline_script_hashes(&html));
    let mut res = file_response(
        Cow::Owned(html.into_bytes()),
        "text/html; charset=utf-8",
        CACHE_REVALIDATE,
    );
    if let Ok(v) = HeaderValue::from_str(&csp) {
        res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
    }
    res
}

/// CSP hash sources (`'sha256-…'`) of the inline `<script>` elements of
/// `html` (those without a `src` attribute).
pub fn inline_script_hashes(html: &str) -> Vec<String> {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        let after = &rest[start + "<script".len()..];
        let Some(tag_end) = after.find('>') else {
            break;
        };
        let attrs = &after[..tag_end];
        let body = &after[tag_end + 1..];
        let Some(close) = body.find("</script") else {
            break;
        };
        // `<scripts…` or similar is not a script element.
        let is_script = attrs.is_empty() || attrs.starts_with(char::is_whitespace);
        if is_script && !attrs.contains("src=") {
            let digest = Sha256::digest(&body.as_bytes()[..close]);
            out.push(format!(
                "'sha256-{}'",
                base64::engine::general_purpose::STANDARD.encode(digest)
            ));
        }
        rest = &body[close..];
    }
    out
}

fn file_response(data: Cow<'static, [u8]>, content_type: &str, cache: &'static str) -> Response {
    let mut res = Response::new(Body::from(data));
    let headers = res.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

/// Relative path from the directory of `path` back to the app root, e.g.
/// `/` → `./`, `/view` → `./`, `/view/abc` → `../`, `/a/b/c/` → `../../../`.
pub fn relative_root(path: &str) -> String {
    let depth = path.matches('/').count().saturating_sub(1);
    if depth == 0 {
        "./".to_owned()
    } else {
        "../".repeat(depth)
    }
}

/// Rewrites the document-relative references in the SvelteKit shell to `root`.
pub fn rewrite_relative(html: &str, root: &str) -> String {
    if root == "./" {
        return html.to_owned();
    }
    html.replace("\"./", &format!("\"{root}")).replace(
        "new URL(\".\", location)",
        &format!("new URL(\"{root}\", location)"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_root_by_depth() {
        assert_eq!(relative_root("/"), "./");
        assert_eq!(relative_root("/view"), "./");
        assert_eq!(relative_root("/view/"), "../");
        assert_eq!(relative_root("/view/abc"), "../");
        assert_eq!(relative_root("/some/client/route"), "../../");
        assert_eq!(relative_root("/a/b/c/"), "../../../");
    }

    #[test]
    fn hashes_inline_scripts_only() {
        let html = "<script src=\"./a.js\"></script><script>alert(1)</script>\
                    <script type=\"module\">x</script>";
        let hashes = inline_script_hashes(html);
        // sha256("alert(1)") and sha256("x"), base64.
        assert_eq!(
            hashes,
            vec![
                "'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='".to_owned(),
                "'sha256-LXEWQrcmsEQBYnyp+6wy9chTD7GQPMTbAiWHF5IaSIE='".to_owned(),
            ]
        );
        assert!(is_build_file("pdfjs/cmaps/x.bcmap") && is_build_file("sw.js"));
        assert!(!is_build_file("view/12") && !is_build_file(""));
    }

    #[test]
    fn rewrites_assets_and_base() {
        let html = r#"<link href="./_app/immutable/a.js" rel="modulepreload">
<script>base: new URL(".", location).pathname.slice(0, -1),
import("./_app/immutable/entry/start.js")</script>"#;
        let out = rewrite_relative(html, "../../");
        assert!(out.contains(r#"href="../../_app/immutable/a.js""#));
        assert!(out.contains(r#"new URL("../../", location)"#));
        assert!(out.contains(r#"import("../../_app/immutable/entry/start.js")"#));
        assert!(!out.contains("\"./"));
        assert_eq!(rewrite_relative(html, "./"), html);
    }
}
