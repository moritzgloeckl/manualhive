//! The PDF folder served read-only over WebDAV at `/dav`: mount it in a
//! file manager or point a sync or e-reader app at it.
//!
//! * Off by default; while off every request is 404, like an unknown page.
//! * **Who.** Only an API token of scope `webdav`, as the password of HTTP
//!   Basic (any user name: file managers know nothing else) or as Bearer.
//!   Never the session cookie and never the home network without a token,
//!   so there is nothing a web page could make a browser do here.
//! * **What.** The files of [`super::plan`] in the spaces of the token's
//!   owner. The tree is looked up in that plan, never on the disk, so a
//!   path can only name one of its files.
//! * **How.** Class 1 without writing: `OPTIONS`, `PROPFIND` (depth 0 and
//!   1), `GET` and `HEAD`; everything else is 405.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use icu_normalizer::ComposingNormalizerBorrowed;
use manualhive_core::intervals::civil_from_days;
use manualhive_db::api_tokens::Scope;

use super::{Entry, Plan};
use crate::AppState;
use crate::api::documents::send_file;
use crate::api::{ApiError, db};
use crate::ownership::Catalog;
use crate::ownership::names::{html, url_segment};

const ALLOW: &str = "OPTIONS, GET, HEAD, PROPFIND";
/// Largest PROPFIND body read.
const MAX_BODY: usize = 64 * 1024;
const REALM: &str = "Basic realm=\"Manual Hive\", charset=\"UTF-8\"";
const DAV: &str = "DAV:";

/// `/dav` and everything below it, every method.
pub async fn handle(State(state): State<AppState>, req: Request) -> Response {
    let mut res = match serve(state, req).await {
        Ok(res) => res,
        Err(e) => e,
    };
    let h = res.headers_mut();
    h.entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    res
}

fn text(status: StatusCode, msg: &'static str) -> Response {
    (status, msg).into_response()
}

fn internal(e: ApiError) -> Response {
    e.into_response()
}

/// The token in the `Authorization` header: a Bearer token or the password
/// of Basic.
fn token(headers: &HeaderMap) -> Option<String> {
    if let Some(t) = crate::auth::bearer_token(headers) {
        return Some(t.to_owned());
    }
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, pair) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let pair = base64::engine::general_purpose::STANDARD
        .decode(pair.trim())
        .ok()?;
    let pair = String::from_utf8(pair).ok()?;
    let (_, password) = pair.split_once(':')?;
    Some(password.trim().to_owned()).filter(|p| !p.is_empty())
}

fn unauthorized() -> Response {
    let mut res = text(
        StatusCode::UNAUTHORIZED,
        "Sign in with any user name and a WebDAV token from Manual Hive as the password.",
    );
    res.headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static(REALM));
    res
}

async fn serve(state: AppState, req: Request) -> Result<Response, Response> {
    let settings = db(&state, |conn| Ok(super::load(conn)?))
        .await
        .map_err(internal)?;
    if !settings.dav_enabled {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let (parts, body) = req.into_parts();
    let get = matches!(parts.method, Method::GET | Method::HEAD);
    if !get && !matches!(parts.method.as_str(), "PROPFIND" | "OPTIONS") {
        let mut res = text(StatusCode::METHOD_NOT_ALLOWED, "This folder is read-only.");
        res.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(ALLOW));
        return Err(res);
    }
    let secret = token(&parts.headers).ok_or_else(unauthorized)?;
    let found = crate::auth::lookup_token(&state, &secret)
        .await
        .map_err(internal)?
        .filter(|t| t.scope == Some(Scope::Webdav))
        .ok_or_else(unauthorized)?;
    crate::auth::record_token_use(&state, found.id)
        .await
        .map_err(internal)?;

    if parts.method == Method::OPTIONS {
        return Ok((
            [("dav", "1"), ("ms-author-via", "DAV"), ("allow", ALLOW)],
            StatusCode::OK,
        )
            .into_response());
    }
    let raw = parts.uri.path().strip_prefix("/dav").unwrap_or("");
    let Some(path) = decode_path(raw) else {
        return Err(text(StatusCode::NOT_FOUND, "There is no such file."));
    };
    let spaces = crate::spaces::load_async(&state, found.user.id, None)
        .await
        .map_err(internal)?;
    let data_dir = state.config.data_dir.clone();
    let plan = db(&state, move |conn| {
        let tx = conn.transaction()?;
        let mut catalog = Catalog::load(&tx)?;
        catalog.retain_spaces(&spaces.readable());
        Ok(super::plan(&catalog, &data_dir, settings.include_receipts))
    })
    .await
    .map_err(internal)?;
    let node = Tree { plan: &plan }
        .find(&path)
        .ok_or_else(|| text(StatusCode::NOT_FOUND, "There is no such file."))?;

    if get {
        let Node::File(path, entry) = node else {
            return Ok(text(
                StatusCode::OK,
                "This is a WebDAV folder. Open its address in a file manager or a WebDAV app.",
            ));
        };
        let name = path.rsplit('/').next().unwrap_or(path);
        let res = send_file(
            &entry.path,
            &etag(entry),
            &entry.mime,
            name,
            &parts.headers,
            entry.id,
        )
        .await
        .map_err(internal)?;
        if parts.method == Method::HEAD {
            let (head, _) = res.into_parts();
            return Ok(Response::from_parts(head, Body::empty()));
        }
        return Ok(res);
    }

    let depth = parts.headers.get("depth").map(HeaderValue::as_bytes);
    let children = match depth {
        Some(b"0") => false,
        Some(b"1") => true,
        // Missing means infinity, which RFC 4918 lets a server refuse.
        _ => {
            return Err(xml(
                StatusCode::FORBIDDEN,
                "<D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>".to_owned(),
            ));
        }
    };
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| text(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large."))?;
    let wanted = Wanted::parse(&body)
        .ok_or_else(|| text(StatusCode::BAD_REQUEST, "The request is not valid XML."))?;
    let trusted = crate::auth::peer_addr(&parts)
        .is_some_and(|p| crate::auth::is_trusted_proxy(p, &state.config.trusted_proxies));
    let prefix = crate::mcp::forwarded_prefix(&parts.headers, trusted);
    let mut out = String::from("<D:multistatus xmlns:D=\"DAV:\">");
    wanted.write(&mut out, &prefix, &node);
    if let (true, Node::Dir(dir)) = (children, &node) {
        for child in (Tree { plan: &plan }).children(dir) {
            wanted.write(&mut out, &prefix, &child);
        }
    }
    out.push_str("</D:multistatus>");
    Ok(xml(StatusCode::MULTI_STATUS, out))
}

fn xml(status: StatusCode, body: String) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{body}"),
    )
        .into_response()
}

fn etag(e: &Entry) -> String {
    format!("\"{}\"", e.sha256)
}

/// One decoded path segment, composed like the names in the plan (macOS
/// sends them decomposed); `None` for a broken escape or text that is not
/// UTF-8.
pub(super) fn decode_segment(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            b
        });
    }
    let s = String::from_utf8(out).ok()?;
    Some(
        ComposingNormalizerBorrowed::new_nfc()
            .normalize(&s)
            .into_owned(),
    )
}

/// The plan path of a request path (empty: the top folder).
fn decode_path(raw: &str) -> Option<String> {
    let segs: Option<Vec<String>> = raw
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| decode_segment(s).filter(|s| !s.contains('/')))
        .collect();
    Some(segs?.join("/"))
}

/// A folder (its path, empty for the top) or a file.
enum Node<'a> {
    Dir(String),
    File(&'a str, &'a Entry),
}

/// The folders implied by the plan's paths.
struct Tree<'a> {
    plan: &'a Plan,
}

impl<'a> Tree<'a> {
    fn find(&self, path: &str) -> Option<Node<'a>> {
        if path.is_empty() {
            return Some(Node::Dir(String::new()));
        }
        if let Some((path, entry)) = self.plan.get_key_value(path) {
            return Some(Node::File(path, entry));
        }
        let below = format!("{path}/");
        self.plan
            .range(below.clone()..)
            .next()
            .filter(|(p, _)| p.starts_with(&below))
            .map(|_| Node::Dir(path.to_owned()))
    }

    fn children(&self, dir: &str) -> Vec<Node<'a>> {
        let below = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut dirs = BTreeSet::new();
        let mut files = Vec::new();
        for (path, entry) in self
            .plan
            .range(below.clone()..)
            .take_while(|(p, _)| p.starts_with(&below))
        {
            match path[below.len()..].split_once('/') {
                Some((name, _)) => {
                    dirs.insert(format!("{below}{name}"));
                }
                None => files.push(Node::File(path, entry)),
            }
        }
        dirs.into_iter().map(Node::Dir).chain(files).collect()
    }
}

/// Most different properties one PROPFIND may name.
const MAX_PROPS: usize = 64;
/// Longest property name with its namespace, in bytes.
const MAX_PROP_NAME: usize = 256;

/// The properties a PROPFIND asks for.
enum Wanted {
    All,
    Names,
    /// `(namespace, name)`.
    These(Vec<(String, String)>),
}

impl Wanted {
    fn parse(body: &Bytes) -> Option<Wanted> {
        if body.iter().all(u8::is_ascii_whitespace) {
            return Some(Wanted::All);
        }
        let body = std::str::from_utf8(body).ok()?;
        let opts = roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 2000,
        };
        let doc =
            roxmltree::Document::parse_with_options(body.trim_start_matches('\u{feff}'), opts)
                .ok()?;
        let root = doc.root_element();
        if !root.has_tag_name((DAV, "propfind")) {
            return None;
        }
        let kind = root
            .children()
            .find(|n| n.is_element() && n.tag_name().namespace() == Some(DAV))?;
        match kind.tag_name().name() {
            "allprop" => Some(Wanted::All),
            "propname" => Some(Wanted::Names),
            // Unknown ones are repeated for every file: few and short.
            "prop" => {
                let list: std::collections::BTreeSet<(String, String)> = kind
                    .children()
                    .filter(roxmltree::Node::is_element)
                    .map(|n| {
                        (
                            n.tag_name().namespace().unwrap_or("").to_owned(),
                            n.tag_name().name().to_owned(),
                        )
                    })
                    .collect();
                let fits = list.len() <= MAX_PROPS
                    && list
                        .iter()
                        .all(|(ns, name)| ns.len() + name.len() <= MAX_PROP_NAME);
                fits.then(|| Wanted::These(list.into_iter().collect()))
            }
            _ => None,
        }
    }

    /// One `<D:response>`.
    fn write(&self, out: &mut String, prefix: &str, node: &Node<'_>) {
        let (path, dir) = match node {
            Node::Dir(p) => (p.as_str(), true),
            Node::File(p, _) => (*p, false),
        };
        let mut href = format!("{}/dav", html(prefix));
        for seg in path.split('/').filter(|s| !s.is_empty()) {
            href.push('/');
            href.push_str(&url_segment(seg));
        }
        if dir {
            href.push('/');
        }
        let props = properties(node);
        let _ = write!(out, "<D:response><D:href>{href}</D:href>");
        let mut found = String::new();
        let mut unknown = String::new();
        match self {
            Wanted::All => {
                for (name, value) in &props {
                    let _ = write!(found, "<D:{name}>{value}</D:{name}>");
                }
            }
            Wanted::Names => {
                for name in props.keys() {
                    let _ = write!(found, "<D:{name}/>");
                }
            }
            Wanted::These(list) => {
                for (ns, name) in list {
                    match props.get(name.as_str()).filter(|_| ns == DAV) {
                        Some(value) => {
                            let _ = write!(found, "<D:{name}>{value}</D:{name}>");
                        }
                        None if ns.is_empty() => {
                            let _ = write!(unknown, "<{name} xmlns=\"\"/>");
                        }
                        None => {
                            let _ = write!(unknown, "<X:{name} xmlns:X=\"{}\"/>", html(ns));
                        }
                    }
                }
            }
        }
        for (props, status) in [(found, "200 OK"), (unknown, "404 Not Found")] {
            // A response needs at least one propstat.
            if !props.is_empty()
                || (status == "200 OK" && matches!(self, Wanted::These(l) if l.is_empty()))
            {
                let _ = write!(
                    out,
                    "<D:propstat><D:prop>{props}</D:prop><D:status>HTTP/1.1 {status}</D:status></D:propstat>"
                );
            }
        }
        out.push_str("</D:response>");
    }
}

/// The live properties (values as XML).
fn properties(node: &Node<'_>) -> BTreeMap<&'static str, String> {
    let mut p = BTreeMap::new();
    let name = |path: &str| match path.rsplit('/').next() {
        None | Some("") => "Manual Hive".to_owned(),
        Some(n) => html(n),
    };
    match node {
        Node::Dir(path) => {
            p.insert("displayname", name(path));
            p.insert("resourcetype", "<D:collection/>".to_owned());
        }
        Node::File(path, e) => {
            p.insert("displayname", name(path));
            p.insert("resourcetype", String::new());
            p.insert("getcontentlength", e.size.to_string());
            p.insert("getcontenttype", html(&e.mime));
            p.insert("getetag", html(&etag(e)));
            p.insert("getlastmodified", http_date(e.added_at));
        }
    }
    p.insert("supportedlock", String::new());
    p
}

/// `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date(ms: i64) -> String {
    let secs = u64::try_from(ms / 1000).unwrap_or(0);
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(i64::try_from(days).unwrap_or(0));
    let day =
        ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][usize::try_from(days % 7).unwrap_or(0)];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][usize::try_from(m - 1).unwrap_or(0)];
    format!(
        "{day}, {d:02} {month} {y:04} {:02}:{:02}:{:02} GMT",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(http_date(784_111_777_000), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(http_date(951_782_400_000), "Tue, 29 Feb 2000 00:00:00 GMT");
    }

    #[test]
    fn a_propfind_cannot_blow_up_the_answer() {
        let parse = |inner: &str| {
            let body =
                format!("<D:propfind xmlns:D=\"DAV:\"><D:prop>{inner}</D:prop></D:propfind>");
            Wanted::parse(&Bytes::from(body))
        };
        let Some(Wanted::These(list)) = parse(&"<D:getetag/><x xmlns=\"urn:a\"/>".repeat(300))
        else {
            panic!("repeated properties are fine");
        };
        assert_eq!(list.len(), 2);
        assert!(parse(&format!("<x xmlns=\"{}\"/>", "'".repeat(50_000))).is_none());
        let many: String = (0..MAX_PROPS + 1).map(|i| format!("<D:p{i}/>")).collect();
        assert!(parse(&many).is_none());
    }

    #[test]
    fn paths_are_decoded_and_composed() {
        assert_eq!(
            decode_path("/K%C3%BCche/a%20b.pdf").unwrap(),
            "Küche/a b.pdf"
        );
        assert_eq!(decode_path("/Ku%CC%88che/").unwrap(), "Küche");
        assert_eq!(decode_path("").unwrap(), "");
        for bad in ["/a%2Fb", "/%", "/%zz", "/%+1", "/%ff"] {
            assert!(decode_path(bad).is_none(), "{bad}");
        }
    }
}
