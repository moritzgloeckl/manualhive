//! Embeddings and semantic search (feature `embeddings`).
//!
//! - **Planning** ([`plan`]): while AI and the `embeddings` feature are on
//!   and an embedding model is chosen, the queue worker (when idle, at
//!   most every [`super::Tuning::embed_plan_every`]) chunks the pages of
//!   finished documents ([`store::chunk_pending_pages`]) and queues one
//!   [`KIND`] job per document whose chunks lack a vector of the current
//!   model. The dedupe key names the model, the epoch the model was chosen
//!   in and the document's newest chunk, so new or changed text and a
//!   newly chosen model are embedded again, and nothing is embedded twice.
//!   A document whose job of the current model is still queued or running
//!   gets no second job (that one embeds the new chunks too), so no chunk
//!   is embedded by two jobs at once.
//!   A job that failed for good is not queued again under the same key
//!   (until the text or the model changes); a cancelled one is.
//! - **Embedding** ([`run_job`]): the job embeds its document's missing
//!   chunks in batches of [`BATCH`] through the client (ledger, budget
//!   checked before every call), and stores each vector at unit length,
//!   int8-quantized ([`quantize`]) with the model id, dimension and scale.
//!   A job whose model is no longer the chosen one ends without work.
//! - **Searching** ([`search`]): the query is embedded through the client
//!   with a short timeout and no retries (results are cached per model for
//!   a few dozen recent queries); the vectors of the current model are
//!   streamed from SQLite and scored exactly in Rust ([`dot`]), keeping
//!   only the best [`TOP_CHUNKS`] (memory stays flat whatever the number
//!   of vectors). Pages not embedded by the current model (a model switch
//!   in progress) are simply not among the semantic matches; the text
//!   search still finds them. Any failure means "no semantic matches", and
//!   a failing provider is not asked again for [`FAILURE_PAUSE`].

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use manualhive_db::ai::{self as aistore, NewJob, Role, RoleModel};
use manualhive_db::embeddings::{self as store, NewVector, ScanFilter};
use manualhive_db::{DbError, outbound};
use serde::Serialize;
use serde_json::{Value, json};

use super::queue::JobCtx;
use super::{Ai, AiError, Client, Scope};

/// The feature (switch, ledger) of everything here.
pub const FEATURE: &str = "embeddings";
/// The job kind that embeds one document's chunks.
pub const KIND: &str = "embed_document";
/// Chunks embedded per call.
pub const BATCH: usize = 32;
/// Pages chunked per planning round (the rest follow in the next round).
const PLAN_PAGES: usize = 2000;
/// Chunks a vector search keeps (before grouping by page).
pub const TOP_CHUNKS: usize = 100;
/// Pages a vector search returns at most.
pub const MAX_PAGES: usize = 20;
/// Lowest cosine similarity of a semantic match. Unrelated text scores
/// well below this with the usual embedding models, paraphrases above.
pub const MIN_SIMILARITY: f32 = 0.5;
/// How long a failing embedding provider is left alone by search.
pub const FAILURE_PAUSE: Duration = Duration::from_secs(30);
/// Query vectors kept for repeated searches.
const CACHE: usize = 32;
/// Most calls one job makes (a guard; a document needs far fewer).
const MAX_JOB_CALLS: usize = 2000;
/// Results a reranker reorders (the best of the fused list).
pub const RERANK_TOP: usize = 20;
/// Characters of each passage a reranker reads.
const RERANK_CHARS: usize = 1500;

/// The id vectors are stored under: the provider and the model name.
pub fn model_id(rm: &RoleModel) -> String {
    format!("{}/{}", rm.provider_id, rm.model)
}

fn client_model_id(c: &Client) -> String {
    format!("{}/{}", c.provider.id, c.model)
}

// ------------------------------------------------------------- vectors --

/// A vector at unit length, int8-quantized: `(scale, components)` with
/// `component[i] as f32 * scale` ≈ the unit vector's `i`-th value. A zero
/// or non-finite vector gives scale 0 (it never matches anything).
pub fn quantize(v: &[f32]) -> (f32, Vec<i8>) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return (0.0, vec![0; v.len()]);
    }
    let max = v.iter().map(|x| (x / norm).abs()).fold(0.0f32, f32::max);
    if max == 0.0 {
        return (0.0, vec![0; v.len()]);
    }
    let scale = max / 127.0;
    #[allow(clippy::cast_possible_truncation)]
    let q = v
        .iter()
        .map(|x| ((x / norm) / scale).round().clamp(-127.0, 127.0) as i8)
        .collect();
    (scale, q)
}

/// The stored form of quantized components.
pub fn to_bytes(q: &[i8]) -> Vec<u8> {
    q.iter().map(|&x| x.to_ne_bytes()[0]).collect()
}

/// The integer dot product of a query's components and a stored vector's
/// bytes.
#[inline]
pub fn dot(query: &[i8], stored: &[u8]) -> i32 {
    query
        .iter()
        .zip(stored)
        .map(|(&a, &b)| i32::from(a) * i32::from(i8::from_ne_bytes([b])))
        .sum()
}

/// A quantized query.
#[derive(Debug, Clone)]
pub struct QueryVector {
    pub scale: f32,
    pub q: Vec<i8>,
}

impl QueryVector {
    pub fn new(v: &[f32]) -> Self {
        let (scale, q) = quantize(v);
        QueryVector { scale, q }
    }

    /// Cosine similarity with a stored vector.
    #[inline]
    #[allow(clippy::cast_precision_loss)]
    pub fn similarity(&self, scale: f32, stored: &[u8]) -> f32 {
        dot(&self.q, stored) as f32 * self.scale * scale
    }
}

/// A scored chunk (ordered by score, then id for ties).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Scored(f32, i64);

impl Eq for Scored {}

impl Ord for Scored {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // Reversed: the heap's top is the worst kept so far.
        other.0.total_cmp(&self.0).then(self.1.cmp(&other.1))
    }
}

impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

/// Scores every stored vector of `model` against `query` (streamed from
/// SQLite) and keeps the best `k` chunks: `(chunk id, similarity)`, best
/// first.
pub fn top_chunks(
    conn: &manualhive_db::rusqlite::Connection,
    model: &str,
    query: &QueryVector,
    filter: &ScanFilter,
    k: usize,
) -> Result<Vec<(i64, f32)>, DbError> {
    let mut heap: BinaryHeap<Scored> = BinaryHeap::with_capacity(k + 1);
    store::scan(conn, model, query.q.len(), filter, |id, scale, bytes| {
        let s = query.similarity(scale, bytes);
        if heap.len() < k {
            heap.push(Scored(s, id));
        } else if let Some(worst) = heap.peek()
            && s > worst.0
        {
            heap.pop();
            heap.push(Scored(s, id));
        }
    })?;
    let mut out: Vec<(i64, f32)> = heap.into_iter().map(|Scored(s, id)| (id, s)).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(out)
}

// ------------------------------------------------------------ planning --

/// Search-time state: recent query vectors, the failure pauses of the
/// embedding model and of rerankers, and when the embedding work was last
/// planned.
#[derive(Default)]
pub struct SearchState {
    cache: Mutex<VecDeque<(String, String, Arc<QueryVector>)>>,
    paused_until: Mutex<Option<Instant>>,
    /// Failing rerankers (by [`model_id`]) and until when they are left
    /// alone.
    rerank_paused: Mutex<HashMap<String, Instant>>,
    last_plan: Mutex<Option<Instant>>,
}

impl SearchState {
    fn cached(&self, model: &str, q: &str) -> Option<Arc<QueryVector>> {
        let c = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        c.iter()
            .find(|(m, k, _)| m == model && k == q)
            .map(|(_, _, v)| v.clone())
    }

    fn remember(&self, model: String, q: String, v: Arc<QueryVector>) {
        let mut c = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if c.len() >= CACHE {
            c.pop_front();
        }
        c.push_back((model, q, v));
    }

    fn paused(&self) -> bool {
        self.paused_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|t| Instant::now() < t)
    }

    fn pause(&self) {
        *self
            .paused_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Instant::now() + FAILURE_PAUSE);
    }

    fn rerank_paused(&self, reranker: &str) -> bool {
        let mut p = self
            .rerank_paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        p.retain(|_, until| now < *until);
        p.contains_key(reranker)
    }

    fn pause_rerank(&self, reranker: String) {
        self.rerank_paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(reranker, Instant::now() + FAILURE_PAUSE);
    }

    /// Forgets the planning time and the failure pauses (settings changed).
    pub(super) fn reset(&self) {
        self.rerank_paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self
            .last_plan
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .paused_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// The current embedding model, if AI and the feature are on.
fn current_model(
    conn: &manualhive_db::rusqlite::Connection,
) -> Result<Option<(String, aistore::AiSettings)>, DbError> {
    if !outbound::feature_enabled(conn, outbound::AI)? {
        return Ok(None);
    }
    let s = aistore::get_settings(conn)?;
    if !s.feature_on(FEATURE) {
        return Ok(None);
    }
    Ok(s.roles.embedding.as_ref().map(model_id).map(|m| (m, s)))
}

/// Chunks waiting pages and queues the embedding jobs that are due.
/// Returns how many jobs were queued. Does nothing while AI, the feature
/// or the embedding model is off.
pub async fn plan(ai: &Ai) -> usize {
    *ai.inner
        .semantic
        .last_plan
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
    let db = ai.db().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<usize, DbError> {
        let mut conn = db.connect()?;
        let Some((model, settings)) = current_model(&conn)? else {
            return Ok(0);
        };
        let mut chunked = 0;
        while chunked < PLAN_PAGES {
            let n = store::chunk_pending_pages(&mut conn, 200)?;
            if n == 0 {
                break;
            }
            chunked += n;
        }
        // The visible AI text of pages gets a chunk of its own.
        let mut chunked_ai = 0;
        while chunked_ai < PLAN_PAGES {
            let n = store::chunk_pending_ai_text(&mut conn, 200)?;
            if n == 0 {
                break;
            }
            chunked_ai += n;
        }
        // A document whose job of this model is still queued or running is
        // left to it (that job embeds whatever chunks are missing when it
        // runs, new ones included): a second job would embed the same
        // chunks at the same time.
        let busy = aistore::active_job_ids(&conn, KIND, "document_id", &model)?;
        let mut queued = 0;
        for m in store::missing_by_document(&conn, &model)? {
            if busy.contains(&m.document_id) {
                continue;
            }
            let job = NewJob {
                kind: KIND.into(),
                feature: FEATURE.into(),
                dedupe_key: format!(
                    "{model}|e{}|doc:{}|c{}{}",
                    settings.embedding_epoch,
                    m.document_id,
                    m.max_chunk_id,
                    manualhive_db::ai_text::retype_suffix(&conn, m.document_id)?
                ),
                payload: json!({"document_id": m.document_id, "model": model}),
                priority: if m.preferred { 10 } else { 0 },
                max_attempts: 3,
            };
            if aistore::enqueue_unless_failed(&conn, &job)?.is_some() {
                queued += 1;
            }
        }
        Ok(queued)
    })
    .await;
    match res {
        Ok(Ok(n)) => {
            if n > 0 {
                tracing::info!(jobs = n, "embedding jobs queued");
                ai.wake();
            }
            n
        }
        Ok(Err(e)) => {
            tracing::warn!("cannot plan the embedding work: {e}");
            0
        }
        Err(e) => {
            tracing::warn!("embedding planner failed: {e}");
            0
        }
    }
}

/// [`plan`], unless it ran less than [`super::Tuning::embed_plan_every`]
/// ago.
pub async fn plan_if_due(ai: &Ai) {
    let every = ai.tuning().embed_plan_every;
    let due = ai
        .inner
        .semantic
        .last_plan
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_none_or(|t| t.elapsed() >= every);
    if due {
        plan(ai).await;
    }
}

pub(super) fn register(ai: &Ai) {
    ai.register(
        KIND,
        Arc::new(|ctx: JobCtx| Box::pin(async move { run_job(ctx).await })),
    );
}

/// Embeds the missing chunks of the job's document.
async fn run_job(ctx: JobCtx) -> Result<Value, AiError> {
    let doc = ctx
        .job
        .payload
        .get("document_id")
        .and_then(Value::as_i64)
        .ok_or_else(|| AiError::Invalid("the embedding job names no document".into()))?;
    let wanted = ctx
        .job
        .payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut embedded = 0usize;
    let mut calls = 0usize;
    let mut dims = 0usize;
    loop {
        let db = ctx.ai.db().clone();
        let m = wanted.clone();
        let chunks = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            store::missing_chunks(&conn, doc, &m, BATCH)
        })
        .await
        .map_err(|e| AiError::Invalid(format!("embedding task failed: {e}")))?
        .map_err(|e| AiError::Invalid(e.to_string()))?;
        if chunks.is_empty() {
            break;
        }
        if calls >= MAX_JOB_CALLS {
            return Err(AiError::Invalid(
                "the document's chunks keep coming back unembedded".into(),
            ));
        }
        // A fresh client per batch: the budget and the chosen model are
        // checked again each time.
        let client = ctx.client(Role::Embedding).await?;
        let model = client_model_id(&client);
        if model != wanted {
            return Ok(json!({"stale": true, "embedded": embedded, "calls": calls}));
        }
        let texts: Vec<String> = chunks.iter().map(|(_, t)| t.clone()).collect();
        let e = client.embed(&texts).await?;
        calls += 1;
        let d = e.vectors.first().map_or(0, Vec::len);
        if dims != 0 && d != dims {
            return Err(AiError::InvalidOutput(
                "the model's vectors changed their dimension".into(),
            ));
        }
        dims = d;
        let vectors: Vec<NewVector> = chunks
            .iter()
            .zip(&e.vectors)
            .map(|((id, _), v)| {
                let (scale, q) = quantize(v);
                NewVector {
                    chunk_id: *id,
                    scale,
                    bytes: to_bytes(&q),
                }
            })
            .collect();
        let m = model.clone();
        embedded += ctx
            .ai
            .db_task("embedding", move |conn| {
                store::store_vectors(conn, &m, &vectors)
            })
            .await?;
    }
    Ok(json!({"embedded": embedded, "calls": calls, "dims": dims}))
}

/// How far the embedding has come (Manage › AI).
#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingStatus {
    /// The current model's id (`<provider id>/<model>`), if one is chosen.
    pub model: Option<String>,
    pub chunks: i64,
    /// Chunks with a vector of the current model.
    pub embedded: i64,
    /// Pages not chunked yet.
    pub pages_waiting: i64,
}

pub fn status(conn: &manualhive_db::rusqlite::Connection) -> Result<EmbeddingStatus, DbError> {
    let s = aistore::get_settings(conn)?;
    let model = s.roles.embedding.as_ref().map(model_id);
    let c = store::coverage(conn, model.as_deref())?;
    Ok(EmbeddingStatus {
        model,
        chunks: c.chunks,
        embedded: c.embedded,
        pages_waiting: c.pages_waiting,
    })
}

// ------------------------------------------------------------- search --

/// A page found by meaning.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticPage {
    pub document_id: i64,
    pub page_no: i64,
    /// Cosine similarity of the page's best chunk.
    pub similarity: f32,
    /// The best chunk's text.
    pub text: String,
    /// The best chunk is the page's AI text, not its own text.
    pub ai: bool,
}

/// Who searches: for the ledger.
#[derive(Debug, Clone, Copy, Default)]
pub struct Searcher {
    pub user_id: Option<i64>,
}

/// What search needs from the settings.
struct Ready {
    model: String,
    reranker: Option<RoleModel>,
}

async fn ready(ai: &Ai) -> Option<Ready> {
    let db = ai.db().clone();
    tokio::task::spawn_blocking(move || -> Result<Option<Ready>, DbError> {
        let conn = db.connect()?;
        let Some((model, s)) = current_model(&conn)? else {
            return Ok(None);
        };
        if !store::has_vectors(&conn, &model)? {
            return Ok(None);
        }
        Ok(Some(Ready {
            model,
            reranker: s.reranker,
        }))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
}

/// A short-timeout, no-retry client for a search-time call.
fn quick(mut c: Client, timeout: Duration) -> Client {
    c.retries = Some(0);
    c.timeout = Some(timeout);
    c
}

async fn query_vector(
    ai: &Ai,
    model: &str,
    q: &str,
    who: Searcher,
) -> Result<Arc<QueryVector>, AiError> {
    if let Some(v) = ai.inner.semantic.cached(model, q) {
        return Ok(v);
    }
    let scope = Scope {
        user_id: who.user_id,
        ..Scope::new(FEATURE)
    };
    let client = quick(
        ai.client(Role::Embedding, scope).await?,
        ai.tuning().search_timeout,
    );
    if client_model_id(&client) != model {
        return Err(AiError::NotConfigured("the embedding model changed".into()));
    }
    let e = client.embed(&[q.to_owned()]).await?;
    let v = Arc::new(QueryVector::new(&e.vectors[0]));
    ai.inner
        .semantic
        .remember(model.to_owned(), q.to_owned(), v.clone());
    Ok(v)
}

/// The semantic matches of `q`: the pages whose best chunk is at least
/// [`MIN_SIMILARITY`] similar, best first, at most [`MAX_PAGES`]. `None`:
/// semantic search is not available now (AI or the feature off, no model,
/// nothing embedded yet, the provider failing or slow) — search then uses
/// the text index alone. Never waits longer than about
/// [`super::Tuning::search_timeout`].
pub async fn search(
    ai: &Ai,
    q: &str,
    filter: ScanFilter,
    who: Searcher,
) -> Option<(Vec<SemanticPage>, Option<RoleModel>)> {
    let q = q.trim();
    if q.is_empty() || ai.inner.semantic.paused() {
        return None;
    }
    let ready = ready(ai).await?;
    let qv = match query_vector(ai, &ready.model, q, who).await {
        Ok(v) => v,
        Err(e) => {
            if !matches!(e, AiError::Disabled(_) | AiError::NotConfigured(_)) {
                tracing::info!("semantic search unavailable for {FAILURE_PAUSE:?}: {e}");
                ai.inner.semantic.pause();
            }
            return None;
        }
    };
    let db = ai.db().clone();
    let model = ready.model.clone();
    let pages = tokio::task::spawn_blocking(move || -> Result<Vec<SemanticPage>, DbError> {
        let conn = db.connect()?;
        let top = top_chunks(&conn, &model, &qv, &filter, TOP_CHUNKS)?;
        let top: Vec<(i64, f32)> = top
            .into_iter()
            .filter(|(_, s)| *s >= MIN_SIMILARITY)
            .collect();
        let ids: Vec<i64> = top.iter().map(|(id, _)| *id).collect();
        let mut refs: HashMap<i64, store::ChunkRef> = store::chunks(&conn, &ids)?
            .into_iter()
            .map(|c| (c.chunk_id, c))
            .collect();
        let mut pages: Vec<SemanticPage> = Vec::new();
        for (id, s) in top {
            let Some(c) = refs.remove(&id) else { continue };
            if pages
                .iter()
                .any(|p| p.document_id == c.document_id && p.page_no == c.page_no)
            {
                continue;
            }
            pages.push(SemanticPage {
                document_id: c.document_id,
                page_no: c.page_no,
                similarity: s,
                text: c.text,
                ai: c.ai,
            });
            if pages.len() >= MAX_PAGES {
                break;
            }
        }
        Ok(pages)
    })
    .await
    .ok()?
    .map_err(|e| tracing::warn!("vector search failed: {e}"))
    .ok()?;
    Some((pages, ready.reranker))
}

/// Reorders `passages` by relevance to `q` with the configured reranker:
/// the indexes, best first. `None` when it fails or is too slow (the
/// order stays as it is); a reranker that failed or was too slow is not
/// asked again for [`FAILURE_PAUSE`], so a hanging one costs at most one
/// search the timeout.
pub async fn rerank(
    ai: &Ai,
    reranker: &RoleModel,
    q: &str,
    passages: &[String],
    who: Searcher,
) -> Option<Vec<usize>> {
    let key = model_id(reranker);
    if passages.is_empty() || ai.inner.semantic.rerank_paused(&key) {
        return None;
    }
    let scope = Scope {
        user_id: who.user_id,
        ..Scope::new(FEATURE)
    };
    let client = ai
        .provider_client(reranker.provider_id, reranker.model.clone(), scope)
        .await
        .ok()?;
    let timeout = ai.tuning().search_timeout;
    let client = quick(client, timeout);
    let docs: Vec<String> = passages
        .iter()
        .map(|p| p.chars().take(RERANK_CHARS).collect())
        .collect();
    // The client's own timeout should end the call; this one is the guard.
    let res = tokio::time::timeout(
        timeout + Duration::from_millis(250),
        client.rerank(q, &docs),
    )
    .await
    .unwrap_or(Err(AiError::Timeout));
    match res {
        Ok(order) => {
            let mut idx: Vec<usize> = order.into_iter().map(|(i, _)| i).collect();
            // Anything the reranker left out keeps its place at the end.
            for i in 0..passages.len() {
                if !idx.contains(&i) {
                    idx.push(i);
                }
            }
            Some(idx)
        }
        Err(e) => {
            if !matches!(e, AiError::Disabled(_) | AiError::NotConfigured(_)) {
                tracing::info!("reranking skipped for {FAILURE_PAUSE:?}: {e}");
                ai.inner.semantic.pause_rerank(key);
            } else {
                tracing::info!("reranking skipped: {e}");
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantized_vectors_keep_their_similarity() {
        let a = [0.3f32, -0.2, 0.9, 0.1];
        let b = [0.25f32, -0.1, 1.0, 0.0];
        let exact = {
            let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
            a.iter().zip(&b).map(|(x, y)| x * y).sum::<f32>() / (n(&a) * n(&b))
        };
        let qa = QueryVector::new(&a);
        let (sb, qb) = quantize(&b);
        let got = qa.similarity(sb, &to_bytes(&qb));
        assert!((got - exact).abs() < 0.02, "{got} vs {exact}");
        // Scale does not matter; a zero vector matches nothing.
        let big: Vec<f32> = a.iter().map(|x| x * 1000.0).collect();
        let (s1, q1) = quantize(&big);
        assert!((qa.similarity(s1, &to_bytes(&q1)) - 1.0).abs() < 0.02);
        let (z, zq) = quantize(&[0.0, 0.0]);
        assert_eq!((z, zq), (0.0, vec![0, 0]));
        assert_eq!(dot(&[-127, 127], &to_bytes(&[-127, -1])), 127 * 127 - 127);
    }
}
