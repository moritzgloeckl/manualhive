//! The persistent job queue (table `jobs`).
//!
//! A job targets a document and optionally one page; `kind` names the
//! pipeline stage (see `manualhive_ingest::pipeline`). Workers [`claim`] jobs
//! (possibly a batch) by switching them to `running`, [`start`] each job when
//! its processing actually begins (which counts the attempt), and finish it
//! with [`complete`] or [`fail`] — or [`release`] it back to the queue when
//! they stop before reaching it ([`unstart`] when they stop while working on
//! it). At most one queued/running job exists per
//! `(kind, document, page)` (unique partial index), so enqueueing is
//! idempotent.
//!
//! Crash safety: an attempt is counted when a job is *started*, not when it
//! is claimed, so the jobs of a claimed batch that were still waiting are not
//! charged for a crash elsewhere. After a crash, [`recover`] puts `running`
//! jobs back in the queue, unless they have used up their attempts — a file
//! that crashes the process every time it is touched therefore ends up
//! `failed` instead of crash-looping the server.

use manualhive_core::JobState;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

use crate::{Enum, NOW_MS, Result, now_ms};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    pub state: JobState,
    pub priority: i64,
    /// Attempts so far, including the current one once [`start`]ed.
    pub attempts: i64,
    pub max_attempts: i64,
    pub error: Option<String>,
    pub run_after: i64,
    /// The nameplate draft of a `nameplate` job.
    pub nameplate_id: Option<i64>,
}

const COLS: &str = "id, kind, document_id, page_no, state, priority, attempts, max_attempts, \
                    error, run_after, nameplate_id";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        kind: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        state: r.get::<_, Enum<JobState>>(4)?.0,
        priority: r.get(5)?,
        attempts: r.get(6)?,
        max_attempts: r.get(7)?,
        error: r.get(8)?,
        run_after: r.get(9)?,
        nameplate_id: r.get(10)?,
    })
}

/// Queues a job unless an identical one is already queued or running.
/// Returns `true` when a new row was inserted.
pub fn enqueue(
    conn: &Connection,
    kind: &str,
    document_id: Option<i64>,
    page_no: Option<i64>,
    priority: i64,
) -> Result<bool> {
    Ok(conn.execute(
        "INSERT INTO jobs (kind, document_id, page_no, priority) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT DO NOTHING",
        params![kind, document_id, page_no, priority],
    )? == 1)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Job>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLS} FROM jobs WHERE id = ?1"),
            [id],
            from_row,
        )
        .optional()?)
}

/// Queues the OCR job of a nameplate draft (kind `nameplate`) unless one is
/// already queued or running. Returns `true` when a new row was inserted.
pub fn enqueue_nameplate(conn: &Connection, draft_id: i64, priority: i64) -> Result<bool> {
    Ok(conn.execute(
        "INSERT INTO jobs (kind, nameplate_id, priority) VALUES ('nameplate', ?1, ?2)
         ON CONFLICT DO NOTHING",
        params![draft_id, priority],
    )? == 1)
}

/// Claims the next runnable job (highest priority, then oldest) — or, for a
/// job of a document, up to `batch` runnable jobs of the same kind and
/// document in page order, so a worker can process several pages with one
/// opened file.
/// Every claimed job is `running`; its attempt is counted only by [`start`].
/// Call inside an IMMEDIATE transaction when several workers share the
/// database.
pub fn claim(conn: &Connection, batch: usize) -> Result<Vec<Job>> {
    let now = now_ms();
    let first: Option<Job> = conn
        .query_row(
            &format!(
                "SELECT {COLS} FROM jobs WHERE state = 'queued' AND run_after <= ?1
                 ORDER BY priority DESC, id LIMIT 1"
            ),
            [now],
            from_row,
        )
        .optional()?;
    let Some(first) = first else {
        return Ok(Vec::new());
    };
    // The batch is the first `batch` pages of the same kind and document
    // (it need not contain `first` itself: page order wins).
    let mut ids = Vec::new();
    if batch > 1
        && let Some(doc) = first.document_id
    {
        let mut stmt = conn.prepare(
            "SELECT id FROM jobs
             WHERE state = 'queued' AND run_after <= ?1 AND kind = ?2 AND document_id = ?3
             ORDER BY page_no, id LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![now, first.kind, doc, batch as i64], |r| {
            r.get::<_, i64>(0)
        })?;
        for id in rows {
            ids.push(id?);
        }
    }
    if ids.is_empty() {
        ids.push(first.id);
    }
    let mut stmt = conn.prepare(&format!(
        "UPDATE jobs SET state = 'running', locked_at = ?2, updated_at = {NOW_MS}
         WHERE id = ?1 AND state = 'queued'
         RETURNING {COLS}"
    ))?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(job) = stmt.query_row(params![id, now], from_row).optional()? {
            out.push(job);
        }
    }
    // Keep page order within the batch.
    out.sort_by_key(|j| (j.page_no.unwrap_or(0), j.id));
    Ok(out)
}

/// Counts an attempt of a claimed job, right before a worker starts working
/// on it. Returns `false` when the job is no longer running (deleted with its
/// document, or recovered); the worker must then skip it.
pub fn start(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        &format!(
            "UPDATE jobs SET attempts = attempts + 1, updated_at = {NOW_MS}
             WHERE id = ?1 AND state = 'running'"
        ),
        [id],
    )? == 1)
}

/// True when the job is still `running` (it may have been deleted together
/// with its document, or recovered, while a worker was busy with it).
pub fn is_running(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM jobs WHERE id = ?1 AND state = 'running'",
            [id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Marks a running job done. Returns `false` when it was no longer running.
pub fn complete(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        &format!(
            "UPDATE jobs SET state = 'done', error = NULL, locked_at = NULL,
                 finished_at = {NOW_MS}, updated_at = {NOW_MS}
             WHERE id = ?1 AND state = 'running'"
        ),
        [id],
    )? == 1)
}

/// What happened to a job after a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailOutcome {
    /// Queued again; runs no earlier than the given time (ms).
    Retry(i64),
    /// No attempts left (or not retryable): the job is `failed`.
    Failed,
    /// The job was no longer running (deleted or recovered meanwhile).
    Gone,
}

/// Records a failed attempt. With `retry` and attempts left, the job is queued
/// again after a backoff (2 s, 8 s, 32 s, ...); otherwise it is `failed`.
pub fn fail(conn: &Connection, id: i64, error: &str, retry: bool) -> Result<FailOutcome> {
    let Some(job) = get(conn, id)?.filter(|j| j.state == JobState::Running) else {
        return Ok(FailOutcome::Gone);
    };
    let error: String = error.chars().take(2000).collect();
    if retry && job.attempts < job.max_attempts {
        let exp = u32::try_from(job.attempts.clamp(1, 8) - 1).unwrap_or(0);
        let at = now_ms() + 2000 * 4_i64.pow(exp);
        conn.execute(
            &format!(
                "UPDATE jobs SET state = 'queued', error = ?2, run_after = ?3, locked_at = NULL,
                     updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![id, error, at],
        )?;
        Ok(FailOutcome::Retry(at))
    } else {
        conn.execute(
            &format!(
                "UPDATE jobs SET state = 'failed', error = ?2, locked_at = NULL,
                     finished_at = {NOW_MS}, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![id, error],
        )?;
        Ok(FailOutcome::Failed)
    }
}

/// Gives a claimed job that was not [`start`]ed back to the queue (a worker
/// claimed a batch but stopped before reaching this job). Attempts are left
/// as they are.
pub fn release(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE jobs SET state = 'queued', locked_at = NULL,
                 updated_at = {NOW_MS}
             WHERE id = ?1 AND state = 'running'"
        ),
        [id],
    )?;
    Ok(())
}

/// Gives a [`start`]ed job back to the queue and takes back the attempt it
/// was charged: the worker abandoned it because the pipeline is stopping
/// (e.g. a running OCR process was killed), which is not the job's fault.
/// Keeps the invariant that a queued job has an attempt left. Returns
/// `false` when the job was no longer running.
pub fn unstart(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        &format!(
            "UPDATE jobs SET state = 'queued', attempts = max(attempts - 1, 0),
                 locked_at = NULL, updated_at = {NOW_MS}
             WHERE id = ?1 AND state = 'running'"
        ),
        [id],
    )? == 1)
}

/// Result of [`recover`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Jobs put back in the queue.
    pub requeued: usize,
    /// Jobs that had used up their attempts and are now `failed`.
    pub failed: usize,
    /// Documents with a job that was failed here (their status needs updating).
    pub failed_documents: Vec<i64>,
    /// Nameplate drafts whose job was failed here.
    pub failed_nameplates: Vec<i64>,
}

/// Startup recovery: `running` jobs belong to a previous process that stopped
/// (or crashed) mid-way. They are queued again, or failed when they have no
/// attempts left. Claimed jobs that were never started have at most
/// `max_attempts - 1` attempts (a queued job always has one left), so only a
/// job that was actually being worked on can be failed here. Call before
/// starting workers.
pub fn recover(conn: &Connection) -> Result<Recovered> {
    let mut out = Recovered::default();
    {
        let mut stmt = conn.prepare(&format!(
            "UPDATE jobs SET state = 'failed', locked_at = NULL, finished_at = {NOW_MS},
                 updated_at = {NOW_MS},
                 error = 'processing was interrupted ' || attempts ||
                         ' times (the server stopped or crashed while working on it)'
             WHERE state = 'running' AND attempts >= max_attempts
             RETURNING document_id, nameplate_id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
        })?;
        for row in rows {
            let (d, n) = row?;
            out.failed += 1;
            if let Some(d) = d
                && !out.failed_documents.contains(&d)
            {
                out.failed_documents.push(d);
            }
            if let Some(n) = n {
                out.failed_nameplates.push(n);
            }
        }
    }
    out.requeued = conn.execute(
        &format!(
            "UPDATE jobs SET state = 'queued', locked_at = NULL, updated_at = {NOW_MS}
             WHERE state = 'running'"
        ),
        [],
    )?;
    Ok(out)
}

/// Removes finished (done/failed/cancelled) jobs of a document, e.g. when it
/// is processed again, so progress counts describe the current run.
pub fn clear_finished(conn: &Connection, document_id: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM jobs WHERE document_id = ?1 AND state IN ('done', 'failed', 'cancelled')",
        [document_id],
    )?)
}

/// Job counts of a document by state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub queued: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
}

impl Progress {
    pub fn active(&self) -> i64 {
        self.queued + self.running
    }
    pub fn total(&self) -> i64 {
        self.queued + self.running + self.done + self.failed
    }
}

pub fn progress(conn: &Connection, document_id: i64) -> Result<Progress> {
    let mut p = Progress::default();
    let mut stmt =
        conn.prepare("SELECT state, count(*) FROM jobs WHERE document_id = ?1 GROUP BY state")?;
    let rows = stmt.query_map([document_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (state, n) = row?;
        match state.as_str() {
            "queued" => p.queued = n,
            "running" => p.running = n,
            "done" => p.done = n,
            "failed" => p.failed = n,
            _ => {}
        }
    }
    Ok(p)
}

/// Job counts of a document by job kind and state (e.g. `"ocr"` →
/// pages queued/running/done/failed), for per-stage progress.
pub fn progress_by_kind(
    conn: &Connection,
    document_id: i64,
) -> Result<std::collections::BTreeMap<String, Progress>> {
    let mut out = std::collections::BTreeMap::<String, Progress>::new();
    let mut stmt = conn.prepare(
        "SELECT kind, state, count(*) FROM jobs WHERE document_id = ?1 GROUP BY kind, state",
    )?;
    let rows = stmt.query_map([document_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (kind, state, n) = row?;
        let p = out.entry(kind).or_default();
        match state.as_str() {
            "queued" => p.queued = n,
            "running" => p.running = n,
            "done" => p.done = n,
            "failed" => p.failed = n,
            _ => {}
        }
    }
    Ok(out)
}

/// Failed jobs of a document (oldest first), for error summaries.
pub fn failed_for_document(conn: &Connection, document_id: i64) -> Result<Vec<Job>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM jobs WHERE document_id = ?1 AND state = 'failed'
         ORDER BY page_no, id"
    ))?;
    let rows = stmt.query_map([document_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Earliest `run_after` of a queued job (ms), to know how long workers may sleep.
pub fn next_run_after(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT min(run_after) FROM jobs WHERE state = 'queued'",
        [],
        |r| r.get(0),
    )?)
}

/// Documents that are `pending` without any queued or running job (uploaded
/// while no pipeline ran, or before it existed).
pub fn pending_documents_without_jobs(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT d.id FROM documents d
         WHERE d.status IN ('pending', 'processing')
           AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.document_id = d.id
                           AND j.state IN ('queued', 'running'))
         ORDER BY d.id",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Nameplate drafts still `pending` without a queued or running job
/// (restored from a backup taken mid-way, or their job was lost).
pub fn pending_nameplates_without_jobs(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT n.id FROM nameplate_drafts n
         WHERE n.status = 'pending'
           AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.nameplate_id = n.id
                           AND j.state IN ('queued', 'running'))
         ORDER BY n.id",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{self, NewDocument, Provenance};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::DocType;

    fn doc(conn: &Connection, c: char) -> i64 {
        documents::insert_or_get(
            conn,
            &NewDocument {
                space_id: HOME,
                sha256: c.to_string().repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "a.pdf".into(),
                title: None,
                doc_type: DocType::Other,
                provenance: Provenance::default(),
            },
        )
        .unwrap()
        .0
        .id
    }

    #[test]
    fn enqueue_is_idempotent_while_active() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn, 'a');
        assert!(enqueue(&conn, "prepare", Some(d), None, 0).unwrap());
        assert!(!enqueue(&conn, "prepare", Some(d), None, 0).unwrap());
        assert!(enqueue(&conn, "page_text", Some(d), Some(1), 0).unwrap());
        assert!(!enqueue(&conn, "page_text", Some(d), Some(1), 0).unwrap());
        let jobs = claim(&conn, 1).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].kind, "prepare");
        assert!(complete(&conn, jobs[0].id).unwrap());
        // Done jobs do not block a new run.
        assert!(enqueue(&conn, "prepare", Some(d), None, 0).unwrap());
        assert_eq!(clear_finished(&conn, d).unwrap(), 1);
    }

    #[test]
    fn unstart_takes_back_the_attempt_of_an_abandoned_job() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn, 'a');
        enqueue(&conn, "ocr", Some(d), Some(1), 0).unwrap();
        // Stopped mid-work more often than max_attempts: never charged.
        for _ in 0..5 {
            let job = claim(&conn, 1).unwrap().remove(0);
            assert!(start(&conn, job.id).unwrap());
            assert!(unstart(&conn, job.id).unwrap());
            let j = get(&conn, job.id).unwrap().unwrap();
            assert_eq!((j.state, j.attempts), (JobState::Queued, 0));
        }
        // A real failed attempt stays counted.
        let job = claim(&conn, 1).unwrap().remove(0);
        assert!(start(&conn, job.id).unwrap());
        assert!(matches!(
            fail(&conn, job.id, "boom", true).unwrap(),
            FailOutcome::Retry(_)
        ));
        conn.execute("UPDATE jobs SET run_after = 0", []).unwrap();
        let job = claim(&conn, 1).unwrap().remove(0);
        assert_eq!(job.attempts, 1);
        assert!(start(&conn, job.id).unwrap());
        assert!(unstart(&conn, job.id).unwrap());
        assert_eq!(get(&conn, job.id).unwrap().unwrap().attempts, 1);
        // Not running (queued): nothing happens.
        assert!(!unstart(&conn, job.id).unwrap());
        assert_eq!(get(&conn, job.id).unwrap().unwrap().attempts, 1);
    }

    #[test]
    fn claim_batches_pages_of_one_document_in_order() {
        let conn = crate::open_in_memory().unwrap();
        let (a, b) = (doc(&conn, 'a'), doc(&conn, 'b'));
        for p in [3, 1, 2] {
            enqueue(&conn, "page_text", Some(a), Some(p), 0).unwrap();
        }
        enqueue(&conn, "page_text", Some(b), Some(1), 0).unwrap();
        enqueue(&conn, "prepare", Some(b), None, 10).unwrap();
        let first = claim(&conn, 8).unwrap();
        assert_eq!(first.len(), 1, "priority job alone (no page siblings)");
        assert_eq!(first[0].kind, "prepare");
        let batch = claim(&conn, 2).unwrap();
        assert_eq!(
            batch.iter().map(|j| j.page_no.unwrap()).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(batch.iter().all(|j| j.document_id == Some(a)));
        assert!(batch.iter().all(|j| j.state == JobState::Running));
        assert!(
            batch.iter().all(|j| j.attempts == 0),
            "claiming counts nothing"
        );
        assert!(start(&conn, batch[0].id).unwrap());
        assert_eq!(get(&conn, batch[0].id).unwrap().unwrap().attempts, 1);
        release(&conn, batch[1].id).unwrap();
        assert_eq!(get(&conn, batch[1].id).unwrap().unwrap().attempts, 0);
        assert!(!start(&conn, batch[1].id).unwrap(), "released: not running");
        let p = progress(&conn, a).unwrap();
        assert_eq!((p.queued, p.running), (2, 1));
    }

    #[test]
    fn failures_retry_with_backoff_then_fail() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn, 'a');
        enqueue(&conn, "prepare", Some(d), None, 0).unwrap();
        let id = claim(&conn, 1).unwrap()[0].id;
        assert!(start(&conn, id).unwrap());
        let FailOutcome::Retry(at) = fail(&conn, id, "boom", true).unwrap() else {
            panic!("expected a retry");
        };
        assert!(at > now_ms());
        assert!(claim(&conn, 1).unwrap().is_empty(), "not before run_after");
        assert_eq!(next_run_after(&conn).unwrap(), Some(at));
        conn.execute("UPDATE jobs SET run_after = 0", []).unwrap();
        claim(&conn, 1).unwrap();
        start(&conn, id).unwrap();
        conn.execute("UPDATE jobs SET run_after = 0", []).unwrap();
        assert!(matches!(
            fail(&conn, id, "boom", true).unwrap(),
            FailOutcome::Retry(_)
        ));
        conn.execute("UPDATE jobs SET run_after = 0", []).unwrap();
        claim(&conn, 1).unwrap();
        start(&conn, id).unwrap();
        assert_eq!(fail(&conn, id, "boom3", true).unwrap(), FailOutcome::Failed);
        let j = get(&conn, id).unwrap().unwrap();
        assert_eq!(j.state, JobState::Failed);
        assert_eq!(j.error.as_deref(), Some("boom3"));
        assert_eq!(fail(&conn, id, "again", true).unwrap(), FailOutcome::Gone);
        assert_eq!(failed_for_document(&conn, d).unwrap().len(), 1);
    }

    #[test]
    fn recover_requeues_or_fails_crash_loopers() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn, 'a');
        enqueue(&conn, "page_text", Some(d), Some(1), 0).unwrap();
        enqueue(&conn, "page_text", Some(d), Some(2), 0).unwrap();
        let jobs = claim(&conn, 2).unwrap();
        conn.execute(
            "UPDATE jobs SET attempts = max_attempts WHERE id = ?1",
            [jobs[1].id],
        )
        .unwrap();
        let r = recover(&conn).unwrap();
        assert_eq!(r.requeued, 1);
        assert_eq!(r.failed, 1);
        assert_eq!(r.failed_documents, vec![d]);
        assert_eq!(
            get(&conn, jobs[0].id).unwrap().unwrap().state,
            JobState::Queued
        );
        let failed = get(&conn, jobs[1].id).unwrap().unwrap();
        assert_eq!(failed.state, JobState::Failed);
        assert!(failed.error.unwrap().contains("interrupted 3 times"));
        assert!(!is_running(&conn, jobs[0].id).unwrap());
    }

    /// Regression: a crash while one job of a claimed batch is
    /// being worked on must only charge that job, however often it happens.
    #[test]
    fn repeated_crashes_mid_batch_fail_only_the_started_job() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn, 'a');
        for p in 1..=40 {
            enqueue(&conn, "page_text", Some(d), Some(p), 0).unwrap();
        }
        let mut crashing = None;
        for _ in 0..3 {
            // Two workers each claim a batch; only the first starts a job
            // (the other waits for the PDF engine) and the process dies.
            let a = claim(&conn, 16).unwrap();
            let b = claim(&conn, 16).unwrap();
            assert_eq!((a.len(), b.len()), (16, 16));
            assert!(start(&conn, a[0].id).unwrap());
            crashing = Some(a[0].id);
            recover(&conn).unwrap();
        }
        let failed = failed_for_document(&conn, d).unwrap();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(Some(failed[0].id), crashing);
        assert_eq!(failed[0].page_no, Some(1));
        assert_eq!(failed[0].attempts, 3);
        let p = progress(&conn, d).unwrap();
        assert_eq!((p.queued, p.running, p.failed), (39, 0, 1));
        let charged: i64 = conn
            .query_row(
                "SELECT count(*) FROM jobs WHERE attempts > 0 AND state = 'queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(charged, 0, "waiting jobs were not charged");
    }

    #[test]
    fn pending_documents_are_found() {
        let conn = crate::open_in_memory().unwrap();
        let (a, b) = (doc(&conn, 'a'), doc(&conn, 'b'));
        enqueue(&conn, "prepare", Some(b), None, 0).unwrap();
        assert_eq!(pending_documents_without_jobs(&conn).unwrap(), vec![a]);
        // Jobs disappear with their document.
        documents::delete(&conn, b).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM jobs", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
