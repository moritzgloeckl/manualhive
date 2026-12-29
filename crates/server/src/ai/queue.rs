//! The persistent AI job queue's worker (table `ai_jobs`, see
//! [`manualhive_db::ai`]).
//!
//! - One Tokio task, spawned only while AI is on ([`Ai::sync`]); it ends
//!   when AI is switched off. It claims the best runnable job (priority,
//!   then age) of a switched-on feature, up to the configured concurrency,
//!   and sleeps until woken (new job, settings change, a job finished) or
//!   until the next retry is due.
//! - Nothing is claimed while the queue is paused or today's budget (calls
//!   or tokens made by jobs, counted from midnight UTC) is used up.
//! - A job's handler gets a [`JobCtx`] with a cancellation token: switching
//!   its feature off cancels it (the job ends `cancelled`), switching AI
//!   off or shutting down stops it and puts it back in the queue without
//!   charging the attempt.
//! - A claim is one immediate transaction that also counts the attempt, so
//!   no two workers (or a worker and a restart) run the same job; a job
//!   finishes with one update guarded by `state = 'running'`. Jobs found
//!   `running` at start-up were interrupted and are queued again
//!   ([`manualhive_db::ai::recover`]); finished jobs are never queued again
//!   by the same key.
//! - Failures that are worth retrying (rate limits, overload, server and
//!   network errors) are queued again with backoff until `max_attempts`;
//!   others fail at once.
//!
//! - A job's calls stop when today's budget runs out mid-job
//!   ([`AiError::BudgetExhausted`]): the job goes back to the queue without
//!   charging the attempt. A handler that panics fails its job; the worker
//!   slot is given back either way.
//!
//! The embedding jobs ([`super::embed`]) are the first real users; the
//! built-in [`TEST_KIND`] job (a tiny chat call) proves the queue end to
//! end.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use manualhive_db::ai::{self as store, AiJob, AiSettings, Counts, FailOutcome, NewJob, Role};
use manualhive_db::rusqlite::TransactionBehavior;
use manualhive_db::{DbError, now_ms, outbound};
use serde::Serialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{Ai, AiError, ChatRequest, Client, Running, Scope};

/// A job kind's work: gets the job, returns the result to store.
pub type Handler = Arc<dyn Fn(JobCtx) -> BoxFuture<'static, Result<Value, AiError>> + Send + Sync>;

/// The built-in test job: one tiny chat call with the chat model.
pub const TEST_KIND: &str = "test_chat";

/// What a handler gets.
pub struct JobCtx {
    pub ai: Ai,
    pub job: AiJob,
    /// Cancelled when the job's feature or AI is switched off.
    pub cancel: CancellationToken,
}

impl JobCtx {
    /// The scope of this job's calls (its feature and id, its token).
    pub fn scope(&self) -> Scope {
        Scope {
            feature: self.job.feature.clone(),
            job_id: Some(self.job.id),
            user_id: None,
            cancel: self.cancel.clone(),
        }
    }

    /// A client for `role` in this job's scope.
    pub async fn client(&self, role: Role) -> Result<Client, AiError> {
        self.ai.client(role, self.scope()).await
    }
}

pub(super) fn register_builtin(ai: &Ai) {
    ai.register(
        TEST_KIND,
        Arc::new(|ctx: JobCtx| {
            Box::pin(async move {
                let prompt: String = ctx
                    .job
                    .payload
                    .get("prompt")
                    .and_then(Value::as_str)
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or("Reply with the single word OK.")
                    .chars()
                    .take(2000)
                    .collect();
                let client = ctx.client(Role::Chat).await?;
                let r = client.chat(&ChatRequest::user(prompt, 1024)).await?;
                Ok(json!({
                    "reply": r.text.chars().take(500).collect::<String>(),
                    "model": client.model,
                    "tokens_in": r.usage.input,
                    "tokens_out": r.usage.output,
                }))
            })
        }),
    );
}

/// Today's budget use of the queue.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BudgetStatus {
    /// 0: no limit.
    pub daily_requests: u64,
    /// 0: no limit.
    pub daily_tokens: u64,
    pub requests_today: i64,
    pub tokens_today: i64,
    /// Nothing more runs today (the daily budget or the monthly cap).
    pub exhausted: bool,
    /// The monthly hard cap for every AI call (0: no cap).
    pub monthly_requests: u64,
    pub monthly_tokens: u64,
    pub requests_month: i64,
    pub tokens_month: i64,
    /// This month's hard cap is reached: no AI call at all until the next
    /// month (UTC).
    pub monthly_reached: bool,
}

/// Whether and what the queue may run now.
#[derive(Debug, Clone)]
struct Gate {
    enabled: bool,
    paused: bool,
    features: Vec<&'static str>,
    budget: BudgetStatus,
    concurrency: usize,
}

impl Gate {
    fn open(&self) -> bool {
        self.enabled && !self.paused && !self.budget.exhausted && !self.features.is_empty()
    }
}

pub fn budget_status(
    conn: &manualhive_db::rusqlite::Connection,
    s: &AiSettings,
) -> Result<BudgetStatus, DbError> {
    let t = store::today(conn, true)?;
    let b = &s.budget;
    let req_out =
        b.daily_requests > 0 && t.requests >= i64::try_from(b.daily_requests).unwrap_or(i64::MAX);
    let tok_out =
        b.daily_tokens > 0 && t.tokens() >= i64::try_from(b.daily_tokens).unwrap_or(i64::MAX);
    let month = if b.monthly_requests > 0 || b.monthly_tokens > 0 {
        store::this_month(conn)?
    } else {
        store::Totals::default()
    };
    let monthly_reached = store::monthly_cap_reached(b, &month);
    Ok(BudgetStatus {
        daily_requests: b.daily_requests,
        daily_tokens: b.daily_tokens,
        requests_today: t.requests,
        tokens_today: t.tokens(),
        exhausted: req_out || tok_out || monthly_reached,
        monthly_requests: b.monthly_requests,
        monthly_tokens: b.monthly_tokens,
        requests_month: month.requests,
        tokens_month: month.tokens(),
        monthly_reached,
    })
}

fn gate(conn: &manualhive_db::rusqlite::Connection) -> Result<Gate, DbError> {
    let s = store::get_settings(conn)?;
    Ok(Gate {
        enabled: outbound::feature_enabled(conn, outbound::AI)?,
        paused: s.paused,
        features: s
            .all_features()
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(f, _)| f)
            .collect(),
        budget: budget_status(conn, &s)?,
        concurrency: s.budget.concurrency.clamp(1, store::MAX_CONCURRENCY) as usize,
    })
}

/// The queue at a glance.
#[derive(Debug, Clone, Serialize)]
pub struct QueueStatus {
    /// The `ai` switch.
    pub enabled: bool,
    pub paused: bool,
    pub worker_running: bool,
    pub counts: Counts,
    pub per_feature: BTreeMap<String, Counts>,
    pub budget: BudgetStatus,
}

impl Ai {
    /// Registers the handler of a job kind (replacing any earlier one).
    pub fn register(&self, kind: &str, handler: Handler) {
        self.inner
            .handlers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(kind.to_owned(), handler);
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut manualhive_db::rusqlite::Connection) -> Result<T, DbError> + Send + 'static,
    ) -> Result<T, DbError> {
        let db = self.inner.db.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = db.connect()?;
            f(&mut conn)
        })
        .await
        .map_err(|e| DbError::Invalid(format!("AI queue task failed: {e}")))?
    }

    /// Queues a job (see [`store::enqueue`]) and wakes the worker.
    pub async fn enqueue(&self, job: NewJob) -> Result<Option<i64>, DbError> {
        let id = self
            .blocking(move |conn| store::enqueue(conn, &job))
            .await?;
        if id.is_some() {
            self.wake();
        }
        Ok(id)
    }

    /// Pauses or resumes the queue. A pause lets running jobs finish.
    pub async fn set_paused(&self, paused: bool) -> Result<(), DbError> {
        self.blocking(move |conn| {
            let mut s = store::get_settings(conn)?;
            s.paused = paused;
            store::set_settings(conn, &s)
        })
        .await?;
        self.wake();
        Ok(())
    }

    pub async fn status(&self) -> Result<QueueStatus, DbError> {
        let worker_running = self.worker_running();
        self.blocking(move |conn| {
            let s = store::get_settings(conn)?;
            let (counts, per_feature) = store::counts(conn)?;
            Ok(QueueStatus {
                enabled: outbound::feature_enabled(conn, outbound::AI)?,
                paused: s.paused,
                worker_running,
                counts,
                per_feature,
                budget: budget_status(conn, &s)?,
            })
        })
        .await
    }

    /// Claims the next job if the queue may run one now, with the slot of
    /// [`Inner::active`] it runs in. The slot is taken before the wipe flag
    /// is read and before the claim commits, so "Delete all AI data" (which
    /// sets the flag, then waits for `active`) either stops this claim or
    /// waits for the job to end: a claimed job never writes after the
    /// wipe.
    async fn claim_next(&self, respect_concurrency: bool) -> Option<(AiJob, ActiveSlot)> {
        // The jobs already running (this claim's own slot not counted).
        let active = self.inner.active.fetch_add(1, Ordering::SeqCst);
        let mut slot = ActiveSlot {
            ai: self.clone(),
            ran: false,
        };
        if self.inner.closed.load(Ordering::SeqCst) || self.wiping() {
            return None;
        }
        let res = self
            .blocking(move |conn| {
                // The switches, pause and budget are read in the claim's own
                // immediate transaction: a change committed meanwhile is
                // either seen here or comes after the claim.
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let g = gate(&tx)?;
                if !g.open() || (respect_concurrency && active >= g.concurrency) {
                    return Ok(None);
                }
                let job = store::claim_in(&tx, &g.features, now_ms())?;
                tx.commit()?;
                Ok(job)
            })
            .await;
        match res {
            Ok(Some(job)) => {
                slot.ran = true;
                Some((job, slot))
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("cannot claim an AI job: {e}");
                None
            }
        }
    }

    /// Runs every job that may run now, one after the other (tests; the
    /// worker runs them concurrently). Returns how many ran.
    pub async fn run_pending(&self) -> usize {
        // Queue the planned work first, as the worker does when idle.
        super::ingest::plan(self).await;
        super::embed::plan(self).await;
        super::smart::plan(self).await;
        super::extract::plan(self).await;
        let mut n = 0;
        while let Some((job, _active)) = self.claim_next(false).await {
            self.run_job(job).await;
            n += 1;
        }
        n
    }

    /// Runs one claimed job and records how it ended.
    async fn run_job(&self, job: AiJob) {
        let id = job.id;
        let attempts = job.attempts;
        let kind = job.kind.clone();
        let cancel = CancellationToken::new();
        self.inner
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id,
                Running {
                    feature: job.feature.clone(),
                    cancel: cancel.clone(),
                },
            );
        // Leaves the running list however this ends.
        let slot = RunningSlot { ai: self, id };
        let handler = self
            .inner
            .handlers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&kind)
            .cloned();
        let res = match handler {
            None => Err(AiError::Invalid(format!(
                "no handler for AI job kind {kind}"
            ))),
            Some(h) => {
                // A panicking handler fails its job (for good) instead of
                // taking the worker slot with it.
                let ctx = JobCtx {
                    ai: self.clone(),
                    job,
                    cancel: cancel.clone(),
                };
                match std::panic::catch_unwind(AssertUnwindSafe(|| h(ctx))) {
                    Err(_) => Err(panicked()),
                    Ok(fut) => tokio::select! {
                        r = AssertUnwindSafe(fut).catch_unwind() => r.unwrap_or_else(|_| Err(panicked())),
                        () = cancel.cancelled() => Err(AiError::Cancelled),
                    },
                }
            }
        };
        drop(slot);
        let backoff = self.tuning().job_backoff;
        let outcome = self
            .blocking(move |conn| match res {
                Ok(v) => {
                    store::complete(conn, id, &v)?;
                    Ok(None)
                }
                Err(AiError::Cancelled | AiError::BudgetExhausted) => {
                    // Stopped from outside, or today's budget ran out
                    // mid-job: back in the queue, the attempt not charged.
                    store::release(conn, id)?;
                    Ok(None)
                }
                Err(e) => {
                    let retry = e.retryable().then(|| {
                        let i = usize::try_from(attempts - 1).unwrap_or(0);
                        let wait = backoff
                            .get(i)
                            .or(backoff.last())
                            .copied()
                            .unwrap_or(Duration::from_secs(60));
                        now_ms() + i64::try_from(wait.as_millis()).unwrap_or(i64::MAX / 2)
                    });
                    let msg = e.to_string();
                    let o = store::fail(conn, id, &msg, retry)?;
                    Ok(Some((o, msg)))
                }
            })
            .await;
        match outcome {
            Ok(Some((FailOutcome::Failed, msg))) => {
                tracing::warn!(job = id, kind = %kind, "AI job failed: {msg}");
            }
            Ok(Some((FailOutcome::Retry(_), msg))) => {
                tracing::info!(job = id, kind = %kind, "AI job will be retried: {msg}");
            }
            Ok(_) => {}
            Err(e) => tracing::error!(job = id, "cannot record the AI job's end: {e}"),
        }
    }
}

fn panicked() -> AiError {
    AiError::Invalid("the job's handler failed unexpectedly (panic)".into())
}

/// Removes a job from the running list when dropped.
struct RunningSlot<'a> {
    ai: &'a Ai,
    id: i64,
}

impl Drop for RunningSlot<'_> {
    fn drop(&mut self) {
        self.ai
            .inner
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Gives a worker slot back when dropped, and wakes the worker if a job
/// ran in it (`ran`; a slot reserved for a claim that found nothing does
/// not, or the idle worker would spin).
struct ActiveSlot {
    ai: Ai,
    ran: bool,
}

impl Drop for ActiveSlot {
    fn drop(&mut self) {
        self.ai.inner.active.fetch_sub(1, Ordering::SeqCst);
        if self.ran {
            self.ai.wake();
        }
    }
}

/// Starts the worker task unless it runs (or the server is closing).
pub(super) fn spawn_worker(ai: &Ai) {
    if ai.inner.closed.load(Ordering::SeqCst) || ai.inner.worker.swap(true, Ordering::SeqCst) {
        return;
    }
    let ai = ai.clone();
    tokio::spawn(async move {
        tracing::info!("AI queue worker started");
        loop {
            worker_loop(&ai).await;
            ai.inner.worker.store(false, Ordering::SeqCst);
            // Switched on again while stopping: carry on (unless another
            // worker took over).
            let on = ai
                .blocking(|conn| outbound::feature_enabled(conn, outbound::AI))
                .await;
            if ai.inner.closed.load(Ordering::SeqCst)
                || !matches!(on, Ok(true))
                || ai.inner.worker.swap(true, Ordering::SeqCst)
            {
                break;
            }
        }
        tracing::info!("AI queue worker stopped");
    });
}

async fn worker_loop(ai: &Ai) {
    loop {
        if ai.inner.closed.load(Ordering::SeqCst) {
            return;
        }
        let g = match ai.blocking(|conn| gate(conn)).await {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!("AI queue: cannot read the settings: {e}");
                tokio::time::sleep(ai.tuning().idle_wait).await;
                continue;
            }
        };
        if !g.enabled {
            return;
        }
        if g.open()
            && ai.inner.active.load(Ordering::SeqCst) < g.concurrency
            && let Some((job, active)) = ai.claim_next(true).await
        {
            let worker = ai.clone();
            tokio::spawn(async move {
                // Frees the slot even if the job's task ends abnormally.
                let _active = active;
                worker.run_job(job).await;
            });
            continue;
        }
        // Idle: queue the embedding work that is due (cheap; at most every
        // few seconds).
        if g.open() && g.features.contains(&super::ingest::FEATURE) {
            super::ingest::plan_if_due(ai).await;
        }
        if g.open() && g.features.contains(&super::embed::FEATURE) {
            super::embed::plan_if_due(ai).await;
        }
        if g.open()
            && (g.features.contains(&super::smart::FEATURE)
                || g.features.contains(&super::extract::FEATURE))
        {
            super::smart::plan_if_due(ai).await;
        }
        // Sleep until woken, the next retry is due, or the idle wait ends.
        let idle = ai.tuning().idle_wait;
        let features = g.features.clone();
        let busy = ai.inner.active.load(Ordering::SeqCst) >= g.concurrency;
        let next = if g.open() && !busy {
            ai.blocking(move |conn| store::next_run_after(conn, &features))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        // While embeddings or ingest are on, look for new pages regularly.
        let planning = g.features.contains(&super::embed::FEATURE)
            || g.features.contains(&super::ingest::FEATURE)
            || g.features.contains(&super::smart::FEATURE)
            || g.features.contains(&super::extract::FEATURE);
        let idle = if g.open() && planning {
            idle.min(ai.tuning().embed_plan_every)
        } else {
            idle
        };
        let wait = next
            .map(|at| Duration::from_millis(u64::try_from(at - now_ms()).unwrap_or(0)))
            .map_or(idle, |d| d.min(idle))
            .max(Duration::from_millis(50));
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = ai.inner.wake.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An AI layer with AI and `ingest` on and one queued `ingest` job.
    fn ai_with_a_job() -> (tempfile::TempDir, Ai) {
        let dir = tempfile::tempdir().unwrap();
        let db = manualhive_db::Database::open_in_dir(dir.path()).unwrap();
        {
            let conn = db.connect().unwrap();
            outbound::set_features(&conn, &[(outbound::AI.to_owned(), true)]).unwrap();
            let mut s = store::get_settings(&conn).unwrap();
            s.features.insert("ingest".into(), true);
            store::set_settings(&conn, &s).unwrap();
            store::enqueue(
                &conn,
                &store::NewJob {
                    kind: "test".into(),
                    feature: "ingest".into(),
                    dedupe_key: "k".into(),
                    payload: serde_json::json!({}),
                    priority: 0,
                    max_attempts: 1,
                },
            )
            .unwrap();
        }
        (dir, Ai::new(db))
    }

    /// A claim holds its `active` slot from before the wipe flag
    /// is read until the job ends, so "Delete all AI data" (flag first,
    /// then `active`) either stops the claim or waits for the job.
    #[tokio::test]
    async fn a_claim_reserves_its_slot_before_it_commits() {
        let (_dir, ai) = ai_with_a_job();
        // While wiping: nothing is claimed and the reserved slot is freed.
        ai.inner.wiping.store(true, Ordering::SeqCst);
        assert!(ai.claim_next(true).await.is_none());
        assert_eq!(ai.inner.active.load(Ordering::SeqCst), 0);
        ai.inner.wiping.store(false, Ordering::SeqCst);
        // A claimed job is counted from the claim on.
        let (job, slot) = ai.claim_next(true).await.expect("the job is claimed");
        assert_eq!(job.kind, "test");
        assert_eq!(ai.inner.active.load(Ordering::SeqCst), 1);
        // Nothing more to claim: the reservation is given back.
        assert!(ai.claim_next(false).await.is_none());
        assert_eq!(ai.inner.active.load(Ordering::SeqCst), 1);
        drop(slot);
        assert_eq!(ai.inner.active.load(Ordering::SeqCst), 0);
    }
}
