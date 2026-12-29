//! The provenance and link-rot watch: a polite periodic check of
//! each document's official source URL.
//!
//! - Off unless the admin turns on the outbound switch `link_check` (an
//!   offline instance never checks). Interval per document from the
//!   settings (default 7 days), each next check jittered by ±10 %; the
//!   scheduler wakes every [`TICK`] (first run a few minutes after start,
//!   jittered too) and checks at most [`BATCH`] due documents.
//! - Source URLs are user-supplied: the URL import address rules apply
//!   (private addresses only with the admin setting), every redirect hop
//!   is vetted, every request is written to the outbound ledger under
//!   `link_check`. User-Agent `ManualHive-linkcheck/<version>`.
//! - robots.txt is read once per site and cached ([`ROBOTS_TTL`]; an
//!   unreadable one is retried after an hour); a path it
//!   disallows for `ManualHive-linkcheck` (or `*`) is skipped with that
//!   reason. A robots.txt that answers 4xx allows everything; one that
//!   answers 429 or cannot be read (5xx, no connection) means "do not
//!   crawl" (RFC 9309). Its redirects are followed (up to five).
//!   Over-long paths are never allowed and the rule count is capped
//!   (`manualhive_core::robots`).
//! - At least [`HOST_GAP`] between two requests to the same host (the
//!   robots.txt request included); different hosts are checked in
//!   parallel. A 429 (or 5xx with `Retry-After`) pauses the host for the
//!   time it asked (in memory, capped at a day); paused hosts are not
//!   contacted at all, robots.txt included.
//! - Redirects are followed by the watcher one hop at a time: each hop is
//!   vetted by the address rules, needs its own host's robots.txt to allow
//!   it and waits for that host's turn.
//! - A check is a `HEAD` with `If-None-Match` / `If-Modified-Since`; only
//!   when the server refuses `HEAD` with 405 or 501, a `GET` of the first
//!   [`PROBE_BYTES`] bytes (`Range`) instead. 304 → unchanged; 404/410 or a
//!   web page instead of the file → removed; 429/5xx → error (retried);
//!   ETag, else Last-Modified, else reported size different from the
//!   baseline's → new revision. The validators saved at the URL import are
//!   the baseline (validators it lacks are added from unchanged answers); a
//!   first check without a baseline adopts the answer silently (no
//!   finding).
//! - A new finding is sent through the notifications (link_rot
//!   category; personal channels only reach opted-in users).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use manualhive_core::robots::{self, Robots};
use manualhive_db::Database;
use manualhive_db::notify::{self, LinkRotFinding};
use manualhive_db::outbound::{self, LINK_CHECK};
use manualhive_db::source_watch::{self, Outcome, Recorded, Validators, Watched};
use reqwest::Url;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED};
use serde::Serialize;

use crate::fetch::{self, AddrCheck, FetchError, Ledger, Policy, Probe, Probed};
use crate::notify::Notifier;

/// The product token robots.txt rules are matched against.
pub const AGENT_TOKEN: &str = "ManualHive-linkcheck";
/// Least time between two requests to one host.
pub const HOST_GAP: Duration = Duration::from_secs(10);
/// How often the scheduler looks for due documents.
pub const TICK: Duration = Duration::from_secs(15 * 60);
/// Most documents checked per tick.
pub const BATCH: usize = 50;
/// Bytes a ranged `GET` reads.
pub const PROBE_BYTES: u64 = 1024;
/// Time for one request (redirects included).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a site's robots.txt is trusted.
pub const ROBOTS_TTL: Duration = Duration::from_secs(24 * 3600);
/// How long an unreadable robots.txt is remembered.
const ROBOTS_RETRY: Duration = Duration::from_secs(3600);
const DAY_MS: i64 = 86_400_000;
/// Most "Check now" calls queued per host; more are refused.
pub const MAX_QUEUED: usize = 2;
/// Longest `Retry-After` honoured (a host cannot pause the watch longer).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 3600);
/// `Retry-After` assumed for a 429 without (a readable) one.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(3600);

pub fn user_agent() -> String {
    format!(
        "{AGENT_TOKEN}/{} (self-hosted manual archive; source watch)",
        manualhive_core::VERSION
    )
}

/// What one tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TickReport {
    pub checked: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub new_revision: usize,
    pub skipped: usize,
    pub errors: usize,
    /// Notifications queued for new findings.
    pub notified: usize,
}

/// A site's robots.txt as far as the watch is concerned.
#[derive(Debug, Clone)]
enum RobotsRules {
    Rules(Robots),
    /// Could not be read: nothing on the site is checked.
    Unreachable(String),
}

/// One host's requests: one at a time, at least the gap apart, and not
/// before a `Retry-After` the host sent.
#[derive(Default)]
struct HostGate {
    /// Held while a request is sent; holds the time of the last request.
    turn: Arc<tokio::sync::Mutex<Option<Instant>>>,
    /// "Check now" calls in progress for this host (see [`MAX_QUEUED`]).
    queued: AtomicUsize,
    /// The host asked not to be contacted before this.
    blocked_until: std::sync::Mutex<Option<Instant>>,
}

/// A turn at a host (released on drop).
struct Turn {
    _guard: tokio::sync::OwnedMutexGuard<Option<Instant>>,
}

/// A place in a host's "Check now" queue, left when dropped (also when
/// the caller gave up and the call was abandoned).
struct Queued(Arc<HostGate>);

impl Drop for Queued {
    fn drop(&mut self) {
        self.0.queued.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The watch. Cheap to clone.
#[derive(Clone)]
pub struct Watcher {
    inner: Arc<Inner>,
}

struct Inner {
    db: Database,
    notifier: Notifier,
    check: AddrCheck,
    gap: Duration,
    timeout: Duration,
    started: AtomicBool,
    /// One tick at a time.
    running: tokio::sync::Mutex<()>,
    /// Host (`host:port`) → its request gate.
    gates: std::sync::Mutex<HashMap<String, Arc<HostGate>>>,
    /// Origin → (read at, rules).
    robots: std::sync::Mutex<HashMap<String, (Instant, RobotsRules)>>,
}

impl std::fmt::Debug for Watcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watcher").finish_non_exhaustive()
    }
}

/// What a check needs from the database.
#[derive(Clone)]
struct Ctx {
    allow_private: bool,
    allow_aggregators: bool,
    interval_days: i64,
    user_id: Option<i64>,
}

/// Why a single check cannot run.
#[derive(Debug)]
pub enum CheckError {
    /// The `link_check` switch is off.
    Disabled,
    /// The document has no source URL or a newer version took over.
    NotWatched,
    /// Other checks of the same site are already waiting.
    Busy,
    Db(manualhive_db::DbError),
    Internal(String),
}

impl From<manualhive_db::DbError> for CheckError {
    fn from(e: manualhive_db::DbError) -> Self {
        CheckError::Db(e)
    }
}

fn jitter(span_ms: i64) -> i64 {
    if span_ms <= 0 {
        return 0;
    }
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        return 0;
    }
    let r = u64::from_le_bytes(b) % (2 * span_ms as u64 + 1);
    r as i64 - span_ms
}

/// When to check again after `outcome` (errors retry within a day, or
/// after the host's `Retry-After`).
fn next_check(now_ms: i64, interval_days: i64, outcome: Outcome) -> i64 {
    next_check_after(now_ms, interval_days, outcome, None)
}

fn next_check_after(
    now_ms: i64,
    interval_days: i64,
    outcome: Outcome,
    retry_after: Option<Duration>,
) -> i64 {
    if let Some(ra) = retry_after {
        let ms = i64::try_from(ra.min(MAX_RETRY_AFTER).as_millis()).unwrap_or(DAY_MS);
        return now_ms + ms + jitter(ms / 10).abs();
    }
    let interval = interval_days.max(1) * DAY_MS;
    let wait = if outcome == Outcome::Error {
        interval.min(DAY_MS)
    } else {
        interval
    };
    now_ms + wait + jitter(wait / 10)
}

/// The validators of a download (URL import): the watch's baseline for
/// the file it stored.
pub fn baseline_of(fetched: &fetch::Fetched) -> Validators {
    Validators {
        etag: fetched.etag.clone(),
        last_modified: fetched.last_modified.clone(),
        size: i64::try_from(fetched.received.size).ok().filter(|s| *s > 0),
    }
}

/// A `Retry-After` header (delta-seconds; an HTTP date counts as an hour),
/// capped at [`MAX_RETRY_AFTER`].
fn retry_after(p: &Probed) -> Option<Duration> {
    let v = header(p, reqwest::header::RETRY_AFTER)?;
    let d = v
        .parse::<u64>()
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_RETRY_AFTER);
    Some(d.min(MAX_RETRY_AFTER))
}

fn host_key(url: &Url) -> String {
    format!(
        "{}:{}",
        url.host_str().unwrap_or(""),
        url.port_or_known_default().unwrap_or(0)
    )
}

fn header(p: &Probed, name: reqwest::header::HeaderName) -> Option<String> {
    p.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// The validators of an answer: `ETag`, `Last-Modified` and the file size
/// (the total of a `206`'s `Content-Range`, else `Content-Length`).
fn observed(p: &Probed) -> Validators {
    let size = if p.status == 206 {
        header(p, CONTENT_RANGE)
            .and_then(|r| r.rsplit('/').next().map(str::to_owned))
            .and_then(|t| t.trim().parse::<i64>().ok())
    } else {
        header(p, CONTENT_LENGTH).and_then(|v| v.parse::<i64>().ok())
    };
    Validators {
        etag: header(p, ETAG),
        last_modified: header(p, LAST_MODIFIED),
        // An empty or missing length says nothing about the file.
        size: size.filter(|s| *s > 0),
    }
}

fn is_html(p: &Probed) -> bool {
    let ct = header(p, CONTENT_TYPE)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ct.contains("html") {
        return true;
    }
    let head: String = String::from_utf8_lossy(&p.body[..p.body.len().min(512)])
        .trim_start()
        .chars()
        .take(100)
        .collect::<String>()
        .to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html")
}

/// ETags compared without the weak prefix.
fn same_etag(a: &str, b: &str) -> bool {
    a.trim_start_matches("W/") == b.trim_start_matches("W/")
}

/// The judgement of a successful (2xx) answer.
struct Verdict {
    outcome: Outcome,
    message: Option<String>,
    baseline: Validators,
    remote: Validators,
    marker: Option<String>,
    /// The host asked to wait this long (429, 503).
    retry_after: Option<Duration>,
}

/// Compares an answer with the file our copy came from. Without a
/// baseline (a document imported before the watch, or a source address
/// set by hand) the answer's validators become the baseline silently.
fn judge(p: &Probed, baseline: &Validators, url: &str) -> Verdict {
    if is_html(p) {
        return Verdict {
            outcome: Outcome::Removed,
            message: Some("The address now opens a web page instead of the file.".into()),
            baseline: baseline.clone(),
            remote: Validators::default(),
            marker: Some(url.to_owned()),
            retry_after: None,
        };
    }
    let seen = observed(p);
    if baseline.is_empty() {
        return Verdict {
            outcome: Outcome::Unchanged,
            message: Some("First check: the source's current file is remembered.".into()),
            baseline: seen,
            remote: Validators::default(),
            marker: None,
            retry_after: None,
        };
    }
    let changed = if let (Some(a), Some(b)) = (&baseline.etag, &seen.etag) {
        !same_etag(a, b)
    } else if let (Some(a), Some(b)) = (&baseline.last_modified, &seen.last_modified) {
        a != b
    } else if let (Some(a), Some(b)) = (baseline.size, seen.size) {
        a != b
    } else {
        false
    };
    if changed {
        let marker = seen
            .etag
            .clone()
            .or_else(|| seen.last_modified.clone())
            .or_else(|| seen.size.map(|s| format!("size {s}")));
        return Verdict {
            outcome: Outcome::NewRevision,
            message: Some("The file at the source changed.".into()),
            baseline: baseline.clone(),
            remote: seen,
            marker,
            retry_after: None,
        };
    }
    // Unchanged: remember validators the baseline lacked.
    let merged = Validators {
        etag: baseline.etag.clone().or(seen.etag),
        last_modified: baseline.last_modified.clone().or(seen.last_modified),
        size: baseline.size.or(seen.size),
    };
    Verdict {
        outcome: Outcome::Unchanged,
        message: None,
        baseline: merged,
        remote: Validators::default(),
        marker: None,
        retry_after: None,
    }
}

fn removed(baseline: &Validators, status: u16, url: &str) -> Verdict {
    Verdict {
        outcome: Outcome::Removed,
        message: Some(format!("The source answered {status}: the file is gone.")),
        baseline: baseline.clone(),
        remote: Validators::default(),
        marker: Some(url.to_owned()),
        retry_after: None,
    }
}

fn plain(outcome: Outcome, message: String, baseline: &Validators) -> Verdict {
    Verdict {
        outcome,
        message: Some(message),
        baseline: baseline.clone(),
        remote: Validators::default(),
        marker: None,
        retry_after: None,
    }
}

/// A fetch error as an outcome: refused addresses and URLs are skipped,
/// everything else is an error (tried again within a day).
fn failed(e: &FetchError, url: &Url, baseline: &Validators) -> Verdict {
    let msg = crate::notify::send::scrub(&e.to_string(), None, Some(url));
    match e {
        FetchError::Blocked(_) | FetchError::InvalidUrl(_) => {
            plain(Outcome::Skipped, msg, baseline)
        }
        _ => plain(Outcome::Error, msg, baseline),
    }
}

impl Watcher {
    pub fn new(db: Database, notifier: Notifier) -> Self {
        Self::with_options(db, notifier, fetch::check_ip, HOST_GAP, REQUEST_TIMEOUT)
    }

    /// A watch with its own address policy, host gap and request timeout
    /// (tests use a short gap).
    pub fn with_options(
        db: Database,
        notifier: Notifier,
        check: AddrCheck,
        gap: Duration,
        timeout: Duration,
    ) -> Self {
        Watcher {
            inner: Arc::new(Inner {
                db,
                notifier,
                check,
                gap,
                timeout,
                started: AtomicBool::new(false),
                running: tokio::sync::Mutex::new(()),
                gates: std::sync::Mutex::new(HashMap::new()),
                robots: std::sync::Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Starts the scheduler (once). Needs a Tokio runtime.
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            // Not right at start-up, and not at the same moment as every
            // other instance.
            let first = 120_000 + jitter(60_000) + 60_000;
            tokio::time::sleep(Duration::from_millis(first.max(0) as u64)).await;
            loop {
                match this.tick_at(manualhive_db::now_ms()).await {
                    Ok(r) if r.checked > 0 => tracing::info!(
                        checked = r.checked,
                        removed = r.removed,
                        new_revision = r.new_revision,
                        errors = r.errors,
                        "source watch ran"
                    ),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("source watch tick failed: {e}"),
                }
                tokio::time::sleep(TICK).await;
            }
        });
    }

    fn gate(&self, key: &str) -> Arc<HostGate> {
        let mut gates = self.inner.gates.lock().expect("gates lock");
        // Forget idle hosts (no one holds or waits for them).
        if gates.len() > 256 {
            gates.retain(|_, g| Arc::strong_count(g) > 1);
        }
        gates.entry(key.to_owned()).or_default().clone()
    }

    /// Waits for a turn at the host: after the one before it and at least
    /// the gap after the last request. Abandoning the wait takes no slot:
    /// the time is set only when the turn starts.
    async fn wait_turn(&self, key: &str) -> Turn {
        let gate = self.gate(key);
        let mut guard = gate.turn.clone().lock_owned().await;
        if let Some(last) = *guard {
            tokio::time::sleep_until((last + self.inner.gap).into()).await;
        }
        *guard = Some(Instant::now());
        Turn { _guard: guard }
    }

    /// Joins the host's "Check now" queue; `None` when [`MAX_QUEUED`]
    /// calls are in progress already.
    fn enqueue(&self, key: &str) -> Option<Queued> {
        let gate = self.gate(key);
        let before = gate.queued.fetch_add(1, Ordering::SeqCst);
        let place = Queued(gate);
        (before < MAX_QUEUED).then_some(place)
    }

    /// How long the host asked not to be contacted, if still.
    fn blocked(&self, key: &str) -> Option<Duration> {
        let gate = self.gate(key);
        let until = *gate.blocked_until.lock().expect("blocked lock");
        until
            .map(|u| u.saturating_duration_since(Instant::now()))
            .filter(|d| !d.is_zero())
    }

    fn block(&self, key: &str, wait: Duration) {
        let gate = self.gate(key);
        let mut until = gate.blocked_until.lock().expect("blocked lock");
        let new = Instant::now() + wait.min(MAX_RETRY_AFTER);
        *until = Some(until.map_or(new, |u| u.max(new)));
    }

    fn ledger(&self, ctx: &Ctx) -> Ledger {
        Ledger {
            db: self.inner.db.clone(),
            feature: LINK_CHECK,
            user_id: ctx.user_id,
        }
    }

    fn policy(&self, ctx: &Ctx) -> Policy {
        Policy {
            allow_private: ctx.allow_private,
            allow_aggregators: ctx.allow_aggregators,
            max_bytes: robots::MAX_BYTES as u64,
            total_timeout: self.inner.timeout,
        }
    }

    /// One request (one hop) in the host's turn.
    async fn send(&self, ctx: &Ctx, url: &Url, probe: &Probe<'_>) -> Result<Probed, FetchError> {
        let _turn = self.wait_turn(&host_key(url)).await;
        fetch::probe(&self.ledger(ctx), &self.policy(ctx), url.clone(), probe).await
    }

    /// The site's robots.txt (cached).
    async fn robots_for(&self, ctx: &Ctx, url: &Url) -> RobotsRules {
        let origin = url.origin().ascii_serialization();
        {
            let cache = self.inner.robots.lock().expect("robots lock");
            if let Some((at, rules)) = cache.get(&origin) {
                let ttl = match rules {
                    RobotsRules::Rules(_) => ROBOTS_TTL,
                    RobotsRules::Unreachable(_) => ROBOTS_RETRY,
                };
                if at.elapsed() < ttl {
                    return rules.clone();
                }
            }
        }
        let mut robots_url = url.clone();
        robots_url.set_path("/robots.txt");
        robots_url.set_query(None);
        robots_url.set_fragment(None);
        let agent = user_agent();
        let probe = Probe {
            head: false,
            headers: Vec::new(),
            max_bytes: robots::MAX_BYTES as u64,
            check: self.inner.check,
            agent: &agent,
            accept: "text/plain, */*;q=0.5",
        };
        // Redirects of robots.txt are followed (RFC 9309: up to five), each
        // hop in its own host's turn.
        let mut target = robots_url.clone();
        let mut answer = None;
        for _ in 0..=fetch::MAX_REDIRECTS {
            // A host that asked us to wait (Retry-After) is not asked for
            // its robots.txt either; not cached, so the rules are read once
            // the pause is over.
            if let Some(wait) = self.blocked(&host_key(&target)) {
                return RobotsRules::Unreachable(format!(
                    "{} asked not to be contacted for another {} minutes",
                    target.host_str().unwrap_or(""),
                    wait.as_secs().div_ceil(60)
                ));
            }
            match self.send(ctx, &target, &probe).await {
                Ok(p) if (300..400).contains(&p.status) => {
                    match header(&p, reqwest::header::LOCATION).and_then(|l| target.join(&l).ok()) {
                        Some(next) => target = next,
                        None => {
                            answer = Some(Ok(p));
                            break;
                        }
                    }
                }
                other => {
                    answer = Some(other);
                    break;
                }
            }
        }
        // A refusal by our own address policy says nothing about the site
        // and must follow the admin's setting at once: not cached.
        let policy_refusal = matches!(answer, Some(Err(FetchError::Blocked(_))));
        let rules = match answer {
            Some(Ok(p)) if (200..300).contains(&p.status) => {
                RobotsRules::Rules(Robots::parse(&String::from_utf8_lossy(&p.body)))
            }
            // Too many requests: the site is not "unavailable" but asks us
            // to slow down. Treated as unreachable (disallow all) and the
            // host paused.
            Some(Ok(p)) if p.status == 429 => {
                let wait = retry_after(&p).unwrap_or(DEFAULT_RETRY_AFTER);
                self.block(&host_key(&p.final_url), wait);
                RobotsRules::Unreachable("it answered 429 (too many requests)".into())
            }
            // "Unavailable": no rules (RFC 9309 2.3.1.3).
            Some(Ok(p)) if (400..500).contains(&p.status) => RobotsRules::Rules(Robots::default()),
            Some(Ok(p)) => RobotsRules::Unreachable(format!("it answered {}", p.status)),
            Some(Err(e)) => RobotsRules::Unreachable(crate::notify::send::scrub(
                &e.to_string(),
                None,
                Some(&robots_url),
            )),
            None => RobotsRules::Unreachable("too many redirects".into()),
        };
        if policy_refusal {
            return rules;
        }
        self.inner
            .robots
            .lock()
            .expect("robots lock")
            .insert(origin, (Instant::now(), rules.clone()));
        rules
    }

    /// Whether robots.txt and a `Retry-After` let us ask for `url`.
    async fn may_ask(
        &self,
        ctx: &Ctx,
        url: &Url,
        baseline: &Validators,
    ) -> Result<(), Box<Verdict>> {
        let host = url.host_str().unwrap_or("").to_owned();
        if let Some(wait) = self.blocked(&host_key(url)) {
            let mut v = plain(
                Outcome::Error,
                format!(
                    "{host} asked not to be contacted for another {} minutes.",
                    wait.as_secs().div_ceil(60)
                ),
                baseline,
            );
            v.retry_after = Some(wait);
            return Err(Box::new(v));
        }
        match self.robots_for(ctx, url).await {
            RobotsRules::Rules(r) => {
                let mut path = url.path().to_owned();
                if let Some(q) = url.query() {
                    path.push('?');
                    path.push_str(q);
                }
                if !r.allowed(AGENT_TOKEN, &path) {
                    return Err(Box::new(plain(
                        Outcome::Skipped,
                        format!("robots.txt of {host} does not allow checking this address."),
                        baseline,
                    )));
                }
                Ok(())
            }
            RobotsRules::Unreachable(why) => Err(Box::new(plain(
                Outcome::Skipped,
                format!("robots.txt of {host} could not be read ({why}); not checked."),
                baseline,
            ))),
        }
    }

    /// Sends `probe` to `start`, following redirects one hop at a time:
    /// every hop needs its host's robots.txt to allow it and waits for
    /// that host's turn. Returns the final answer.
    async fn request(
        &self,
        ctx: &Ctx,
        start: &Url,
        probe: &Probe<'_>,
        baseline: &Validators,
    ) -> Result<Probed, Box<Verdict>> {
        let mut url = start.clone();
        for _ in 0..=fetch::MAX_REDIRECTS {
            self.may_ask(ctx, &url, baseline).await?;
            let p = match self.send(ctx, &url, probe).await {
                Ok(p) => p,
                Err(e) => return Err(Box::new(failed(&e, &url, baseline))),
            };
            if (300..400).contains(&p.status) && p.status != 304 {
                let Some(next) =
                    header(&p, reqwest::header::LOCATION).and_then(|l| url.join(&l).ok())
                else {
                    return Err(Box::new(plain(
                        Outcome::Error,
                        format!("The source answered {} without a new address.", p.status),
                        baseline,
                    )));
                };
                url = next;
                url.set_fragment(None);
                continue;
            }
            return Ok(p);
        }
        Err(Box::new(plain(
            Outcome::Error,
            format!("More than {} redirects.", fetch::MAX_REDIRECTS),
            baseline,
        )))
    }

    /// An error answer (429, 5xx, other 4xx) as a verdict; 429 and 503 with
    /// `Retry-After` pause the host.
    fn refused(&self, p: &Probed, baseline: &Validators) -> Verdict {
        let mut v = plain(
            Outcome::Error,
            format!("The source answered {}.", p.status),
            baseline,
        );
        let wait = match p.status {
            429 => Some(retry_after(p).unwrap_or(DEFAULT_RETRY_AFTER)),
            s if s >= 500 => retry_after(p),
            _ => None,
        };
        if let Some(wait) = wait {
            self.block(&host_key(&p.final_url), wait);
            v.retry_after = Some(wait);
        }
        v
    }

    /// Checks one document's source URL (no database writes).
    async fn check_doc(&self, ctx: &Ctx, w: &Watched) -> Verdict {
        match self.check_inner(ctx, w).await {
            Ok(v) => v,
            Err(v) => *v,
        }
    }

    async fn check_inner(&self, ctx: &Ctx, w: &Watched) -> Result<Verdict, Box<Verdict>> {
        let baseline = w
            .check
            .as_ref()
            .map(|c| c.baseline.clone())
            .unwrap_or_default();
        let url = match fetch::parse_url(&w.source_url, ctx.allow_aggregators) {
            Ok(u) => u,
            Err(e) => return Ok(plain(Outcome::Skipped, e.to_string(), &baseline)),
        };
        let mut headers: Vec<(&'static str, String)> = Vec::new();
        if let Some(e) = &baseline.etag {
            headers.push(("if-none-match", e.clone()));
        }
        if let Some(lm) = &baseline.last_modified {
            headers.push(("if-modified-since", lm.clone()));
        }
        let agent = user_agent();
        let accept = "application/pdf, image/*;q=0.9, */*;q=0.5";
        let head = Probe {
            head: true,
            headers: headers.clone(),
            max_bytes: 0,
            check: self.inner.check,
            agent: &agent,
            accept,
        };
        let shown = url.to_string();
        let mut answer = self.request(ctx, &url, &head, &baseline).await?;
        if matches!(answer.status, 405 | 501) {
            // HEAD not supported: the first bytes with a ranged GET.
            let mut headers = headers;
            headers.push(("range", format!("bytes=0-{}", PROBE_BYTES - 1)));
            let get = Probe {
                head: false,
                headers,
                max_bytes: PROBE_BYTES,
                check: self.inner.check,
                agent: &agent,
                accept,
            };
            answer = self.request(ctx, &url, &get, &baseline).await?;
        }
        Ok(match answer.status {
            304 => Verdict {
                outcome: Outcome::Unchanged,
                message: None,
                baseline,
                remote: Validators::default(),
                marker: None,
                retry_after: None,
            },
            404 | 410 => removed(&baseline, answer.status, &shown),
            200..=299 => judge(&answer, &baseline, &shown),
            _ => self.refused(&answer, &baseline),
        })
    }

    async fn context(&self, user_id: Option<i64>) -> Result<Option<Ctx>, CheckError> {
        let db = self.inner.db.clone();
        tokio::task::spawn_blocking(move || -> manualhive_db::Result<Option<Ctx>> {
            let conn = db.connect()?;
            if !outbound::feature_enabled(&conn, LINK_CHECK)? {
                return Ok(None);
            }
            Ok(Some(Ctx {
                allow_private: outbound::allow_private(&conn)?,
                allow_aggregators: outbound::allow_aggregators(&conn)?,
                interval_days: source_watch::settings(&conn)?.interval_days,
                user_id,
            }))
        })
        .await
        .map_err(|e| CheckError::Internal(e.to_string()))?
        .map_err(CheckError::Db)
    }

    /// Stores verdicts and queues notifications for new findings.
    async fn store(
        &self,
        ctx: &Ctx,
        now_ms: i64,
        results: Vec<(Watched, Verdict)>,
    ) -> Result<(TickReport, Vec<source_watch::Check>), CheckError> {
        let db = self.inner.db.clone();
        let interval = ctx.interval_days;
        let (report, checks) = tokio::task::spawn_blocking(
            move || -> manualhive_db::Result<(TickReport, Vec<source_watch::Check>)> {
                let mut conn = db.connect()?;
                let tx = conn.transaction()?;
                let mut report = TickReport::default();
                let mut checks = Vec::new();
                for (w, v) in results {
                    report.checked += 1;
                    match v.outcome {
                        Outcome::Unchanged => report.unchanged += 1,
                        Outcome::Removed => report.removed += 1,
                        Outcome::NewRevision => report.new_revision += 1,
                        Outcome::Skipped => report.skipped += 1,
                        Outcome::Error => report.errors += 1,
                    }
                    let rec = Recorded {
                        url: w.source_url.clone(),
                        outcome: v.outcome,
                        message: v.message,
                        baseline: v.baseline,
                        remote: v.remote,
                        marker: v.marker.clone(),
                        checked_at: now_ms,
                        next_check: next_check_after(now_ms, interval, v.outcome, v.retry_after),
                    };
                    // The document may have gone meanwhile.
                    if manualhive_db::documents::get(&tx, w.document_id).is_err() {
                        continue;
                    }
                    let new_finding = source_watch::record(&tx, w.document_id, &rec)?;
                    let finding = match v.outcome {
                        Outcome::Removed => Some(LinkRotFinding::Removed),
                        Outcome::NewRevision => Some(LinkRotFinding::NewRevision),
                        _ => None,
                    };
                    if new_finding && let Some(f) = finding {
                        let title = manualhive_core::display_title(
                            w.title.as_deref(),
                            w.pdf_title.as_deref(),
                            &w.original_filename,
                        );
                        let e = notify::Event::link_rot(
                            w.document_id,
                            &title,
                            &w.source_url,
                            f,
                            v.marker.as_deref().unwrap_or(""),
                        );
                        if notify::enqueue(&tx, &e)? > 0 {
                            report.notified += 1;
                        }
                    }
                    if let Some(c) = source_watch::get(&tx, w.document_id)? {
                        checks.push(c);
                    }
                }
                tx.commit()?;
                Ok((report, checks))
            },
        )
        .await
        .map_err(|e| CheckError::Internal(e.to_string()))??;
        if report.notified > 0 {
            self.inner.notifier.wake();
        }
        Ok((report, checks))
    }

    /// One tick at the given clock: checks the due documents (hosts in
    /// parallel, documents of one host one after the other).
    pub async fn tick_at(&self, now_ms: i64) -> Result<TickReport, String> {
        let _one = self.inner.running.lock().await;
        let Some(ctx) = self.context(None).await.map_err(|e| format!("{e:?}"))? else {
            return Ok(TickReport::default());
        };
        let db = self.inner.db.clone();
        let due = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            source_watch::due(&conn, now_ms, BATCH)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        let mut by_host: BTreeMap<String, Vec<Watched>> = BTreeMap::new();
        for w in due {
            let key = Url::parse(&w.source_url)
                .map(|u| host_key(&u))
                .unwrap_or_default();
            by_host.entry(key).or_default().push(w);
        }
        let results = futures_util::future::join_all(by_host.into_values().map(|list| {
            let ctx = ctx.clone();
            async move {
                let mut out = Vec::new();
                for w in list {
                    let v = self.check_doc(&ctx, &w).await;
                    out.push((w, v));
                }
                out
            }
        }))
        .await;
        let results: Vec<(Watched, Verdict)> = results.into_iter().flatten().collect();
        self.store(&ctx, now_ms, results)
            .await
            .map(|(r, _)| r)
            .map_err(|e| format!("{e:?}"))
    }

    /// Checks one document now (an editor's "Check now"), with the same
    /// rules and host gap as the schedule.
    pub async fn check_now(
        &self,
        document_id: i64,
        user_id: i64,
    ) -> Result<source_watch::Check, CheckError> {
        let ctx = self
            .context(Some(user_id))
            .await?
            .ok_or(CheckError::Disabled)?;
        let db = self.inner.db.clone();
        let w = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            manualhive_db::documents::get(&conn, document_id)?;
            source_watch::watched(&conn, document_id)
        })
        .await
        .map_err(|e| CheckError::Internal(e.to_string()))??
        .ok_or(CheckError::NotWatched)?;
        // Repeated clicks must not push the host's turn out without bound.
        let key = Url::parse(&w.source_url)
            .map(|u| host_key(&u))
            .unwrap_or_default();
        let _place = self.enqueue(&key).ok_or(CheckError::Busy)?;
        let v = self.check_doc(&ctx, &w).await;
        let (_, mut checks) = self
            .store(&ctx, manualhive_db::now_ms(), vec![(w, v)])
            .await?;
        checks
            .pop()
            .ok_or(CheckError::Db(manualhive_db::DbError::NotFound("document")))
    }

    /// When to check a document again (a newly imported revision).
    pub fn next_check(now_ms: i64, interval_days: i64) -> i64 {
        next_check(now_ms, interval_days, Outcome::Unchanged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue};

    fn answer(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Probed {
        let mut h = HeaderMap::new();
        for (k, v) in headers {
            h.insert(
                reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        Probed {
            final_url: Url::parse("https://example.com/a.pdf").unwrap(),
            status,
            headers: h,
            body: body.to_vec(),
        }
    }

    #[test]
    fn judging_answers() {
        let none = Validators::default();
        // First check without a baseline (a hand-set source address, a
        // document from before the watch): adopted silently, whatever the
        // size.
        let v = judge(
            &answer(
                200,
                &[
                    ("content-type", "application/pdf"),
                    ("etag", "\"a\""),
                    ("content-length", "100"),
                ],
                b"",
            ),
            &none,
            "u",
        );
        assert_eq!(v.outcome, Outcome::Unchanged);
        assert_eq!(v.baseline.etag.as_deref(), Some("\"a\""));
        assert_eq!(v.baseline.size, Some(100));
        assert!(v.marker.is_none());
        let v = judge(&answer(200, &[("content-length", "120")], b""), &none, "u");
        assert_eq!(v.outcome, Outcome::Unchanged);
        assert_eq!(v.baseline.size, Some(120));
        // `Content-Length: 0` (a HEAD answer without a length) is no size:
        // not adopted, never compared.
        let v = judge(&answer(200, &[("content-length", "0")], b""), &none, "u");
        assert_eq!(v.outcome, Outcome::Unchanged);
        assert_eq!(v.baseline.size, None);
        let sized = Validators {
            size: Some(100),
            ..Validators::default()
        };
        let v = judge(&answer(200, &[("content-length", "0")], b""), &sized, "u");
        assert_eq!(v.outcome, Outcome::Unchanged);
        assert_eq!(v.baseline.size, Some(100));

        let base = Validators {
            etag: Some("\"a\"".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
            size: Some(100),
        };
        // ETag first (weak prefix ignored), then Last-Modified, then size.
        let v = judge(
            &answer(200, &[("etag", "W/\"a\""), ("content-length", "5")], b""),
            &base,
            "u",
        );
        assert_eq!(v.outcome, Outcome::Unchanged);
        let v = judge(&answer(200, &[("etag", "\"b\"")], b""), &base, "u");
        assert_eq!(v.outcome, Outcome::NewRevision);
        assert_eq!(v.marker.as_deref(), Some("\"b\""));
        assert_eq!(v.baseline.etag.as_deref(), Some("\"a\""));
        let v = judge(
            &answer(
                200,
                &[("last-modified", "Tue, 02 Jan 2024 00:00:00 GMT")],
                b"",
            ),
            &base,
            "u",
        );
        assert_eq!(v.outcome, Outcome::NewRevision);
        // A ranged answer's size is the Content-Range total.
        let v = judge(
            &answer(206, &[("content-range", "bytes 0-1023/4096")], b"%PDF-1.7"),
            &Validators {
                size: Some(100),
                ..Validators::default()
            },
            "u",
        );
        assert_eq!(v.outcome, Outcome::NewRevision);
        assert_eq!(v.remote.size, Some(4096));
        // A web page instead of the file.
        let v = judge(
            &answer(200, &[("content-type", "text/html; charset=utf-8")], b""),
            &base,
            "u",
        );
        assert_eq!(v.outcome, Outcome::Removed);
        let v = judge(&answer(206, &[], b"  <!DOCTYPE html><html>"), &base, "u");
        assert_eq!(v.outcome, Outcome::Removed);
    }

    #[test]
    fn schedule_is_jittered_within_ten_percent() {
        let week = 7 * DAY_MS;
        for _ in 0..50 {
            let n = next_check(0, 7, Outcome::Unchanged);
            assert!((week - week / 10..=week + week / 10).contains(&n), "{n}");
            let e = next_check(0, 7, Outcome::Error);
            assert!(e <= DAY_MS + DAY_MS / 10, "{e}");
        }
        assert_eq!(
            host_key(&Url::parse("https://a.example/x").unwrap()),
            "a.example:443"
        );
    }

    #[test]
    fn retry_after_is_capped() {
        let p = answer(429, &[("retry-after", "120")], b"");
        assert_eq!(retry_after(&p), Some(Duration::from_secs(120)));
        let p = answer(429, &[("retry-after", "99999999")], b"");
        assert_eq!(retry_after(&p), Some(MAX_RETRY_AFTER));
        let p = answer(
            503,
            &[("retry-after", "Wed, 21 Oct 2026 07:28:00 GMT")],
            b"",
        );
        assert_eq!(retry_after(&p), Some(DEFAULT_RETRY_AFTER));
        assert_eq!(retry_after(&answer(503, &[], b"")), None);
        let n = next_check_after(0, 7, Outcome::Error, Some(Duration::from_secs(600)));
        assert!((600_000..=660_000).contains(&n), "{n}");
        let n = next_check_after(0, 7, Outcome::Error, Some(Duration::from_secs(9_999_999)));
        assert!(n <= DAY_MS + DAY_MS / 10, "{n}");
    }

    #[tokio::test]
    async fn host_queue_is_capped_and_abandoned_calls_leave_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("t.db")).unwrap();
        let w = Watcher::with_options(
            db.clone(),
            Notifier::new(db),
            fetch::check_ip,
            Duration::from_millis(200),
            REQUEST_TIMEOUT,
        );
        // At most MAX_QUEUED "Check now" calls per host; a dropped call
        // leaves the queue.
        let places: Vec<_> = (0..MAX_QUEUED).map(|_| w.enqueue("h:1").unwrap()).collect();
        assert!(w.enqueue("h:1").is_none());
        assert!(w.enqueue("other:1").is_some());
        drop(places);
        assert!(w.enqueue("h:1").is_some());
        // Abandoned waits take no slot: only the gap after the first
        // request, not one per abandoned call.
        let first = w.wait_turn("h:1").await;
        let mut waits = Vec::new();
        for _ in 0..3 {
            let w2 = w.clone();
            waits.push(tokio::spawn(async move {
                let _t = w2.wait_turn("h:1").await;
            }));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        for t in &waits {
            t.abort();
        }
        for t in waits {
            let _ = t.await;
        }
        drop(first);
        let started = Instant::now();
        let t = w.wait_turn("h:1").await;
        assert!(
            started.elapsed() < Duration::from_millis(390),
            "{:?}",
            started.elapsed()
        );
        drop(t);
        // Other hosts are independent.
        let started = Instant::now();
        let _o = w.wait_turn("other:1").await;
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}
