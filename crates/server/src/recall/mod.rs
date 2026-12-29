//! Recall alerts: an opt-in weekly check of the US CPSC and
//! EU Safety Gate recall lists, matched with the devices locally.
//!
//! - Off unless an admin turns on the outbound switch `recall` (an offline
//!   instance never checks); with it off no request is made at all, and a
//!   run stops before its next request when it is switched off meanwhile.
//!   Each source can be left out (Manage › Recalls).
//! - Nothing about a device is ever sent: CPSC is asked for a date window
//!   (`LastPublishDateStart`/`End`, the first run reads the last
//!   [`CPSC_BACKFILL_DAYS`] in [`CPSC_WINDOW_DAYS`]-day windows, later runs
//!   from the last day read minus [`CPSC_OVERLAP_DAYS`]); Safety Gate for
//!   its weekly report list and the reports of the last
//!   [`SAFETY_GATE_BACKFILL_DAYS`] not read yet (at most
//!   [`SAFETY_GATE_MAX_REPORTS`] per run).
//! - Every request goes through the outbound module (address checks on
//!   every hop, pinned connections, no system proxy, timeouts, size caps)
//!   and is written to the ledger under `recall`. One request at a time,
//!   [`REQUEST_GAP`] apart. An error (HTTP status, timeout, unreadable
//!   answer) ends that source's run; it is recorded and shown as "source
//!   unavailable" with the last success; the next try is the next weekly
//!   run (or an admin's "Check now", at most once per [`MANUAL_GAP`]). A
//!   Safety Gate report that fails [`SAFETY_GATE_MAX_ATTEMPTS`] times is
//!   given up.
//! - The scheduler wakes every [`TICK`]; a due run waits while documents
//!   are being processed (OCR, AI), so its memory never adds to theirs.
//!   Answers are read into memory under the size caps, one at a time.
//! - After the downloads every device is matched with every stored notice
//!   (`manualhive_core::recall`, streamed one notice at a time); new
//!   suggestions are sent through the notifications (category `recall`,
//!   editors only on personal channels), once per device and notice.

pub mod cpsc;
pub mod safety_gate;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use manualhive_core::recall::{DeviceKey, Prepared, RecallFields, date_of_day, day_number};
use manualhive_db::Database;
use manualhive_db::notify::{self, Event, RecallSuggested};
use manualhive_db::outbound::{self, RECALL};
use manualhive_db::recalls::{self, Found, NewRecall, RecallState, Source};
use reqwest::Url;
use serde::Serialize;

use crate::fetch::{self, AddrCheck, Ledger, Policy};
use crate::notify::Notifier;

/// The CPSC recall service.
pub const CPSC_URL: &str = "https://www.saferproducts.gov/RestWebServices/Recall";
/// The Safety Gate weekly report downloads.
pub const SAFETY_GATE_URL: &str =
    "https://ec.europa.eu/safety-gate-alerts/api/download/weeklyReport";

/// How often the scheduler looks whether a run is due.
pub const TICK: Duration = Duration::from_secs(3600);
/// Time between two runs.
pub const INTERVAL_MS: i64 = 7 * DAY_MS;
/// A due run waits while documents are processed, but not longer than
/// this past its time: then it runs anyway.
pub const MAX_WAIT_MS: i64 = 48 * 3600 * 1000;
/// Least time between two "Check now" runs.
pub const MANUAL_GAP: Duration = Duration::from_secs(10 * 60);
/// Least time between two requests of a run.
pub const REQUEST_GAP: Duration = Duration::from_secs(2);
/// Time for one request (redirects included).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest CPSC answer (one date window).
pub const CPSC_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Largest Safety Gate report list.
pub const SAFETY_GATE_LIST_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Largest Safety Gate weekly report.
pub const SAFETY_GATE_DETAIL_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Days the first CPSC run reads.
pub const CPSC_BACKFILL_DAYS: i64 = 730;
/// Days per CPSC request.
pub const CPSC_WINDOW_DAYS: i64 = 90;
/// Days read again by later runs (updated notices).
pub const CPSC_OVERLAP_DAYS: i64 = 7;
/// Weekly reports considered (publication date within this many days).
pub const SAFETY_GATE_BACKFILL_DAYS: i64 = 365;
/// Most weekly reports read in one run.
pub const SAFETY_GATE_MAX_REPORTS: usize = 60;
/// Tries per weekly report before it is given up.
pub const SAFETY_GATE_MAX_ATTEMPTS: i64 = 3;
/// Most matches kept from one pass (a guard; real households have few).
pub const MAX_MATCHES: usize = 10_000;
const DAY_MS: i64 = 86_400_000;

/// Where the check connects and how politely (tests point it at fake
/// servers and shorten the gaps).
#[derive(Debug, Clone)]
pub struct Options {
    pub check: AddrCheck,
    pub cpsc_url: Url,
    pub safety_gate_url: Url,
    pub gap: Duration,
    pub timeout: Duration,
    pub manual_gap: Duration,
    /// Origins the operator named (`MANUALHIVE_RECALL_*`): like an
    /// admin-configured server, only hops on exactly these may
    /// reach private addresses (a mirror on the LAN), without allowing
    /// private addresses for every outbound feature.
    pub trusted: Vec<url::Origin>,
}

/// The User-Agent of the recall check's requests.
pub fn user_agent() -> String {
    format!(
        "ManualHive/{} (self-hosted manual archive; recall check)",
        manualhive_core::VERSION
    )
}

impl Options {
    /// The production sources, or the ones the configuration names
    /// (`MANUALHIVE_RECALL_CPSC_URL`, `MANUALHIVE_RECALL_SAFETY_GATE_URL`).
    pub fn from_config(config: &manualhive_core::Config) -> Options {
        let mut trusted = Vec::new();
        let mut parse =
            |over: Option<&String>, default: &str| match over.and_then(|u| Url::parse(u).ok()) {
                Some(u) if matches!(u.scheme(), "http" | "https") => {
                    trusted.push(u.origin());
                    u
                }
                _ => Url::parse(default).expect("valid default URL"),
            };
        let cpsc_url = parse(config.recall_cpsc_url.as_ref(), CPSC_URL);
        let safety_gate_url = parse(config.recall_safety_gate_url.as_ref(), SAFETY_GATE_URL);
        Options {
            check: fetch::check_ip,
            cpsc_url,
            safety_gate_url,
            gap: REQUEST_GAP,
            timeout: REQUEST_TIMEOUT,
            manual_gap: MANUAL_GAP,
            trusted,
        }
    }
}

/// What one source did in a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceReport {
    pub source: Source,
    /// Notices read (stored or updated).
    pub read: usize,
    pub error: Option<String>,
}

/// What a run did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunReport {
    pub sources: Vec<SourceReport>,
    /// Open suggestions added.
    pub new_suggestions: usize,
    /// Notifications queued.
    pub notified: usize,
}

/// Why a run did not happen.
#[derive(Debug)]
pub enum RunError {
    /// The `recall` switch is off.
    Disabled,
    /// A run is in progress.
    Busy,
    /// "Check now" was used less than [`MANUAL_GAP`] ago.
    TooSoon(Duration),
    Internal(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Disabled => f.write_str("the recall check is switched off"),
            RunError::Busy => f.write_str("a recall check is running"),
            RunError::TooSoon(d) => write!(f, "checked recently; try again in {} s", d.as_secs()),
            RunError::Internal(m) => f.write_str(m),
        }
    }
}

impl From<manualhive_db::DbError> for RunError {
    fn from(e: manualhive_db::DbError) -> Self {
        RunError::Internal(e.to_string())
    }
}

/// The check. Cheap to clone.
#[derive(Clone)]
pub struct Checker {
    inner: Arc<Inner>,
}

struct Inner {
    db: Database,
    notifier: Notifier,
    opts: Options,
    started: AtomicBool,
    /// One run at a time.
    running: tokio::sync::Mutex<()>,
    /// When "Check now" last started a run.
    last_manual: std::sync::Mutex<Option<Instant>>,
    /// Since when a due run waits for document processing (`None`: not
    /// waiting).
    waiting_since: std::sync::Mutex<Option<i64>>,
}

impl std::fmt::Debug for Checker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Checker").finish_non_exhaustive()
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
    (u64::from_le_bytes(b) % (2 * span_ms as u64 + 1)) as i64 - span_ms
}

/// A source failed: the message recorded and shown (no query strings).
struct Failed(String);

impl Checker {
    pub fn new(db: Database, notifier: Notifier, config: &manualhive_core::Config) -> Self {
        Self::with_options(db, notifier, Options::from_config(config))
    }

    pub fn with_options(db: Database, notifier: Notifier, opts: Options) -> Self {
        Checker {
            inner: Arc::new(Inner {
                db,
                notifier,
                opts,
                started: AtomicBool::new(false),
                running: tokio::sync::Mutex::new(()),
                last_manual: std::sync::Mutex::new(None),
                waiting_since: std::sync::Mutex::new(None),
            }),
        }
    }

    /// Starts the scheduler (once). Needs a Tokio runtime. Does nothing
    /// while the `recall` switch is off.
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let first = 300_000 + jitter(120_000);
            tokio::time::sleep(Duration::from_millis(first.max(0) as u64)).await;
            loop {
                match this.tick_at(manualhive_db::now_ms()).await {
                    Ok(Some(r)) => tracing::info!(
                        new_suggestions = r.new_suggestions,
                        errors = r.sources.iter().filter(|s| s.error.is_some()).count(),
                        "recall check ran"
                    ),
                    Ok(None) | Err(RunError::Disabled | RunError::Busy) => {}
                    Err(e) => tracing::warn!("recall check failed: {e}"),
                }
                tokio::time::sleep(TICK).await;
            }
        });
    }

    /// Whether a run is in progress.
    pub fn is_running(&self) -> bool {
        self.inner.running.try_lock().is_err()
    }

    /// Whether a due run waits for document processing to finish.
    pub fn is_waiting(&self) -> bool {
        self.inner
            .waiting_since
            .lock()
            .expect("waiting lock")
            .is_some()
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&manualhive_db::rusqlite::Connection) -> manualhive_db::Result<T>
        + Send
        + 'static,
    ) -> Result<T, RunError> {
        let db = self.inner.db.clone();
        tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            f(&conn)
        })
        .await
        .map_err(|e| RunError::Internal(e.to_string()))?
        .map_err(RunError::from)
    }

    async fn switched_on(&self) -> Result<bool, RunError> {
        self.blocking(|c| outbound::feature_enabled(c, RECALL))
            .await
    }

    /// The scheduler's tick: runs when the switch is on, a run is due and
    /// no documents are being processed, or anyway once it is more than
    /// [`MAX_WAIT_MS`] late (a library that is never idle still gets its
    /// weekly check). `None`: nothing to do.
    pub async fn tick_at(&self, now_ms: i64) -> Result<Option<RunReport>, RunError> {
        let (on, state, busy) = self
            .blocking(move |c| {
                Ok((
                    outbound::feature_enabled(c, RECALL)?,
                    recalls::state(c)?,
                    recalls::heavy_work_pending(c, now_ms)?,
                ))
            })
            .await?;
        if !on || state.next_run_at.is_some_and(|t| t > now_ms) {
            *self.inner.waiting_since.lock().expect("waiting lock") = None;
            return Ok(None);
        }
        if busy {
            let since = *self
                .inner
                .waiting_since
                .lock()
                .expect("waiting lock")
                .get_or_insert(now_ms);
            let due = state.next_run_at.unwrap_or(since).min(since);
            if now_ms - due <= MAX_WAIT_MS {
                tracing::debug!("recall check waits for document processing");
                return Ok(None);
            }
            tracing::info!("recall check runs despite document processing (long overdue)");
        }
        let result = self.run_at(now_ms, None).await;
        *self.inner.waiting_since.lock().expect("waiting lock") = None;
        result.map(Some)
    }

    /// "Check now" (admins): starts a run in the background. Refused while
    /// the switch is off, while a run is in progress and within
    /// [`MANUAL_GAP`] of the last one (the stored last run counts too, so
    /// a restart does not reset the limit).
    pub async fn request(&self, user_id: i64) -> Result<(), RunError> {
        let (on, last_run) = self
            .blocking(|c| {
                Ok((
                    outbound::feature_enabled(c, RECALL)?,
                    recalls::state(c)?.last_run_at,
                ))
            })
            .await?;
        if !on {
            return Err(RunError::Disabled);
        }
        if self.is_running() {
            return Err(RunError::Busy);
        }
        if let Some(at) = last_run {
            let gap = self.inner.opts.manual_gap.as_millis() as i64;
            let since = manualhive_db::now_ms() - at;
            if (0..gap).contains(&since) {
                return Err(RunError::TooSoon(Duration::from_millis(
                    (gap - since) as u64,
                )));
            }
        }
        {
            let mut last = self.inner.last_manual.lock().expect("manual lock");
            if let Some(at) = *last {
                let since = at.elapsed();
                if since < self.inner.opts.manual_gap {
                    return Err(RunError::TooSoon(self.inner.opts.manual_gap - since));
                }
            }
            *last = Some(Instant::now());
        }
        let this = self.clone();
        tokio::spawn(async move {
            match this.run_at(manualhive_db::now_ms(), Some(user_id)).await {
                Ok(r) => tracing::info!(new_suggestions = r.new_suggestions, "recall check ran"),
                Err(e) => tracing::warn!("recall check failed: {e}"),
            }
        });
        Ok(())
    }

    /// One full run now (downloads, matching, notifications).
    pub async fn run_now(&self) -> Result<RunReport, RunError> {
        self.run_at(manualhive_db::now_ms(), None).await
    }

    async fn run_at(&self, now_ms: i64, user_id: Option<i64>) -> Result<RunReport, RunError> {
        let _guard = self.inner.running.try_lock().map_err(|_| RunError::Busy)?;
        let (on, settings, allow_private) = self
            .blocking(|c| {
                Ok((
                    outbound::feature_enabled(c, RECALL)?,
                    recalls::settings(c)?,
                    outbound::allow_private(c)?,
                ))
            })
            .await?;
        if !on {
            return Err(RunError::Disabled);
        }
        let ledger = Ledger {
            db: self.inner.db.clone(),
            feature: RECALL,
            user_id,
        };
        let today = now_ms.div_euclid(DAY_MS);
        let mut report = RunReport::default();
        let mut first = true;
        for source in Source::ALL {
            if !settings.enabled(source) {
                continue;
            }
            let attempt_at = manualhive_db::now_ms();
            let result = match source {
                Source::Cpsc => {
                    self.run_cpsc(&ledger, allow_private, today, &mut first)
                        .await
                }
                Source::SafetyGate => {
                    self.run_safety_gate(&ledger, allow_private, today, &mut first)
                        .await
                }
            };
            let (read, error) = match result {
                Ok(n) => (n, None),
                Err((n, Failed(m))) => (n, Some(m)),
            };
            let err = error.clone();
            self.blocking(move |c| {
                let mut s = recalls::state(c)?;
                let st = s.source_mut(source);
                st.last_attempt_at = Some(attempt_at);
                st.last_error = err.clone();
                if err.is_none() {
                    st.last_success_at = Some(manualhive_db::now_ms());
                    st.last_count = read as i64;
                }
                recalls::set_state(c, &s)
            })
            .await?;
            if let Some(e) = &error {
                tracing::warn!(source = source.as_str(), "recall source unavailable: {e}");
            }
            report.sources.push(SourceReport {
                source,
                read,
                error,
            });
        }
        let (new, notified) = self.match_all(today).await?;
        report.new_suggestions = new;
        report.notified = notified;
        if notified > 0 {
            self.inner.notifier.wake();
        }
        let next = now_ms + INTERVAL_MS + jitter(6 * 3600 * 1000);
        self.blocking(move |c| {
            let mut s: RecallState = recalls::state(c)?;
            s.last_run_at = Some(now_ms);
            s.next_run_at = Some(next);
            recalls::set_state(c, &s)
        })
        .await?;
        Ok(report)
    }

    /// Waits for the request gap (not before the first request of a run)
    /// and checks the switch is still on.
    async fn before_request(&self, first: &mut bool) -> Result<(), Failed> {
        if !*first {
            tokio::time::sleep(self.inner.opts.gap).await;
        }
        *first = false;
        match self.switched_on().await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Failed("the recall check was switched off".into())),
            Err(e) => Err(Failed(e.to_string())),
        }
    }

    /// One GET under the outbound rules; non-200 answers are errors.
    async fn get(
        &self,
        ledger: &Ledger,
        allow_private: bool,
        url: Url,
        accept: &'static str,
        max_bytes: u64,
    ) -> Result<Vec<u8>, Failed> {
        let policy = Policy {
            allow_private,
            allow_aggregators: true,
            max_bytes,
            total_timeout: self.inner.opts.timeout,
        };
        let mut req = fetch::Request::new(accept, max_bytes, true);
        req.check = self.inner.opts.check;
        req.agent = Some(user_agent());
        let origin = url.origin();
        req.trusted = self
            .inner
            .opts
            .trusted
            .iter()
            .find(|o| **o == origin)
            .cloned();
        let host = url.host_str().unwrap_or("").to_owned();
        let read = fetch::read(ledger, &policy, url.clone(), &req)
            .await
            .map_err(|e| {
                let msg = match e {
                    fetch::FetchError::Timeout => format!(
                        "{host} did not answer within {} s",
                        self.inner.opts.timeout.as_secs()
                    ),
                    fetch::FetchError::TooLarge(limit) => {
                        format!("{host} sent more than {} MiB", limit / (1024 * 1024))
                    }
                    other => other.to_string(),
                };
                Failed(crate::notify::send::scrub(&msg, None, Some(&url)))
            })?;
        if read.status != 200 {
            return Err(Failed(format!("{host} answered HTTP {}", read.status)));
        }
        Ok(read.body)
    }

    async fn store(&self, source: Source, items: Vec<NewRecall>) -> Result<usize, Failed> {
        self.blocking(move |c| {
            let tx = c.unchecked_transaction()?;
            let mut n = 0;
            for r in &items {
                // A record the database refuses is skipped, not fatal.
                if recalls::upsert(&tx, source, r).is_ok() {
                    n += 1;
                }
            }
            tx.commit()?;
            Ok(n)
        })
        .await
        .map_err(|e| Failed(e.to_string()))
    }

    async fn run_cpsc(
        &self,
        ledger: &Ledger,
        allow_private: bool,
        today: i64,
        first: &mut bool,
    ) -> Result<usize, (usize, Failed)> {
        let state = self
            .blocking(recalls::state)
            .await
            .map_err(|e| (0, Failed(e.to_string())))?;
        let mut start = match state.cpsc.read_until.as_deref().and_then(day_number) {
            Some(d) => (d - CPSC_OVERLAP_DAYS).max(today - CPSC_BACKFILL_DAYS),
            None => today - CPSC_BACKFILL_DAYS,
        };
        let mut total = 0;
        while start <= today {
            let end = (start + CPSC_WINDOW_DAYS - 1).min(today);
            self.before_request(first).await.map_err(|f| (total, f))?;
            let mut url = self.inner.opts.cpsc_url.clone();
            url.set_query(Some(&cpsc::query(&date_of_day(start), &date_of_day(end))));
            let body = self
                .get(
                    ledger,
                    allow_private,
                    url,
                    "application/json",
                    CPSC_MAX_BYTES,
                )
                .await
                .map_err(|f| (total, f))?;
            let items = cpsc::parse(&body).map_err(|e| (total, Failed(e.0)))?;
            drop(body);
            total += self
                .store(Source::Cpsc, items)
                .await
                .map_err(|f| (total, f))?;
            let until = date_of_day(end);
            self.blocking(move |c| {
                let mut s = recalls::state(c)?;
                s.cpsc.read_until = Some(until);
                recalls::set_state(c, &s)
            })
            .await
            .map_err(|e| (total, Failed(e.to_string())))?;
            start = end + 1;
        }
        Ok(total)
    }

    async fn run_safety_gate(
        &self,
        ledger: &Ledger,
        allow_private: bool,
        today: i64,
        first: &mut bool,
    ) -> Result<usize, (usize, Failed)> {
        let base = self.inner.opts.safety_gate_url.clone();
        let with_path = |path: &str, query: Option<&str>| {
            let mut u = base.clone();
            let p = format!("{}{path}", base.path().trim_end_matches('/'));
            u.set_path(&p);
            u.set_query(query);
            u
        };
        self.before_request(first).await.map_err(|f| (0, f))?;
        let body = self
            .get(
                ledger,
                allow_private,
                with_path(safety_gate::LIST_PATH, None),
                "application/xml, text/xml",
                SAFETY_GATE_LIST_MAX_BYTES,
            )
            .await
            .map_err(|f| (0, f))?;
        let reports = safety_gate::parse_list(&body).map_err(|e| (0, Failed(e.0)))?;
        drop(body);
        let oldest = today - SAFETY_GATE_BACKFILL_DAYS;
        let mut due: Vec<safety_gate::Report> = Vec::new();
        for r in reports {
            let Some(day) = r.published.as_deref().and_then(day_number) else {
                continue;
            };
            if day < oldest || day > today + 7 {
                continue;
            }
            let id = r.id.clone();
            let seen = self
                .blocking(move |c| recalls::report(c, &id))
                .await
                .map_err(|e| (0, Failed(e.to_string())))?;
            match seen {
                Some((state, _)) if state == "done" => {}
                Some((_, attempts)) if attempts >= SAFETY_GATE_MAX_ATTEMPTS => {}
                _ => due.push(r),
            }
        }
        // Oldest first, so an interrupted backfill resumes where it was.
        due.sort_by(|a, b| a.published.cmp(&b.published).then(a.id.cmp(&b.id)));
        due.truncate(SAFETY_GATE_MAX_REPORTS);
        let mut total = 0;
        for r in due {
            self.before_request(first).await.map_err(|f| (total, f))?;
            let (path, query) = safety_gate::detail_path(&r.id);
            let got = self
                .get(
                    ledger,
                    allow_private,
                    with_path(&path, Some(&query)),
                    "application/xml, text/xml",
                    SAFETY_GATE_DETAIL_MAX_BYTES,
                )
                .await
                .and_then(|body| safety_gate::parse_detail(&body).map_err(|e| Failed(e.0)));
            let (id, published) = (r.id.clone(), r.published.clone());
            match got {
                Ok(items) => {
                    total += self
                        .store(Source::SafetyGate, items)
                        .await
                        .map_err(|f| (total, f))?;
                    self.blocking(move |c| {
                        recalls::mark_report(c, &id, published.as_deref(), None)
                    })
                    .await
                    .map_err(|e| (total, Failed(e.to_string())))?;
                }
                Err(Failed(msg)) => {
                    let m = msg.clone();
                    self.blocking(move |c| {
                        recalls::mark_report(c, &id, published.as_deref(), Some(&m))
                    })
                    .await
                    .map_err(|e| (total, Failed(e.to_string())))?;
                    // No retry storm: the rest waits for the next run.
                    return Err((total, Failed(msg)));
                }
            }
        }
        Ok(total)
    }

    /// Matches every device with every stored notice, records the result
    /// and queues notifications for new suggestions. Returns (new
    /// suggestions, notifications queued). No network.
    pub async fn match_all(&self, today: i64) -> Result<(usize, usize), RunError> {
        self.blocking(move |c| {
            let devices = recalls::match_devices(c)?;
            let keys: Vec<(i64, DeviceKey)> = devices
                .iter()
                .map(|d| {
                    (
                        d.id,
                        DeviceKey::new(
                            d.brand_key.as_deref(),
                            &d.brand_aliases,
                            d.model.as_deref(),
                            &d.barcodes,
                            d.purchase_date.as_deref(),
                        ),
                    )
                })
                .collect();
            let mut found: Vec<Found> = Vec::new();
            if !keys.is_empty() {
                recalls::for_each(c, |r| {
                    let p = Prepared::new(&RecallFields {
                        title: &r.title,
                        brand: &r.brand,
                        product: &r.product,
                        model: &r.model,
                        details: &r.details,
                        barcodes: &r.barcodes,
                        date: r.recall_date.as_deref(),
                    });
                    for (id, k) in &keys {
                        if found.len() >= MAX_MATCHES {
                            return;
                        }
                        if let Some(m) = p.matches(k) {
                            found.push(Found {
                                device_id: *id,
                                recall_id: r.id,
                                found: m,
                            });
                        }
                    }
                })?;
            }
            let tx = c.unchecked_transaction()?;
            let new = recalls::record_matches(&tx, &found)?;
            let mut notified = 0;
            for n in &new {
                let v = recalls::get(&tx, n.match_id)?;
                let e = Event::recall_suggested(&RecallSuggested {
                    match_id: v.id,
                    device_id: v.device_id,
                    device_name: &v.device_name,
                    recall_id: v.recall.id,
                    title: &v.recall.title,
                    source: v.recall.attribution,
                    url: v.recall.url.as_deref(),
                    confidence: v.confidence.as_str(),
                });
                if notify::enqueue(&tx, &e)? > 0 {
                    notified += 1;
                }
            }
            recalls::prune(&tx, &date_of_day(today))?;
            tx.commit()?;
            Ok((new.len(), notified))
        })
        .await
    }
}
