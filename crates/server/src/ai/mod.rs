//! The AI provider layer: a provider trait with three adapters
//! (OpenAI-compatible, native Ollama, Anthropic), the shared client
//! ([`Client`]: timeouts, retries with backoff, cancellation, ledger,
//! output validation) and the persistent job queue ([`queue`]).
//!
//! AI is off by default (outbound switch `ai`) and never required. While
//! it is off, nothing here runs: no worker task is spawned and no HTTP
//! client is built (a [`Client`] is only made for a call, and calls refuse
//! to start while AI is off). Providers are admin-configured origins
//! (home-network addresses allowed for exactly that origin, no redirects
//! followed, keys only in headers and scrubbed from every message), and
//! every call is in the outbound ledger (`ai`) and the AI usage ledger
//! (`ai_usage`, with tokens).
//!
//! Model output is untrusted: stop reasons are checked first (refusals and
//! cut-off answers are errors), JSON is validated against its schema
//! ([`schema`]), and nothing a model says is executed.

pub mod anthropic;
pub mod ask;
pub mod cheat;
pub mod client;
pub mod embed;
pub mod extract;
pub mod figures;
pub mod grounding;
pub mod hardware;
pub mod held;
pub mod ingest;
pub mod network;
pub mod ollama;
pub mod openai;
pub mod probe;
pub mod protocol;
pub mod queue;
pub mod schema;
pub mod smart;
pub mod types;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use manualhive_db::Database;
use manualhive_db::ai::{self as store, Role};
use manualhive_db::outbound;
use tokio_util::sync::CancellationToken;

pub use client::{Client, ModelInfo, Scope};
pub use types::{
    AiError, ChatRequest, ChatResponse, Embeddings, Image, JsonSchema, Message, Speaker, Stop,
    Usage,
};

use crate::fetch::{self, AddrCheck};

/// The feature name of the "Test connection" calls (no feature switch).
pub const TEST_FEATURE: &str = "test";
/// The feature name of the setup probe's calls (no feature switch).
pub const PROBE_FEATURE: &str = "probe";

/// Timeouts, retries and the address policy (tests shorten them).
#[derive(Debug, Clone)]
pub struct Tuning {
    pub check: AddrCheck,
    /// Retries of one call (rate limit, overload, server or network error).
    pub retries: u32,
    /// First retry wait; doubles each retry.
    pub retry_base: Duration,
    /// Longest wait between retries (also caps `Retry-After`).
    pub max_retry_wait: Duration,
    pub chat_timeout: Duration,
    pub stream_timeout: Duration,
    pub embed_timeout: Duration,
    pub models_timeout: Duration,
    /// Waits before a failed job runs again (by attempt; the last repeats).
    pub job_backoff: Vec<Duration>,
    /// How long the idle worker sleeps before it looks again (it is also
    /// woken by new jobs and setting changes).
    pub idle_wait: Duration,
    /// Where hardware detection reads `proc/` and `sys/` (tests: fixtures).
    pub hardware_root: PathBuf,
    /// The CPU architecture detection reports (tests: the fixture's).
    pub hardware_arch: String,
    /// Longest a speed probe may take, warm-up and retries included
    /// ([`probe::MAX_PROBE_TIME`]).
    pub probe_cap: Duration,
    /// How often the idle worker looks for pages to chunk and embed
    /// ([`embed::plan`]) while the `embeddings` feature is on.
    pub embed_plan_every: Duration,
    /// Longest a search waits for a search-time AI call (embedding the
    /// query, reranking); no retries. Search then uses BM25 alone.
    pub search_timeout: Duration,
    /// Longest an Ask answer waits for a free slot.
    pub ask_slot_wait: Duration,
    /// Longest "Delete all AI data" waits for AI work to stop before it
    /// gives up ([`WipeError::StillStopping`]).
    pub wipe_wait: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            check: fetch::check_ip,
            retries: 2,
            retry_base: Duration::from_secs(2),
            max_retry_wait: Duration::from_secs(30),
            chat_timeout: Duration::from_secs(180),
            stream_timeout: Duration::from_secs(300),
            embed_timeout: Duration::from_secs(60),
            models_timeout: Duration::from_secs(20),
            job_backoff: vec![
                Duration::from_secs(60),
                Duration::from_secs(600),
                Duration::from_secs(3600),
            ],
            idle_wait: Duration::from_secs(60),
            hardware_root: PathBuf::from("/"),
            hardware_arch: std::env::consts::ARCH.to_owned(),
            probe_cap: probe::MAX_PROBE_TIME,
            embed_plan_every: Duration::from_secs(15),
            search_timeout: Duration::from_millis(2000),
            ask_slot_wait: ask::SLOT_WAIT,
            wipe_wait: Duration::from_secs(10),
        }
    }
}

/// A running job: its feature and the token that stops it.
struct Running {
    feature: String,
    cancel: CancellationToken,
}

/// The AI layer's handle (in [`crate::AppState`]). Cheap to clone; holds
/// no thread, task or connection until AI is switched on.
#[derive(Clone)]
pub struct Ai {
    inner: Arc<Inner>,
}

/// Counts one [`Ai::db_task`] while it lives.
struct DbTaskSlot(Ai);

impl DbTaskSlot {
    fn new(ai: Ai) -> Self {
        ai.inner.db_tasks.fetch_add(1, Ordering::SeqCst);
        DbTaskSlot(ai)
    }
}

impl Drop for DbTaskSlot {
    fn drop(&mut self) {
        self.0.inner.db_tasks.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Counts one Ask question from its admission to its last log write
/// ([`Ai::ask_guard`]) while it lives.
pub struct AskGuard(Ai);

impl Drop for AskGuard {
    fn drop(&mut self) {
        self.0.inner.asks.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Why "Delete all AI data" deleted nothing.
#[derive(Debug, thiserror::Error)]
pub enum WipeError {
    /// Another delete is running.
    #[error("all AI data is being deleted already")]
    Running,
    /// AI work (a job, an answer or an AI write) did not stop in time
    /// (409 `still_stopping`).
    #[error("AI work is still stopping; nothing was deleted. Try again in a minute.")]
    StillStopping,
    #[error(transparent)]
    Db(#[from] manualhive_db::DbError),
}

struct Inner {
    db: Database,
    tuning: RwLock<Tuning>,
    /// The worker task runs.
    worker: AtomicBool,
    /// The server is shutting down: no worker starts any more.
    closed: AtomicBool,
    wake: tokio::sync::Notify,
    running: Mutex<HashMap<i64, Running>>,
    handlers: Mutex<HashMap<String, queue::Handler>>,
    /// Clients built (each call builds one).
    clients: AtomicUsize,
    /// Jobs running right now.
    active: AtomicUsize,
    /// AI database writes under way ([`Ai::db_task`]).
    db_tasks: AtomicUsize,
    /// Ask questions being answered, from admission to their last log
    /// write ([`Ai::ask_guard`]).
    asks: AtomicUsize,
    /// Providers and models that rejected a JSON schema (see
    /// [`Client::chat_json`]).
    schema_refused: Mutex<HashSet<client::SchemaKey>>,
    /// Search-time embedding: recent query vectors and the failure pause
    /// ([`embed`]). Empty until hybrid search is used.
    semantic: embed::SearchState,
    /// When the AI ingest work was last planned ([`ingest::plan`]).
    ingest_plan: ingest::PlanState,
    /// When smart import and extraction were last planned ([`smart::plan_if_due`]).
    suggest_plan: ingest::PlanState,
    /// The document pipeline (its files and PDFium), for figure detection
    /// and crops ([`figures`]); attached by [`crate::AppState::new`].
    ingest: std::sync::OnceLock<Arc<manualhive_ingest::Ingest>>,
    /// Ask answers in flight.
    ask_gate: Arc<ask::Gate>,
    /// "Delete all AI data" is running: no job is claimed and no client
    /// is built until it is done.
    wiping: AtomicBool,
    /// When the AI ledgers were last pruned (ms; [`Ai::prune_ledgers`]).
    last_prune: AtomicI64,
}

impl std::fmt::Debug for Ai {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ai")
            .field("worker", &self.worker_running())
            .finish_non_exhaustive()
    }
}

impl Ai {
    pub fn new(db: Database) -> Self {
        let ai = Ai {
            inner: Arc::new(Inner {
                db,
                tuning: RwLock::new(Tuning::default()),
                worker: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                wake: tokio::sync::Notify::new(),
                running: Mutex::new(HashMap::new()),
                handlers: Mutex::new(HashMap::new()),
                clients: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
                db_tasks: AtomicUsize::new(0),
                asks: AtomicUsize::new(0),
                schema_refused: Mutex::new(HashSet::new()),
                semantic: embed::SearchState::default(),
                ingest_plan: ingest::PlanState::default(),
                suggest_plan: ingest::PlanState::default(),
                ingest: std::sync::OnceLock::new(),
                ask_gate: Arc::new(ask::Gate::default()),
                wiping: AtomicBool::new(false),
                last_prune: AtomicI64::new(0),
            }),
        };
        queue::register_builtin(&ai);
        embed::register(&ai);
        ingest::register(&ai);
        figures::register(&ai);
        smart::register(&ai);
        extract::register(&ai);
        cheat::register(&ai);
        ai
    }

    /// Gives the AI layer the document pipeline (figure detection reads
    /// the documents' files). Without it no figure is detected.
    pub fn attach_ingest(&self, ingest: Arc<manualhive_ingest::Ingest>) {
        let _ = self.inner.ingest.set(ingest);
    }

    pub(crate) fn pipeline(&self) -> Option<Arc<manualhive_ingest::Ingest>> {
        self.inner.ingest.get().cloned()
    }

    /// Who is answering an Ask question now.
    pub fn ask_gate(&self) -> &Arc<ask::Gate> {
        &self.inner.ask_gate
    }

    pub fn db(&self) -> &Database {
        &self.inner.db
    }

    pub fn tuning(&self) -> Tuning {
        self.inner
            .tuning
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the timeouts, retries and address policy (tests).
    pub fn set_tuning(&self, t: Tuning) {
        *self
            .inner
            .tuning
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = t;
    }

    pub(crate) fn schema_refused(&self, key: &client::SchemaKey) -> bool {
        self.inner
            .schema_refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(key)
    }

    pub(crate) fn remember_schema_refused(&self, key: client::SchemaKey) {
        let mut set = self
            .inner
            .schema_refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A household has a handful of models; never let it grow unbounded.
        if set.len() >= 256 {
            set.clear();
        }
        set.insert(key);
    }

    /// How many provider clients were built so far (0 while AI was off).
    pub fn clients_built(&self) -> usize {
        self.inner.clients.load(Ordering::SeqCst)
    }

    /// Whether the queue worker task runs (only while AI is on).
    pub fn worker_running(&self) -> bool {
        self.inner.worker.load(Ordering::SeqCst)
    }

    /// A client for `role` (the model chosen for it): refuses while AI or
    /// the scope's feature is switched off or no model is configured.
    /// A job's client (scope with a job id) also refuses once today's
    /// budget is used up ([`AiError::BudgetExhausted`]; its calls check it
    /// again each time).
    pub async fn client(&self, role: Role, scope: Scope) -> Result<Client, AiError> {
        self.refuse_while_wiping()?;
        if self.over_budget(scope.job_id.is_some()).await {
            return Err(AiError::BudgetExhausted);
        }
        let feature = scope.feature.clone();
        let db = self.inner.db.clone();
        let (provider, key, model) = tokio::task::spawn_blocking(move || {
            let conn = db.connect().map_err(|e| AiError::Invalid(e.to_string()))?;
            let dberr = |e: manualhive_db::DbError| AiError::Invalid(e.to_string());
            if !outbound::feature_enabled(&conn, outbound::AI).map_err(dberr)? {
                return Err(AiError::Disabled("AI is switched off (Manage › AI)".into()));
            }
            let s = store::get_settings(&conn).map_err(dberr)?;
            if feature != TEST_FEATURE && !s.feature_on(&feature) {
                return Err(AiError::Disabled(format!(
                    "the AI feature {feature} is switched off (Manage › AI)"
                )));
            }
            let rm = s.roles.get(role).cloned().ok_or_else(|| {
                AiError::NotConfigured(format!(
                    "no {} model is chosen (Manage › AI)",
                    role.as_str()
                ))
            })?;
            let provider = store::provider(&conn, rm.provider_id).map_err(dberr)?;
            let key = store::api_key(&conn, rm.provider_id).map_err(dberr)?;
            Ok((provider, key, rm.model))
        })
        .await
        .map_err(|e| AiError::Invalid(format!("AI settings task failed: {e}")))??;
        self.build(provider, key, model, scope)
    }

    /// Whether today's queue budget or this month's hard cap is used up
    /// (an unreadable budget counts as used up: queued work waits rather
    /// than overspends).
    pub async fn budget_exhausted(&self) -> bool {
        self.over_budget(true).await
    }

    /// Whether a call may not be made for the budget: this month's hard cap
    /// (every call) and, for a queued job's call (`job`), today's
    /// queue budget. Unreadable counts as used up.
    pub async fn over_budget(&self, job: bool) -> bool {
        let db = self.inner.db.clone();
        tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            let s = store::get_settings(&conn)?;
            let b = queue::budget_status(&conn, &s)?;
            Ok::<_, manualhive_db::DbError>(b.monthly_reached || (job && b.exhausted))
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(true)
    }

    /// Runs `f` with a database connection on a blocking thread, for AI
    /// work that writes AI data (job handlers). Refused while "Delete all
    /// AI data" runs, and counted until `f` has returned, even when the
    /// caller's future is dropped (a cancelled job whose write is already
    /// under way): the delete waits for it or deletes nothing.
    /// `what` names the work in errors.
    pub async fn db_task<T: Send + 'static>(
        &self,
        what: &'static str,
        f: impl FnOnce(&mut manualhive_db::rusqlite::Connection) -> Result<T, manualhive_db::DbError>
        + Send
        + 'static,
    ) -> Result<T, AiError> {
        // Counted before the wipe flag is read; the delete sets the flag
        // before it reads the count: one of them sees the other.
        let slot = DbTaskSlot::new(self.clone());
        self.refuse_while_wiping()?;
        let db = self.inner.db.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let mut conn = db.connect()?;
            f(&mut conn)
        })
        .await
        .map_err(|e| AiError::Invalid(format!("{what} task failed: {e}")))?
        .map_err(|e| AiError::Invalid(e.to_string()))
    }

    /// Admits one Ask question: refused while "Delete all AI data" runs,
    /// otherwise counted until the guard is dropped, so the delete waits for
    /// the question's log writes (or deletes nothing) and no `ai_answers`
    /// row lands after the wipe. Hold it from
    /// before the question is read to after its answer is logged.
    pub fn ask_guard(&self) -> Result<AskGuard, AiError> {
        // Counted before the wipe flag is read; the delete sets the flag
        // before it reads the count: one of them sees the other.
        self.inner.asks.fetch_add(1, Ordering::SeqCst);
        let guard = AskGuard(self.clone());
        self.refuse_while_wiping()?;
        Ok(guard)
    }

    fn refuse_while_wiping(&self) -> Result<(), AiError> {
        if self.inner.wiping.load(Ordering::SeqCst) {
            return Err(AiError::Disabled(
                "all AI data is being deleted; try again in a moment".into(),
            ));
        }
        Ok(())
    }

    /// Whether "Delete all AI data" is running.
    pub fn wiping(&self) -> bool {
        self.inner.wiping.load(Ordering::SeqCst)
    }

    /// Deletes the AI ledger rows older than the retention: at most
    /// once an hour unless `force`.
    pub async fn prune_ledgers(&self, force: bool) {
        let now = manualhive_db::now_ms();
        let last = self.inner.last_prune.load(Ordering::SeqCst);
        if !force && now - last < 3_600_000 {
            return;
        }
        self.inner.last_prune.store(now, Ordering::SeqCst);
        let db = self.inner.db.clone();
        let res = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            let s = store::get_settings(&conn)?;
            store::prune_ledgers(&conn, s.retention(), now)
        })
        .await;
        match res {
            Ok(Ok(p)) if p.usage + p.outbound + p.answers > 0 => tracing::info!(
                usage = p.usage,
                outbound = p.outbound,
                answers = p.answers,
                "old AI ledger rows deleted"
            ),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!("cannot prune the AI ledgers: {e}"),
            Err(e) => tracing::warn!("AI ledger pruning failed: {e}"),
        }
    }

    /// "Delete all AI data": stops the queue and every answer being
    /// written, waits (at most `wait`) for running jobs, answers and AI
    /// writes to stop (still running then: nothing is deleted,
    /// [`WipeError::StillStopping`]), then
    /// deletes the AI data in one transaction
    /// ([`store::delete_all_data`]). Settings, providers, documents and
    /// confirmed data stay; the AI switch is not changed (AI that stays on
    /// starts over in the background).
    pub async fn delete_all_data(&self, wait: Duration) -> Result<store::Deleted, WipeError> {
        if self.inner.wiping.swap(true, Ordering::SeqCst) {
            return Err(WipeError::Running);
        }
        self.cancel_running(|_| true);
        self.inner.ask_gate.cancel_all();
        let deadline = tokio::time::Instant::now() + wait;
        let busy = || {
            self.inner.active.load(Ordering::SeqCst) > 0
                || self.inner.db_tasks.load(Ordering::SeqCst) > 0
                || self.inner.asks.load(Ordering::SeqCst) > 0
                || !self
                    .inner
                    .running
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty()
                || self.inner.ask_gate.running() > 0
        };
        while busy() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A job or answer that ignores its cancellation could still write
        // after the wipe: delete nothing and let the admin try again once
        // it has stopped.
        if busy() {
            self.inner.wiping.store(false, Ordering::SeqCst);
            self.wake();
            return Err(WipeError::StillStopping);
        }
        let db = self.inner.db.clone();
        let res = tokio::task::spawn_blocking(move || {
            let mut conn = db.connect()?;
            let tx = conn.transaction_with_behavior(
                manualhive_db::rusqlite::TransactionBehavior::Immediate,
            )?;
            let d = store::delete_all_data(&tx)?;
            tx.commit()?;
            Ok::<_, manualhive_db::DbError>(d)
        })
        .await
        .map_err(|e| manualhive_db::DbError::Invalid(format!("AI delete task failed: {e}")));
        self.inner.semantic.reset();
        self.inner.wiping.store(false, Ordering::SeqCst);
        self.wake();
        Ok(res??)
    }

    /// A client for one provider and model (the connection test): refuses
    /// only while AI is switched off.
    pub async fn provider_client(
        &self,
        provider_id: i64,
        model: String,
        scope: Scope,
    ) -> Result<Client, AiError> {
        self.refuse_while_wiping()?;
        if self.over_budget(false).await {
            return Err(AiError::BudgetExhausted);
        }
        let db = self.inner.db.clone();
        let (provider, key) = tokio::task::spawn_blocking(move || {
            let conn = db.connect().map_err(|e| AiError::Invalid(e.to_string()))?;
            let dberr = |e: manualhive_db::DbError| AiError::Invalid(e.to_string());
            if !outbound::feature_enabled(&conn, outbound::AI).map_err(dberr)? {
                return Err(AiError::Disabled("AI is switched off (Manage › AI)".into()));
            }
            Ok((
                store::provider(&conn, provider_id).map_err(dberr)?,
                store::api_key(&conn, provider_id).map_err(dberr)?,
            ))
        })
        .await
        .map_err(|e| AiError::Invalid(format!("AI settings task failed: {e}")))??;
        self.build(provider, key, model, scope)
    }

    fn build(
        &self,
        provider: store::Provider,
        key: Option<String>,
        model: String,
        scope: Scope,
    ) -> Result<Client, AiError> {
        let base = client::base_url(provider.kind, &provider.base_url)?;
        // Also for providers saved before this rule: a key over
        // plain http:// to a host outside the home network needs an admin's
        // explicit permission, stored with the provider.
        let has_key = key.as_deref().is_some_and(|k| !k.is_empty());
        if network::key_unencrypted(&provider.base_url, has_key)
            && !provider.options.insecure_http_allowed
        {
            return Err(AiError::InsecureKey(format!(
                "the provider {} is outside your home network and uses plain http://, so its \
                 API key would travel unencrypted; edit the provider (Manage › AI) to use \
                 https:// or allow it explicitly",
                provider.name
            )));
        }
        self.inner.clients.fetch_add(1, Ordering::SeqCst);
        Ok(Client {
            ai: self.clone(),
            provider,
            key,
            base,
            model,
            scope,
            retries: None,
            timeout: None,
        })
    }

    /// At server start: puts jobs interrupted by the last stop back in the
    /// queue, then starts the worker if AI is on.
    pub async fn start(&self) {
        let db = self.inner.db.clone();
        let recovered = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            store::recover(&conn)
        })
        .await;
        match recovered {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!(jobs = n, "AI jobs interrupted by the last stop re-queued"),
            Ok(Err(e)) => tracing::warn!("cannot recover AI jobs: {e}"),
            Err(e) => tracing::warn!("AI recovery task failed: {e}"),
        }
        self.prune_ledgers(true).await;
        self.sync().await;
    }

    /// Follows the AI switch after a settings change: starts the worker
    /// when AI is on, stops it (running calls are cancelled and their jobs
    /// go back to the queue) when it is off, and wakes it either way.
    pub async fn sync(&self) {
        let db = self.inner.db.clone();
        let on = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            outbound::feature_enabled(&conn, outbound::AI)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
        self.inner.semantic.reset();
        if on {
            queue::spawn_worker(self);
        } else {
            self.cancel_running(|_| true);
        }
        self.wake();
    }

    /// Wakes the worker (new job, settings changed).
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Cancels the running jobs whose feature matches (their calls stop at
    /// the next wait). Returns how many.
    pub fn cancel_running(&self, which: impl Fn(&str) -> bool) -> usize {
        let running = self
            .inner
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut n = 0;
        for r in running.values().filter(|r| which(&r.feature)) {
            r.cancel.cancel();
            n += 1;
        }
        n
    }

    /// Waits (at most `limit`) until no job runs.
    pub async fn wait_idle(&self, limit: Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        while self.inner.active.load(Ordering::SeqCst) > 0 && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// At shutdown: no new work; running calls are cancelled and their jobs
    /// go back to the queue.
    pub fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.cancel_running(|_| true);
        self.wake();
    }
}
