//! The manual finder chain: proposes official download links for a
//! scanned product code or a brand and model. No AI; the user always
//! confirms, and the download itself is a normal URL import
//! ([`crate::api::import`]) with its SSRF rules, recording which backend
//! found it.
//!
//! Backends, in the order their results are shown:
//! 1. **GS1 Digital Link**: the scanned Digital Link (its own host, the URL
//!    import address rules) or, for a bare GTIN, the configured resolver
//!    (admin-configured, may be on the LAN), asked once for its linkset
//!    (`Accept: application/linkset+json`, `?linkType=linkset`):
//!    `gs1:instructions` → `gs1:quickStartGuide` → `gs1:pip`.
//! 2. **Brand adapters**: admin-defined URL templates (brand + model → a
//!    PDF); exactly one request per adapter, reading only the first bytes
//!    to see that a PDF answers. Nothing in a page is followed (HTTP
//!    redirects are).
//! 3. **Manual Beagle** (optional, admin-configured server, may be on the
//!    LAN): one search request, `GET {base}/api/search?brand=&model=`.
//! 4. **EPREL** (optional, the household's own API key, sent as
//!    `x-api-key` and never logged, returned or followed through a
//!    redirect): the product groups are searched by model identifier one
//!    after another until one has the model; its product information sheet
//!    is offered.
//!
//! Every request needs the `finder` outbound switch and is written to the
//! outbound ledger under that feature.

use std::time::Duration;

use manualhive_core::gs1::{self, Gs1Code, LinkKind};
use manualhive_core::{DocType, LinkType, normalize_brand, normalize_model};
use manualhive_db::Database;
use manualhive_db::finder::{Adapter, FinderSettings};
use manualhive_db::outbound;
use reqwest::Url;
use serde::Serialize;
use serde_json::Value;

use crate::fetch::{self, AddrCheck, FetchError, Ledger, Policy, Request};

/// Time for one finder request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Time for one backend (EPREL may ask several product groups).
pub const SOURCE_TIMEOUT: Duration = Duration::from_secs(40);
/// Largest JSON answer read (linkset, Manual Beagle, EPREL).
pub const MAX_JSON_BYTES: u64 = 1024 * 1024;
/// Bytes of a file read to see that it is a PDF.
pub const PROBE_BYTES: u64 = 8 * 1024;
/// Most candidates one backend contributes.
pub const MAX_PER_SOURCE: usize = 20;
/// Most brand adapters asked per search.
pub const MAX_ADAPTER_REQUESTS: usize = 10;

/// EPREL product groups searched, in order (household appliances first).
pub const EPREL_GROUPS: &[&str] = &[
    "dishwashers2019",
    "washingmachines2019",
    "washerdriers2019",
    "refrigeratingappliances2019",
    "tumbledriers",
    "ovens",
    "rangehoods",
    "electronicdisplays",
];

/// A finder backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Gs1,
    Manufacturer,
    ManualBeagle,
    Eprel,
}

impl Source {
    pub const ALL: [Source; 4] = [
        Source::Gs1,
        Source::Manufacturer,
        Source::ManualBeagle,
        Source::Eprel,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Source::Gs1 => "gs1",
            Source::Manufacturer => "manufacturer",
            Source::ManualBeagle => "manual_beagle",
            Source::Eprel => "eprel",
        }
    }

    pub fn parse(s: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|x| x.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Source::Gs1 => "GS1 Digital Link",
            Source::Manufacturer => "Manufacturer link",
            Source::ManualBeagle => "Manual Beagle",
            Source::Eprel => "EPREL (EU energy label database)",
        }
    }
}

/// A proposed download.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub source: Source,
    /// Where exactly it came from ("GS1 resolver id.gs1.org", the adapter's
    /// label, …).
    pub source_detail: String,
    pub title: String,
    pub url: String,
    /// The GS1 link type (`gs1:instructions`, …) for GS1 results.
    pub link_kind: Option<String>,
    pub content_type: Option<String>,
    /// Bytes, when the server said.
    pub size: Option<u64>,
    pub languages: Vec<String>,
    /// Published by the manufacturer (the configured GS1 resolver, a brand
    /// adapter, an EPREL supplier sheet, a Manual Beagle brand adapter)
    /// rather than a third party. A link from a scanned QR code's own host
    /// is not: it is a brand-provided link nobody vouched for.
    pub official: bool,
    /// Only a web page offers this file (Manual Beagle `link_only`): it is
    /// never downloaded; the user opens `page_url` instead.
    pub link_only: bool,
    /// The page the file was found on, when known.
    pub page_url: Option<String>,
    pub link_type: LinkType,
    pub doc_type: DocType,
}

/// How one backend did.
#[derive(Debug, Clone, Serialize)]
pub struct SourceReport {
    pub source: Source,
    /// `ok` (found something), `empty` (asked, nothing found), `error`,
    /// `skipped` (not set up or nothing to ask).
    pub status: &'static str,
    pub message: Option<String>,
    pub found: usize,
}

/// What to look for.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Text of a scanned QR code or barcode.
    pub code: Option<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
}

/// Everything a search needs (read from the database by the caller).
#[derive(Clone)]
pub struct Context {
    pub db: Database,
    pub user_id: Option<i64>,
    pub settings: FinderSettings,
    /// URL import setting: user-supplied hosts (scanned links, brand
    /// adapters) may be private addresses.
    pub allow_private: bool,
    /// Household languages (ISO 639-1), for EPREL sheets.
    pub languages: Vec<String>,
    pub allow_aggregators: bool,
    pub eprel_key: Option<String>,
    pub beagle_token: Option<String>,
    pub check: AddrCheck,
    pub timeout: Duration,
}

impl Context {
    fn ledger(&self) -> Ledger {
        Ledger {
            db: self.db.clone(),
            feature: outbound::FINDER,
            user_id: self.user_id,
        }
    }

    /// The URL import address rules. Admin-configured servers are
    /// passed to [`fetch::read`] as a trusted origin instead, so only hops
    /// on exactly that origin may reach the home network.
    fn policy(&self) -> Policy {
        Policy {
            allow_private: self.allow_private,
            allow_aggregators: self.allow_aggregators,
            max_bytes: MAX_JSON_BYTES,
            total_timeout: self.timeout,
        }
    }
}

/// The search result.
#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub candidates: Vec<Candidate>,
    pub sources: Vec<SourceReport>,
    /// The product code read from `code`, if any.
    pub gs1: Option<Gs1Code>,
    /// Why `code` could not be read (it was still searched as nothing).
    pub code_error: Option<String>,
}

fn report(source: Source, found: usize) -> SourceReport {
    SourceReport {
        source,
        status: if found > 0 { "ok" } else { "empty" },
        message: None,
        found,
    }
}

fn skipped(source: Source, why: &str) -> SourceReport {
    SourceReport {
        source,
        status: "skipped",
        message: Some(why.to_owned()),
        found: 0,
    }
}

fn failed(source: Source, why: String) -> SourceReport {
    SourceReport {
        source,
        status: "error",
        message: Some(why),
        found: 0,
    }
}

type Outcome = (Vec<Candidate>, SourceReport);

/// Runs every backend (concurrently) and returns their candidates in chain
/// order.
pub async fn search(ctx: &Context, q: &Query) -> Found {
    let brand = q.brand.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let model = q.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let (gs1, code_error) = match q.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => (None, None),
        Some(text) => match gs1::parse(text) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e.to_string())),
        },
    };
    let (a, b, c, d) = futures_util::future::join4(
        bounded(
            Source::Gs1,
            gs1_source(ctx, gs1.as_ref(), code_error.is_some()),
        ),
        bounded(Source::Manufacturer, adapters(ctx, brand, model)),
        bounded(Source::ManualBeagle, beagle(ctx, brand, model)),
        bounded(Source::Eprel, eprel(ctx, brand, model)),
    )
    .await;
    let mut candidates = Vec::new();
    let mut sources = Vec::new();
    for (mut c, r) in [a, b, c, d] {
        c.truncate(MAX_PER_SOURCE);
        candidates.extend(c);
        sources.push(r);
    }
    // Each URL once (the first, most trusted backend keeps it).
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|c| seen.insert(c.url.clone()));
    Found {
        candidates,
        sources,
        gs1,
        code_error,
    }
}

/// A backend bounded by [`SOURCE_TIMEOUT`].
async fn bounded(src: Source, fut: impl std::future::Future<Output = Outcome>) -> Outcome {
    match tokio::time::timeout(SOURCE_TIMEOUT, fut).await {
        Ok(o) => o,
        Err(_) => (
            Vec::new(),
            failed(
                src,
                format!("no answer within {} s", SOURCE_TIMEOUT.as_secs()),
            ),
        ),
    }
}

/// An error text for the user, without the URL's query or a secret.
fn describe(e: &FetchError, url: &Url, secret: Option<&str>) -> String {
    crate::notify::send::scrub(&e.to_string(), secret, Some(url))
}

/// One JSON request (see [`get_json`]).
struct JsonCall<'a> {
    accept: &'static str,
    headers: Vec<(&'static str, String)>,
    /// A JSON body: the request is a POST.
    body: Option<Value>,
    /// An admin-configured server whose origin may be in the home network.
    trusted: Option<&'a Url>,
    secret: Option<&'a str>,
}

/// Reads one JSON answer.
async fn get_json(ctx: &Context, url: Url, call: JsonCall<'_>) -> Result<(Value, Url), String> {
    let secret = call.secret;
    let mut req = Request::new(call.accept, MAX_JSON_BYTES, true);
    req.check = ctx.check;
    req.headers = call.headers;
    req.body = call.body.map(|b| {
        (
            "application/json",
            serde_json::to_vec(&b).unwrap_or_default(),
        )
    });
    req.trusted = call.trusted.map(Url::origin).filter(url::Origin::is_tuple);
    let shown = url.clone();
    let read = fetch::read(&ctx.ledger(), &ctx.policy(), url, &req)
        .await
        .map_err(|e| describe(&e, &shown, secret))?;
    let value: Value = serde_json::from_slice(&read.body)
        .map_err(|_| "the answer is not valid JSON".to_owned())?;
    Ok((value, read.final_url))
}

// --------------------------------------------------------------- GS1 --

async fn gs1_source(ctx: &Context, code: Option<&Gs1Code>, unreadable: bool) -> Outcome {
    let Some(code) = code else {
        let why = if unreadable {
            "the scanned code is not a GS1 product code"
        } else {
            "no code scanned"
        };
        return (Vec::new(), skipped(Source::Gs1, why));
    };
    let resolver = match Url::parse(&ctx.settings.gs1_resolver) {
        Ok(u) => u,
        Err(_) => {
            return (
                Vec::new(),
                failed(Source::Gs1, "the GS1 resolver address is invalid".into()),
            );
        }
    };
    let url = match code.linkset_url(&resolver) {
        Ok(u) => u,
        Err(e) => return (Vec::new(), failed(Source::Gs1, e.to_string())),
    };
    // A scanned link goes to its own host (user-supplied: URL import
    // address rules); a bare number to the admin's resolver, whose origin
    // may be in the home network. Only the resolver's links count as
    // official: a QR code's own host is a brand-provided link.
    let from_resolver = code.uri.is_none() || url.origin() == resolver.origin();
    if code.uri.is_some()
        && let Err(e) = fetch::parse_url(url.as_str(), ctx.allow_aggregators)
    {
        return (Vec::new(), failed(Source::Gs1, e.to_string()));
    }
    let host = url.host_str().unwrap_or("").to_owned();
    let detail = if from_resolver {
        format!("GS1 resolver {host}")
    } else {
        format!("Brand-provided link from {host}")
    };
    let call = JsonCall {
        accept: "application/linkset+json, application/json;q=0.9",
        headers: Vec::new(),
        body: None,
        trusted: code.uri.is_none().then_some(&resolver),
        secret: None,
    };
    let (doc, final_url) = match get_json(ctx, url, call).await {
        Ok(v) => v,
        Err(e) => return (Vec::new(), failed(Source::Gs1, e)),
    };
    // A resolver that redirected elsewhere vouches for nothing: its links
    // count as official only when the linkset came from its own origin.
    let redirected_away = from_resolver && final_url.origin() != resolver.origin();
    let from_resolver = from_resolver && !redirected_away;
    let detail = if !redirected_away {
        detail
    } else {
        format!(
            "Link from {} (redirected by the GS1 resolver {host})",
            final_url.host_str().unwrap_or("")
        )
    };
    let links = match gs1::linkset_links(&doc, &final_url) {
        Ok(l) => l,
        Err(e) => {
            return (
                Vec::new(),
                failed(Source::Gs1, format!("the resolver's {e}")),
            );
        }
    };
    let found: Vec<Candidate> = links
        .into_iter()
        .map(|l| {
            let (link_type, doc_type, fallback) = match l.kind {
                LinkKind::Instructions => (LinkType::Manual, DocType::Manual, "Instructions"),
                LinkKind::QuickStartGuide => (
                    LinkType::QuickStart,
                    DocType::QuickGuide,
                    "Quick start guide",
                ),
                LinkKind::Pip => (LinkType::Other, DocType::Other, "Product information page"),
            };
            Candidate {
                source: Source::Gs1,
                source_detail: detail.clone(),
                title: l.title.unwrap_or_else(|| fallback.to_owned()),
                url: l.href,
                link_kind: Some(l.kind.as_str().to_owned()),
                content_type: l.content_type,
                size: None,
                languages: l.languages,
                official: from_resolver,
                link_only: false,
                page_url: None,
                link_type,
                doc_type,
            }
        })
        .collect();
    let r = report(Source::Gs1, found.len());
    (found, r)
}

// ---------------------------------------------------- brand adapters --

/// Fills an adapter's URL template; `None` without a model placeholder or
/// when the result is not an http(s) URL without credentials.
pub fn adapter_url(template: &str, brand: Option<&str>, model: &str) -> Option<Url> {
    if !["{model}", "{model_key}", "{model_lower}", "{model_base}"]
        .iter()
        .any(|p| template.contains(p))
    {
        return None;
    }
    let enc = |s: &str| -> String {
        let mut out = String::new();
        for b in s.trim().bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    let key = normalize_model(model);
    let base = model.split('/').next().unwrap_or(model);
    let filled = template
        .replace("{model_key}", &enc(&key))
        .replace("{model_lower}", &enc(&key.to_lowercase()))
        .replace("{model_base}", &enc(base))
        .replace("{model}", &enc(model))
        .replace("{brand}", &enc(brand.unwrap_or("")));
    let url = Url::parse(&filled).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|h| !h.is_empty()))
    .then_some(url)
}

/// Checks an adapter as an admin enters it.
pub fn validate_adapter(a: &Adapter) -> Result<(), String> {
    if a.label.trim().is_empty() || a.label.chars().count() > 100 {
        return Err("an adapter needs a name of at most 100 characters".into());
    }
    if a.url.len() > 2000 {
        return Err("the adapter address is too long".into());
    }
    if a.brands.len() > 20
        || a.brands
            .iter()
            .any(|b| b.trim().is_empty() || b.len() > 100)
    {
        return Err("an adapter lists at most 20 brand names".into());
    }
    adapter_url(&a.url, Some("Brand"), "AB 123/45")
        .map(|_| ())
        .ok_or_else(|| {
            format!(
                "{:?} must be an http(s) address with {{model}}, {{model_key}}, {{model_lower}} \
                 or {{model_base}} in it",
                a.label
            )
        })
}

fn adapter_matches(a: &Adapter, brand: Option<&str>) -> bool {
    if !a.enabled {
        return false;
    }
    if a.brands.is_empty() {
        return true;
    }
    let Some(b) = brand.map(normalize_brand) else {
        return false;
    };
    a.brands.iter().any(|x| normalize_brand(x) == b)
}

async fn adapters(ctx: &Context, brand: Option<&str>, model: Option<&str>) -> Outcome {
    let Some(model) = model else {
        return (Vec::new(), skipped(Source::Manufacturer, "no model given"));
    };
    let matching: Vec<&Adapter> = ctx
        .settings
        .adapters
        .iter()
        .filter(|a| adapter_matches(a, brand))
        .take(MAX_ADAPTER_REQUESTS)
        .collect();
    if matching.is_empty() {
        return (
            Vec::new(),
            skipped(Source::Manufacturer, "no brand adapter for this brand"),
        );
    }
    let probes = matching.iter().map(|a| probe(ctx, a, brand, model));
    let results = futures_util::future::join_all(probes).await;
    let mut found = Vec::new();
    let mut errors = Vec::new();
    for r in results {
        match r {
            Ok(Some(c)) => found.push(c),
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    let mut r = report(Source::Manufacturer, found.len());
    if found.is_empty() && !errors.is_empty() {
        r = failed(Source::Manufacturer, errors.join("; "));
    }
    (found, r)
}

/// One adapter request: a PDF answers → a candidate.
async fn probe(
    ctx: &Context,
    a: &Adapter,
    brand: Option<&str>,
    model: &str,
) -> Result<Option<Candidate>, String> {
    let Some(url) = adapter_url(&a.url, brand, model) else {
        return Err(format!("{}: invalid address", a.label));
    };
    fetch::parse_url(url.as_str(), ctx.allow_aggregators)
        .map_err(|e| format!("{}: {e}", a.label))?;
    let mut req = Request::new("application/pdf, */*;q=0.5", PROBE_BYTES, false);
    req.check = ctx.check;
    let shown = url.clone();
    let read = match fetch::read(&ctx.ledger(), &ctx.policy(), url, &req).await {
        Ok(r) => r,
        // "Not found" is the normal answer for a model the portal lacks.
        Err(FetchError::Upstream(m)) if m.contains(" 404") || m.contains(" 410") => {
            return Ok(None);
        }
        Err(e) => return Err(format!("{}: {}", a.label, describe(&e, &shown, None))),
    };
    if !read.body.starts_with(b"%PDF-") {
        return Ok(None);
    }
    Ok(Some(Candidate {
        source: Source::Manufacturer,
        source_detail: a.label.clone(),
        title: format!(
            "{} {model} manual",
            brand.map(str::trim).unwrap_or("").trim()
        )
        .trim()
        .to_owned(),
        url: read.final_url.to_string(),
        link_kind: None,
        content_type: Some("application/pdf".into()),
        size: read.declared_size,
        languages: Vec::new(),
        official: true,
        link_only: false,
        page_url: None,
        link_type: LinkType::Manual,
        doc_type: DocType::Manual,
    }))
}

// ----------------------------------------------------- Manual Beagle --

fn first_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Document type of a Manual Beagle candidate `kind`.
fn beagle_kind(kind: Option<&str>) -> (LinkType, DocType) {
    match kind.unwrap_or("") {
        "owners_manual" | "maintenance_guide" | "navigation_manual" => {
            (LinkType::Manual, DocType::Manual)
        }
        "install_guide" => (LinkType::Manual, DocType::Installation),
        "quick_start" => (LinkType::QuickStart, DocType::QuickGuide),
        "parts_list" => (LinkType::RepairInfo, DocType::PartsDiagram),
        "service_manual" => (LinkType::RepairInfo, DocType::ServiceManual),
        "spec_sheet" | "energy_guide" => (LinkType::Other, DocType::SpecSheet),
        "warranty" => (LinkType::Other, DocType::Warranty),
        _ => (LinkType::Other, DocType::Other),
    }
}

/// An http(s) URL relative to `base`, if `href` is one.
fn web_url(base: &Url, href: Option<&str>) -> Option<Url> {
    let url = base.join(href?).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// Maps a Manual Beagle `POST /api/find` answer to candidates. The answer
/// is `{query, candidates: [...], adapters, searched, search_error,
/// in_library}`; per candidate `url`, `title`, `kind`, `language`,
/// `source` (`adapter:<brand>` for a brand adapter, which counts as
/// official), `page_url`, `link_only`, `size_bytes`, `score`. A
/// `link_only` candidate is never downloaded: it carries the page to open.
pub fn beagle_candidates(doc: &Value, base: &Url) -> Result<Vec<Candidate>, String> {
    let items = doc
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or("the answer has no candidates list")?;
    let host = base.host_str().unwrap_or("").to_owned();
    let mut ranked: Vec<(f64, Candidate)> = Vec::new();
    for it in items {
        let link_only = it
            .get("link_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let page_url = web_url(base, first_str(it, &["page_url"]));
        let Some(url) = web_url(base, first_str(it, &["url"])) else {
            continue;
        };
        if link_only && page_url.is_none() {
            continue;
        }
        let source = first_str(it, &["source"]).unwrap_or("");
        let (link_type, doc_type) = beagle_kind(first_str(it, &["kind"]));
        let score = it.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        let detail = if source.is_empty() {
            format!("Manual Beagle {host}")
        } else {
            format!(
                "Manual Beagle {host} ({})",
                source.chars().take(60).collect::<String>()
            )
        };
        ranked.push((
            score,
            Candidate {
                source: Source::ManualBeagle,
                source_detail: detail,
                title: first_str(it, &["title"])
                    .unwrap_or("Manual")
                    .chars()
                    .take(300)
                    .collect(),
                url: url.to_string(),
                link_kind: first_str(it, &["kind"]).map(|k| k.chars().take(40).collect()),
                content_type: None,
                size: it.get("size_bytes").and_then(Value::as_u64),
                languages: first_str(it, &["language"])
                    .map(|l| vec![l.chars().take(20).collect()])
                    .unwrap_or_default(),
                official: source.starts_with("adapter:"),
                link_only,
                page_url: page_url.map(|u| u.to_string()),
                link_type,
                doc_type,
            },
        ));
    }
    // Best score first; downloadable files before link-only pages.
    ranked.sort_by(|a, b| {
        a.1.link_only
            .cmp(&b.1.link_only)
            .then(b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    Ok(ranked
        .into_iter()
        .map(|(_, c)| c)
        .take(MAX_PER_SOURCE)
        .collect())
}

/// The Manual Beagle finder URL (`POST {base}/api/find`) for a base address.
pub fn beagle_url(base: &str) -> Option<Url> {
    let mut url = Url::parse(base.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let path = format!("{}/api/find", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

async fn beagle(ctx: &Context, brand: Option<&str>, model: Option<&str>) -> Outcome {
    let Some(base) = ctx.settings.manual_beagle_url.as_deref() else {
        return (Vec::new(), skipped(Source::ManualBeagle, "not set up"));
    };
    let Some(model) = model else {
        return (Vec::new(), skipped(Source::ManualBeagle, "no model given"));
    };
    let (Some(url), Ok(origin)) = (beagle_url(base), Url::parse(base.trim())) else {
        return (
            Vec::new(),
            failed(
                Source::ManualBeagle,
                "the Manual Beagle address is invalid".into(),
            ),
        );
    };
    let token = ctx.beagle_token.as_deref();
    let headers = token
        .map(|t| vec![("Authorization", format!("Bearer {t}"))])
        .unwrap_or_default();
    let mut body = serde_json::json!({ "model": model, "search": "auto" });
    if let Some(b) = brand {
        body["brand"] = Value::String(b.to_owned());
    }
    let call = JsonCall {
        accept: "application/json",
        headers,
        body: Some(body),
        trusted: Some(&origin),
        secret: token,
    };
    let (doc, final_url) = match get_json(ctx, url, call).await {
        Ok(v) => v,
        Err(e) => return (Vec::new(), failed(Source::ManualBeagle, e)),
    };
    match beagle_candidates(&doc, &final_url) {
        Ok(found) => {
            let r = report(Source::ManualBeagle, found.len());
            (found, r)
        }
        Err(e) => (Vec::new(), failed(Source::ManualBeagle, e)),
    }
}

// ------------------------------------------------------------- EPREL --

/// Maps an EPREL product search answer (`{"hits": [...]}` or an array) to
/// candidates for `model` (same model after `normalize_model`; same brand
/// when both are known): the product information sheet of each.
pub fn eprel_candidates(
    doc: &Value,
    base: &Url,
    group: &str,
    brand: Option<&str>,
    model: &str,
    languages: &[String],
) -> Result<Vec<Candidate>, String> {
    let langs = eprel_languages(languages);
    let hits = match doc {
        Value::Array(a) => a,
        Value::Object(o) => o
            .get("hits")
            .and_then(Value::as_array)
            .ok_or("the answer has no hits list")?,
        _ => return Err("the answer has no hits list".into()),
    };
    let want = normalize_model(model);
    let want_brand = brand.map(normalize_brand);
    let mut out = Vec::new();
    for h in hits {
        let reg = match h.get("eprelRegistrationNumber") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) if s.chars().all(|c| c.is_ascii_digit()) && !s.is_empty() => {
                s.clone()
            }
            _ => continue,
        };
        let Some(m) = first_str(h, &["modelIdentifier"]) else {
            continue;
        };
        if normalize_model(m) != want {
            continue;
        }
        let supplier = first_str(h, &["supplierOrTrademark", "trademark"]);
        if let (Some(w), Some(s)) = (&want_brand, supplier)
            && normalize_brand(s) != *w
        {
            continue;
        }
        let group = first_str(h, &["productGroup"]).unwrap_or(group);
        if !group.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        for lang in &langs {
            // UNVERIFIED: the fiche path below follows EPREL's public
            // web app; the API documentation does not describe it. Other
            // clients use `/api/product/{reg}/fiches?language=XX` or the
            // static `/fiches/{group}/Fiche_{reg}_{LANG}.pdf`.
            let mut url = base.clone();
            let path = format!(
                "{}/products/{group}/{reg}/fiches",
                base.path().trim_end_matches('/')
            );
            url.set_path(&path);
            url.set_query(Some(&format!("noRedirect=false&language={lang}")));
            out.push(Candidate {
                source: Source::Eprel,
                source_detail: format!("EPREL registration {reg}"),
                title: format!(
                    "Product information sheet {}{m} ({lang})",
                    supplier.map(|s| format!("{s} ")).unwrap_or_default()
                ),
                url: url.to_string(),
                link_kind: None,
                content_type: Some("application/pdf".into()),
                size: None,
                languages: vec![lang.to_lowercase()],
                official: true,
                link_only: false,
                page_url: None,
                link_type: LinkType::Other,
                doc_type: DocType::SpecSheet,
            });
        }
    }
    Ok(out)
}

/// The 24 official EU languages EPREL publishes sheets in.
const EU_LANGUAGES: &[&str] = &[
    "BG", "CS", "DA", "DE", "EL", "EN", "ES", "ET", "FI", "FR", "GA", "HR", "HU", "IT", "LT", "LV",
    "MT", "NL", "PL", "PT", "RO", "SK", "SL", "SV",
];

/// EPREL language codes (upper case) for the household languages, in their
/// order; English when none of them is an EU language.
pub fn eprel_languages(household: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in household {
        let code = l
            .trim()
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_uppercase();
        if EU_LANGUAGES.contains(&code.as_str()) && !out.contains(&code) {
            out.push(code);
        }
    }
    if out.is_empty() {
        out.push("EN".into());
    }
    out.truncate(3);
    out
}

async fn eprel(ctx: &Context, brand: Option<&str>, model: Option<&str>) -> Outcome {
    let Some(key) = ctx.eprel_key.as_deref() else {
        return (
            Vec::new(),
            skipped(Source::Eprel, "no EPREL API key set up"),
        );
    };
    let Some(model) = model else {
        return (Vec::new(), skipped(Source::Eprel, "no model given"));
    };
    let Ok(base) = Url::parse(ctx.settings.eprel_url.trim()) else {
        return (
            Vec::new(),
            failed(Source::Eprel, "the EPREL address is invalid".into()),
        );
    };
    for group in EPREL_GROUPS {
        let mut url = base.clone();
        let path = format!("{}/products/{group}", base.path().trim_end_matches('/'));
        url.set_path(&path);
        url.query_pairs_mut()
            .clear()
            .append_pair("_page", "1")
            .append_pair("_limit", "10")
            .append_pair("modelIdentifier", model);
        let call = JsonCall {
            accept: "application/json",
            headers: vec![("x-api-key", key.to_owned())],
            body: None,
            trusted: Some(&base),
            secret: Some(key),
        };
        let (doc, _) = match get_json(ctx, url, call).await {
            Ok(v) => v,
            Err(e) => {
                let e = if e.contains(" 401") || e.contains(" 403") {
                    "EPREL refused the API key".to_owned()
                } else {
                    e
                };
                return (Vec::new(), failed(Source::Eprel, e));
            }
        };
        match eprel_candidates(&doc, &base, group, brand, model, &ctx.languages) {
            Ok(found) if !found.is_empty() => {
                let r = report(Source::Eprel, found.len());
                return (found, r);
            }
            Ok(_) => {}
            Err(e) => return (Vec::new(), failed(Source::Eprel, e)),
        }
    }
    (Vec::new(), report(Source::Eprel, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn adapter_templates() {
        let u = adapter_url(
            "https://docs.example/{brand}/{model_key}/{model_lower}/{model_base}.pdf?m={model}",
            Some("Acme Co"),
            "KB 4310/02",
        )
        .unwrap();
        assert_eq!(
            u.as_str(),
            "https://docs.example/Acme%20Co/KB4310/kb4310/KB%204310.pdf?m=KB%204310%2F02"
        );
        assert!(adapter_url("https://docs.example/{brand}.pdf", None, "X1").is_none());
        assert!(adapter_url("ftp://docs.example/{model}", None, "X1").is_none());
        assert!(adapter_url("https://u:p@docs.example/{model}", None, "X1").is_none());
        assert!(adapter_url("{model}", None, "X1").is_none());
        let ok = Adapter {
            label: "Portal".into(),
            brands: vec!["Acme".into()],
            url: "https://docs.example/{model_key}.pdf".into(),
            enabled: true,
        };
        assert!(validate_adapter(&ok).is_ok());
        assert!(adapter_matches(&ok, Some("ACME")));
        assert!(!adapter_matches(&ok, Some("Other")));
        assert!(!adapter_matches(&ok, None));
        let every = Adapter {
            brands: vec![],
            ..ok.clone()
        };
        assert!(adapter_matches(&every, None));
        let off = Adapter {
            enabled: false,
            ..ok.clone()
        };
        assert!(!adapter_matches(&off, Some("Acme")));
        assert!(
            validate_adapter(&Adapter {
                url: "https://docs.example/x.pdf".into(),
                ..ok.clone()
            })
            .is_err()
        );
        assert!(
            validate_adapter(&Adapter {
                label: " ".into(),
                ..ok
            })
            .is_err()
        );
    }

    #[test]
    fn beagle_answers() {
        let base = Url::parse("http://beagle.lan:8765/api/find").unwrap();
        let doc = json!({"query": {"brand": "Bosch", "model": "SMV4HCX48E"},
            "candidates": [
            {"url": "https://www.example/page", "title": "Support page", "kind": "owners_manual",
             "source": "web", "page_url": "https://www.example/page", "link_only": true,
             "score": 0.99},
            {"url": "https://cdn.example/2.pdf", "title": "Other", "kind": "other",
             "language": "de", "source": "web", "score": 0.4},
            {"url": "/files/1.pdf", "title": "Dishwasher manual", "kind": "install_guide",
             "language": "en", "source": "adapter:bosch", "size_bytes": 12345, "score": 0.9,
             "link_only": false},
            {"title": "no link"},
            {"url": "javascript:alert(1)"},
            {"url": "https://x.example/a.pdf", "link_only": true}
        ], "adapters": [], "searched": true, "search_error": null, "in_library": []});
        let c = beagle_candidates(&doc, &base).unwrap();
        assert_eq!(c.len(), 3, "{c:?}");
        // Downloadable files first, best score first; link-only last.
        assert_eq!(c[0].url, "http://beagle.lan:8765/files/1.pdf");
        assert_eq!(c[0].size, Some(12345));
        assert!(c[0].official, "a Beagle brand adapter counts as official");
        assert_eq!(c[0].languages, ["en"]);
        assert_eq!(c[0].doc_type, DocType::Installation);
        assert!(!c[0].link_only);
        assert_eq!(c[1].title, "Other");
        assert!(!c[1].official);
        assert!(c[2].link_only);
        assert_eq!(c[2].page_url.as_deref(), Some("https://www.example/page"));
        assert_eq!(
            beagle_candidates(&json!({"candidates": []}), &base)
                .unwrap()
                .len(),
            0
        );
        assert!(beagle_candidates(&json!({"results": []}), &base).is_err());
        assert!(beagle_candidates(&json!("nope"), &base).is_err());
        assert_eq!(
            beagle_url("http://beagle.lan:8765/").unwrap().as_str(),
            "http://beagle.lan:8765/api/find"
        );
        assert_eq!(
            beagle_url("http://h/beagle?x=1").unwrap().as_str(),
            "http://h/beagle/api/find"
        );
        assert!(beagle_url("file:///etc").is_none());
    }

    #[test]
    fn eprel_answers() {
        let base = Url::parse("https://eprel.example/api").unwrap();
        let doc = json!({"size": 3, "hits": [
            {"eprelRegistrationNumber": 123456, "modelIdentifier": "SMV4HCX48E",
             "supplierOrTrademark": "Bosch", "productGroup": "dishwashers2019"},
            {"eprelRegistrationNumber": "777", "modelIdentifier": "SMV4HCX48E",
             "supplierOrTrademark": "Other brand"},
            {"eprelRegistrationNumber": 9, "modelIdentifier": "SMV4HCX99"},
            {"modelIdentifier": "SMV4HCX48E"}
        ]});
        let en = ["en".to_owned()];
        let c = eprel_candidates(&doc, &base, "ovens", Some("BOSCH"), "SMV 4HCX48E", &en).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(
            c[0].url,
            "https://eprel.example/api/products/dishwashers2019/123456/fiches?noRedirect=false&language=EN"
        );
        assert_eq!(c[0].doc_type, DocType::SpecSheet);
        let c = eprel_candidates(&doc, &base, "ovens", None, "SMV4HCX48E", &en).unwrap();
        assert_eq!(c.len(), 2);
        assert!(c[1].url.contains("/products/ovens/777/"));
        assert!(eprel_candidates(&json!({"size": 0}), &base, "ovens", None, "X", &en).is_err());
        // Household languages: one sheet per EU language, upper case.
        let de_nl = ["de".to_owned(), "nl-BE".to_owned(), "ja".to_owned()];
        let c =
            eprel_candidates(&doc, &base, "ovens", Some("Bosch"), "SMV4HCX48E", &de_nl).unwrap();
        assert_eq!(c.len(), 2);
        assert!(c[0].url.ends_with("language=DE"), "{}", c[0].url);
        assert!(c[1].url.ends_with("language=NL"), "{}", c[1].url);
        assert_eq!(c[0].languages, ["de"]);
        assert_eq!(eprel_languages(&["ja".to_owned()]), ["EN"]);
        assert_eq!(eprel_languages(&[]), ["EN"]);
        assert_eq!(
            eprel_languages(&["fr".into(), "FR".into(), "en".into()]),
            ["FR", "EN"]
        );
    }
}
