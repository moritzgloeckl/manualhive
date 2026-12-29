//! Embeddings and hybrid semantic search against the real router, a
//! real SQLite file, a real Tantivy index and a local fake embedding
//! server with deterministic vectors (no real model is contacted).
//!
//! The fake's vectors: a few "concept" dimensions (draining, liquids,
//! descaling) get weight 1 for each word of that concept, every other
//! word adds a small weight to a hashed dimension. So "water won't drain"
//! and "pump out the remaining liquid" point the same way although they
//! share no word.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role as UserRole};
use manualhive_db::Database;
use manualhive_db::ai::{self as store, JobState};
use manualhive_db::embeddings::{self as vectors, NewVector, ScanFilter};
use manualhive_search::fixtures::{self, Corpus};
use manualhive_server::ai::embed::{self, QueryVector};
use manualhive_server::ai::{Ai, Tuning};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PUMP_TEXT: &str = "Pump out the remaining liquid through the emergency hose behind the flap.";
const PARAPHRASE: &str = "water won't drain";

// ------------------------------------------------------------ fake --

/// `(path, model, inputs or query)` of one request.
type Seen = (String, String, Vec<String>);

#[derive(Clone, Default)]
struct Fake {
    /// `(path, model, inputs or query)` of every request.
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The rerank endpoint fails.
    rerank_broken: Arc<AtomicBool>,
}

impl Fake {
    fn calls(&self, path: &str) -> Vec<(String, Vec<String>)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, ..)| p == path)
            .map(|(_, m, i)| (m.clone(), i.clone()))
            .collect()
    }
}

const STOP: &[&str] = &[
    "the", "a", "an", "and", "of", "to", "for", "it", "is", "with", "through", "on", "in", "out",
    "won", "t", "behind", "until",
];

fn concept(word: &str) -> Option<usize> {
    match word {
        "drain" | "drains" | "drained" | "pump" | "pumps" | "empty" | "emptying" => Some(0),
        "water" | "liquid" | "fluid" | "wasser" => Some(1),
        "descale" | "descaler" | "limescale" | "entkalkung" => Some(2),
        _ => None,
    }
}

/// The fake model's vector of `text` (`dims` ≥ 8).
fn fake_vector(text: &str, dims: usize) -> Vec<f32> {
    let mut v = vec![0.0f32; dims];
    let lower = text.to_lowercase();
    for w in lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if STOP.contains(&w) {
            continue;
        }
        match concept(w) {
            Some(d) => v[d] += 1.0,
            None => {
                let h = w
                    .bytes()
                    .fold(7usize, |h, b| h.wrapping_mul(31) + b as usize);
                v[3 + h % (dims - 3)] += 0.05;
            }
        }
    }
    v
}

async fn embeddings(State(f): State<Fake>, Json(b): Json<Value>) -> Response {
    let model = b["model"].as_str().unwrap_or_default().to_owned();
    let inputs: Vec<String> = serde_json::from_value(b["input"].clone()).unwrap();
    f.seen
        .lock()
        .unwrap()
        .push(("/v1/embeddings".into(), model.clone(), inputs.clone()));
    let dims = match model.as_str() {
        "embed-b" => 24,
        "slow" => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            16
        }
        "broken" => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": {"message": "down"}})),
            )
                .into_response();
        }
        _ => 16,
    };
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(i, t)| json!({"object": "embedding", "index": i, "embedding": fake_vector(t, dims)}))
        .collect();
    Json(json!({"object": "list", "model": model, "data": data, "usage": {"prompt_tokens": 3}}))
        .into_response()
}

/// A reranker that puts the documents mentioning "emergency" first, then
/// the rest in reverse order.
async fn rerank(State(f): State<Fake>, Json(b): Json<Value>) -> Response {
    let docs: Vec<String> = serde_json::from_value(b["documents"].clone()).unwrap();
    // The query, then every passage sent.
    let mut sent = vec![b["query"].as_str().unwrap_or_default().to_owned()];
    sent.extend(docs.iter().cloned());
    f.seen.lock().unwrap().push((
        "/v1/rerank".into(),
        b["model"].as_str().unwrap_or_default().to_owned(),
        sent,
    ));
    if f.rerank_broken.load(Ordering::SeqCst) {
        return (StatusCode::NOT_FOUND, "no such endpoint").into_response();
    }
    let mut order: Vec<usize> = (0..docs.len()).rev().collect();
    order.sort_by_key(|i| !docs[*i].contains("emergency"));
    let n = docs.len() as f64;
    let results: Vec<Value> = order
        .iter()
        .enumerate()
        .map(|(rank, i)| json!({"index": i, "relevance_score": 1.0 - rank as f64 / n}))
        .collect();
    Json(json!({"model": b["model"], "results": results, "usage": {"prompt_tokens": 11}}))
        .into_response()
}

async fn start_fake() -> (SocketAddr, Fake) {
    let fake = Fake::default();
    let app = Router::new()
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/rerank", post(rerank))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, fake)
}

// ------------------------------------------------------------- app --

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    admin: String,
    reader: String,
    corpus: Corpus,
    /// The washing machine manual: one page that only says "pump out".
    pump_doc: i64,
    provider: i64,
    fake: Fake,
}

fn token(db: &Database, name: &str, role: UserRole) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn fast() -> Tuning {
    Tuning {
        retries: 0,
        retry_base: Duration::from_millis(10),
        max_retry_wait: Duration::from_millis(50),
        embed_timeout: Duration::from_secs(3),
        job_backoff: vec![Duration::from_millis(1)],
        idle_wait: Duration::from_millis(200),
        search_timeout: Duration::from_millis(1500),
        ..Tuning::default()
    }
}

/// The fixture corpus plus the washing machine manual, all processed, an
/// OpenAI-compatible provider on the fake, and AI on with the embedding
/// model `embed-a` but the `embeddings` feature still off. The server's
/// own queue worker is stopped: tests run the queue with their own handle.
async fn app() -> App {
    let (addr, fake) = start_fake().await;
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    state.ai.set_tuning(fast());
    let (corpus, pump_doc) = {
        let conn = db.connect().unwrap();
        let corpus = fixtures::insert_corpus(&conn);
        let pump_doc = manualhive_db::documents::insert_or_get(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 77),
                size: 1000,
                mime: "application/pdf".into(),
                original_filename: "washer.pdf".into(),
                title: Some("Washing machine manual".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        fixtures::add_page(&conn, pump_doc, 1, PUMP_TEXT, "en", false);
        conn.execute("UPDATE documents SET status = 'ready'", [])
            .unwrap();
        (corpus, pump_doc)
    };
    state.search.sync().unwrap();
    let mut a = App {
        router: router(state.clone()),
        state,
        admin: token(&db, "admin", UserRole::Admin),
        reader: token(&db, "rd", UserRole::Reader),
        db,
        _dir: dir,
        corpus,
        pump_doc,
        provider: 0,
        fake,
    };
    let p = a
        .ok(
            Method::POST,
            "/api/ai/providers",
            Some(json!({"kind": "openai", "name": "Local", "base_url": format!("http://{addr}")})),
        )
        .await;
    a.provider = p["id"].as_i64().unwrap();
    a.model("embed-a").await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"enabled": true})),
    )
    .await;
    a.state.ai.shutdown();
    a
}

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        peer: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "192.168.1.10:8080")
            .header(CSRF_HEADER, "1");
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40000)));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (s, v) = self
            .send(method, path, Some(&self.admin), "127.0.0.1", body)
            .await;
        assert!(s.is_success(), "{path}: {s} {v}");
        v
    }

    async fn model(&self, model: &str) {
        self.ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"roles": {"embedding": {"provider_id": self.provider, "model": model}}})),
        )
        .await;
    }

    async fn embeddings(&self, on: bool) {
        self.ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"features": {"embeddings": on}})),
        )
        .await;
        // The PUT woke the server's worker if AI is on; keep it stopped.
        self.state.ai.shutdown();
    }

    /// Runs the queue (planning first) with a handle of its own.
    async fn run_queue(&self) -> usize {
        let ai = Ai::new(self.db.clone());
        ai.set_tuning(fast());
        ai.run_pending().await
    }

    /// `(document, page, source)` of the hits of `q` (as the reader).
    async fn search(&self, q: &str) -> Vec<(i64, i64, String)> {
        let (s, v) = self
            .send(
                Method::GET,
                &format!("/api/search?q={}", urlencode(q)),
                Some(&self.reader),
                "127.0.0.1",
                None,
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        hits(&v)
    }

    /// `total` and the hits of one page of results for `q` (as the reader)
    /// with extra query parameters (`&device=3`).
    async fn page_with(
        &self,
        q: &str,
        filter: &str,
        limit: usize,
        offset: usize,
    ) -> (usize, Vec<(i64, i64, String)>) {
        let (s, v) = self
            .send(
                Method::GET,
                &format!(
                    "/api/search?q={}&limit={limit}&offset={offset}{filter}",
                    urlencode(q)
                ),
                Some(&self.reader),
                "127.0.0.1",
                None,
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        (v["total"].as_u64().unwrap() as usize, hits(&v))
    }

    /// Every result of `q`, `limit` at a time: each page's `total` must
    /// agree.
    async fn all_pages(&self, q: &str, limit: usize) -> (usize, Vec<(i64, i64, String)>) {
        self.all_pages_with(q, "", limit).await
    }

    /// [`Self::all_pages`] with extra query parameters.
    async fn all_pages_with(
        &self,
        q: &str,
        filter: &str,
        limit: usize,
    ) -> (usize, Vec<(i64, i64, String)>) {
        let (total, mut all) = self.page_with(q, filter, limit, 0).await;
        while all.len() < total {
            let (t, more) = self.page_with(q, filter, limit, all.len()).await;
            assert_eq!(t, total, "offset {}", all.len());
            assert!(!more.is_empty(), "offset {} of {total}", all.len());
            all.extend(more);
        }
        assert_eq!(
            self.page_with(q, filter, limit, total).await.1,
            [],
            "nothing after the total"
        );
        (total, all)
    }

    fn coverage(&self) -> (i64, i64) {
        let conn = self.db.connect().unwrap();
        let st = embed::status(&conn).unwrap();
        (st.chunks, st.embedded)
    }
}

fn hits(v: &Value) -> Vec<(i64, i64, String)> {
    v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["document"]["id"].as_i64().unwrap(),
                h["page"].as_i64().unwrap(),
                h["source"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn urlencode(q: &str) -> String {
    q.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// ------------------------------------------------------------ tests --

#[tokio::test]
async fn a_paraphrase_finds_the_pump_out_page_only_with_hybrid_on() {
    let a = app().await;
    let pump = (a.pump_doc, 1, "semantic".to_owned());

    // Off: the text search alone, no AI call.
    let off = a.search(PARAPHRASE).await;
    assert!(!off.iter().any(|h| h.0 == a.pump_doc), "{off:?}");
    assert!(
        off.iter()
            .any(|h| (h.0, h.1) == (a.corpus.dishwasher_doc, 2)),
        "the text search still finds the drain page: {off:?}"
    );
    assert_eq!(a.run_queue().await, 0, "nothing is embedded while off");
    assert!(a.fake.calls("/v1/embeddings").is_empty());

    // On: the queue chunks and embeds every page in batches, one job per
    // document.
    a.embeddings(true).await;
    let ran = a.run_queue().await;
    assert_eq!(ran, 4, "one job per document");
    let (chunks, embedded) = a.coverage();
    assert_eq!((chunks, embedded), (11, 11));
    let calls = a.fake.calls("/v1/embeddings");
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|(m, _)| m == "embed-a"));
    let conn = a.db.connect().unwrap();
    let jobs = store::recent_jobs(&conn, 10).unwrap();
    assert!(
        jobs.iter()
            .all(|j| j.kind == embed::KIND && j.state == JobState::Done)
    );
    // Stored at unit length, int8, with model id, dimension and scale.
    let (model, dims, scale, len): (String, i64, f64, i64) = conn
        .query_row(
            "SELECT model, dims, scale, length(vec) FROM ai_vectors LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(model, format!("{}/embed-a", a.provider));
    assert_eq!((dims, len), (16, 16));
    assert!(scale > 0.0 && scale < 1.0 / 127.0 + 1e-6);
    // Planning again queues nothing: every key is done.
    assert_eq!(a.run_queue().await, 0);

    let on = a.search(PARAPHRASE).await;
    assert!(on.contains(&pump), "{on:?}");
    // The text matches are still there, and the label is only on the page
    // found by meaning alone.
    assert!(
        on.iter()
            .any(|h| (h.0, h.1) == (a.corpus.dishwasher_doc, 2) && h.2 != "semantic")
    );
    for h in on.iter().filter(|h| h.2 == "semantic") {
        assert!(!off.iter().any(|o| (o.0, o.1) == (h.0, h.1)), "{on:?}");
    }
    // Unrelated pages are not semantic matches.
    let descale = a.search("descale").await;
    assert!(!descale.iter().any(|h| h.0 == a.pump_doc), "{descale:?}");
    // The query embedding went through the client: ledgers and the
    // signed-in user.
    let usage = store::recent_usage(&conn, 100).unwrap();
    assert!(
        usage
            .iter()
            .any(|u| u.feature == "embeddings" && u.operation == "embed" && u.job_id.is_none())
    );
    let ledger = manualhive_db::outbound::list(&conn, 100, None, Some("ai")).unwrap();
    assert!(ledger.iter().any(|r| {
        r.url
            .as_deref()
            .is_some_and(|u| u.contains("/v1/embeddings"))
    }));
    // A repeated search uses the cached query vector.
    let before = a.fake.calls("/v1/embeddings").len();
    assert_eq!(a.search(PARAPHRASE).await, on);
    assert_eq!(a.fake.calls("/v1/embeddings").len(), before);

    // The best-pages answer fuses too.
    let (_, best) = a
        .send(
            Method::GET,
            &format!("/api/search/best?q={}", urlencode(PARAPHRASE)),
            Some(&a.reader),
            "127.0.0.1",
            None,
        )
        .await;
    assert!(hits(&best).len() <= 3);

    // Switched off again: the paraphrase no longer finds it.
    a.embeddings(false).await;
    let off_again = a.search(PARAPHRASE).await;
    assert!(!off_again.iter().any(|h| h.0 == a.pump_doc));
    assert_eq!(off_again, off);
}

#[tokio::test]
async fn codes_rank_identically_with_hybrid_on_and_off() {
    let a = app().await;
    let mut before = HashMap::new();
    for q in ["E24", "F05", "error E2", "drain pump E24"] {
        before.insert(q, a.search(q).await);
    }
    assert!(!before["E24"].is_empty());
    a.embeddings(true).await;
    a.run_queue().await;
    assert_eq!(a.coverage().0, a.coverage().1);
    let calls = a.fake.calls("/v1/embeddings").len();
    for q in ["E24", "F05", "error E2", "drain pump E24"] {
        let on = a.search(q).await;
        assert_eq!(on, before[q], "{q}");
        assert!(on.iter().all(|h| h.2 != "semantic"));
    }
    assert_eq!(
        a.fake.calls("/v1/embeddings").len(),
        calls,
        "code queries never embed the query"
    );
    assert_eq!(before["E24"][0].2, "code");
}

#[tokio::test]
async fn a_model_switch_re_embeds_and_bm25_covers_the_pages_not_done_yet() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    assert!(a.search(PARAPHRASE).await.iter().any(|h| h.0 == a.pump_doc));
    let jobs_before = store::recent_jobs(&a.db.connect().unwrap(), 50)
        .unwrap()
        .len();

    // Switch to embed-b (another dimension), with budget for one call
    // more today: one document is re-embedded, the rest waits.
    a.model("embed-b").await;
    let today = store::today(&a.db.connect().unwrap(), true)
        .unwrap()
        .requests;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"budget": {"daily_requests": today + 1}})),
    )
    .await;
    a.state.ai.shutdown();
    let ran = a.run_queue().await;
    assert!(ran >= 1, "{ran}");
    let conn = a.db.connect().unwrap();
    let new_model = format!("{}/embed-b", a.provider);
    let (_, embedded) = a.coverage();
    let total_chunks = a.coverage().0;
    assert!(
        embedded > 0 && embedded < total_chunks,
        "{embedded}/{total_chunks}"
    );
    // The jobs that hit the budget went back to the queue, uncharged.
    let jobs = store::recent_jobs(&conn, 50).unwrap();
    assert!(jobs.len() > jobs_before);
    let waiting: Vec<_> = jobs
        .iter()
        .filter(|j| j.payload["model"] == json!(new_model))
        .filter(|j| j.state == JobState::Queued)
        .collect();
    assert!(!waiting.is_empty());
    assert!(waiting.iter().all(|j| j.attempts == 0), "{waiting:?}");

    // Meanwhile: the old model's vectors are not used (other model), the
    // pump page (not re-embedded yet: it is the last document) is not a
    // semantic match, but every page is still found by its words.
    let mid = a.search(PARAPHRASE).await;
    assert!(!mid.iter().any(|h| h.0 == a.pump_doc), "{mid:?}");
    assert!(
        mid.iter()
            .any(|h| (h.0, h.1) == (a.corpus.dishwasher_doc, 2))
    );
    let pump_words = a.search("emergency hose").await;
    assert_eq!(pump_words[0].0, a.pump_doc);
    let coffee = a.search("Entkalkung").await;
    assert_eq!(coffee[0].0, a.corpus.coffee_doc);
    // The search embedded the query with the new model.
    let last = a.fake.calls("/v1/embeddings").pop().unwrap();
    assert_eq!(last.0, "embed-b");

    // With the budget raised the re-embedding finishes; the paraphrase
    // finds the pump page again, through embed-b's vectors.
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"budget": {"daily_requests": 0}})),
    )
    .await;
    a.state.ai.shutdown();
    a.run_queue().await;
    let (chunks, embedded) = a.coverage();
    assert_eq!(chunks, embedded);
    let models: Vec<(String, i64)> = conn
        .prepare("SELECT DISTINCT model, dims FROM ai_vectors")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(models, [(new_model, 24)]);
    assert!(a.search(PARAPHRASE).await.iter().any(|h| h.0 == a.pump_doc));

    // Back to embed-a: a new epoch, so everything is embedded again.
    a.model("embed-a").await;
    a.state.ai.shutdown();
    assert_eq!(a.run_queue().await, 4);
    assert_eq!(a.coverage(), (chunks, chunks));

    // Changed page text is chunked and embedded again.
    conn.execute(
        "UPDATE pages SET text = 'Drain the liquid with the pump.' WHERE document_id = ?1",
        [a.pump_doc],
    )
    .unwrap();
    assert_eq!(a.coverage().1, chunks - 1);
    assert_eq!(a.run_queue().await, 1);
    assert_eq!(a.coverage(), (chunks, chunks));
}

/// A job that makes several calls stops when today's budget runs
/// out between them; it goes back to the queue uncharged and carries on
/// where it stopped once there is budget again.
#[tokio::test]
async fn a_multi_call_job_stops_at_the_budget_and_resumes_later() {
    let a = app().await;
    let big = {
        let conn = a.db.connect().unwrap();
        let doc = manualhive_db::documents::insert_or_get(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 99),
                size: 1000,
                mime: "application/pdf".into(),
                original_filename: "big.pdf".into(),
                title: Some("Big manual".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        for p in 1..=40 {
            fixtures::add_page(
                &conn,
                doc,
                p,
                &format!("Section {p}: fold the towels"),
                "en",
                false,
            );
        }
        conn.execute("UPDATE documents SET status = 'ready'", [])
            .unwrap();
        doc
    };
    // Every other document first, then a budget of one more call.
    a.embeddings(true).await;
    {
        let conn = a.db.connect().unwrap();
        conn.execute(
            "UPDATE documents SET status = 'processing' WHERE id = ?1",
            [big],
        )
        .unwrap();
    }
    assert_eq!(a.run_queue().await, 4);
    let today = store::today(&a.db.connect().unwrap(), true)
        .unwrap()
        .requests;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"budget": {"daily_requests": today + 1}})),
    )
    .await;
    a.state.ai.shutdown();
    a.db.connect()
        .unwrap()
        .execute("UPDATE documents SET status = 'ready' WHERE id = ?1", [big])
        .unwrap();
    assert_eq!(a.run_queue().await, 1);
    let conn = a.db.connect().unwrap();
    let job = store::recent_jobs(&conn, 1).unwrap().remove(0);
    assert_eq!(job.payload["document_id"], json!(big));
    assert_eq!((job.state, job.attempts), (JobState::Queued, 0), "{job:?}");
    assert_eq!(a.coverage(), (51, 11 + embed::BATCH as i64));
    let q = a.ok(Method::GET, "/api/ai/queue", None).await;
    assert_eq!(q["budget"]["exhausted"], true);
    assert_eq!(q["embeddings"]["embedded"], json!(11 + embed::BATCH));
    // More budget: the rest (one call) is embedded.
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"budget": {"daily_requests": today + 2}})),
    )
    .await;
    a.state.ai.shutdown();
    assert_eq!(a.run_queue().await, 1);
    assert_eq!(a.coverage(), (51, 51));
    let job = store::job(&conn, job.id).unwrap();
    assert_eq!((job.state, job.attempts), (JobState::Done, 1));
    assert_eq!(job.result.unwrap()["embedded"], 40 - embed::BATCH);
}

#[tokio::test]
async fn work_that_keeps_failing_is_not_queued_again_by_the_planner() {
    let a = app().await;
    a.model("broken").await;
    a.embeddings(true).await;
    let failed = |a: &App| {
        store::recent_jobs(&a.db.connect().unwrap(), 50)
            .unwrap()
            .into_iter()
            .filter(|j| j.state == JobState::Failed && j.attempts == 3)
            .count()
    };
    for _ in 0..20 {
        a.run_queue().await;
        if failed(&a) == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(failed(&a), 4);
    let calls = a.fake.calls("/v1/embeddings").len();
    assert_eq!(a.run_queue().await, 0, "failed work stays failed");
    assert_eq!(a.fake.calls("/v1/embeddings").len(), calls);
    // Another model is new work.
    a.model("embed-a").await;
    a.state.ai.shutdown();
    assert_eq!(a.run_queue().await, 4);
    assert_eq!(a.coverage(), (11, 11));
}

#[tokio::test]
async fn guests_on_the_home_network_never_trigger_ai_calls() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    a.ok(
        Method::PUT,
        "/api/settings/lan-reader",
        Some(json!({"enabled": true, "ranges": ["192.168.0.0/16"]})),
    )
    .await;
    let calls = a.fake.calls("/v1/embeddings").len();
    let (s, v) = a
        .send(
            Method::GET,
            &format!("/api/search?q={}", urlencode(PARAPHRASE)),
            None,
            "192.168.1.5",
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let guest = hits(&v);
    assert!(!guest.iter().any(|h| h.2 == "semantic"), "{guest:?}");
    assert!(!guest.is_empty());
    assert_eq!(a.fake.calls("/v1/embeddings").len(), calls);
    // The signed-in reader gets the semantic match.
    assert!(a.search(PARAPHRASE).await.iter().any(|h| h.0 == a.pump_doc));
}

#[tokio::test]
async fn a_slow_or_failing_provider_never_holds_search_up() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    let reference = {
        a.embeddings(false).await;
        let r = a.search(PARAPHRASE).await;
        a.embeddings(true).await;
        r
    };
    let mut t = fast();
    t.search_timeout = Duration::from_millis(300);
    a.state.ai.set_tuning(t);
    // The model is switched to one that answers after 5 s: the vectors of
    // embed-a no longer count, so first make "slow" look embedded.
    a.model("slow").await;
    a.state.ai.shutdown();
    let conn = a.db.connect().unwrap();
    conn.execute(
        "UPDATE ai_vectors SET model = ?1",
        [format!("{}/slow", a.provider)],
    )
    .unwrap();
    let started = Instant::now();
    let r = a.search(PARAPHRASE).await;
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(r, reference, "BM25 only");
    // The failing provider is left alone for a while: no further call.
    let calls = a.fake.calls("/v1/embeddings").len();
    let started = Instant::now();
    assert_eq!(
        a.search("pump problems").await.len(),
        a.search("pump problems").await.len()
    );
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(a.fake.calls("/v1/embeddings").len(), calls);

    // A provider answering with errors: same, quietly.
    a.model("broken").await;
    a.state.ai.shutdown();
    conn.execute(
        "UPDATE ai_vectors SET model = ?1",
        [format!("{}/broken", a.provider)],
    )
    .unwrap();
    assert_eq!(a.search(PARAPHRASE).await, reference);
}

#[tokio::test]
async fn an_optional_reranker_reorders_the_best_results() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    let fused = a.search(PARAPHRASE).await;
    assert!(fused[0].0 != a.pump_doc, "{fused:?}");

    // Only OpenAI-compatible providers, and only existing ones.
    let (s, _) = a
        .send(
            Method::PUT,
            "/api/settings/ai",
            Some(&a.admin),
            "127.0.0.1",
            Some(json!({"reranker": {"provider_id": 999, "model": "r"}})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let v = a
        .ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"reranker": {"provider_id": a.provider, "model": "rerank-1"}})),
        )
        .await;
    assert_eq!(v["reranker"]["model"], "rerank-1");
    a.state.ai.shutdown();

    // The fake reranker puts the page mentioning an emergency first.
    let reranked = a.search(PARAPHRASE).await;
    assert_eq!(reranked[0].0, a.pump_doc, "{reranked:?}");
    let mut sorted_a = fused.clone();
    let mut sorted_b = reranked.clone();
    sorted_a.sort();
    sorted_b.sort();
    assert_eq!(sorted_a, sorted_b, "the same pages, reordered");
    let conn = a.db.connect().unwrap();
    assert!(
        store::recent_usage(&conn, 50)
            .unwrap()
            .iter()
            .any(|u| u.operation == "rerank" && u.model == "rerank-1" && u.tokens_in == 11)
    );
    assert!(
        manualhive_db::outbound::list(&conn, 100, None, Some("ai"))
            .unwrap()
            .iter()
            .any(|r| r.url.as_deref().is_some_and(|u| u.contains("/v1/rerank")))
    );
    // Code queries are never reranked.
    let reranks = a.fake.calls("/v1/rerank").len();
    a.search("E24").await;
    assert_eq!(a.fake.calls("/v1/rerank").len(), reranks);

    // A failing reranker leaves the fused order.
    a.fake.rerank_broken.store(true, Ordering::SeqCst);
    assert_eq!(a.search(PARAPHRASE).await, fused);

    // Removing it.
    let v = a
        .ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"reranker": null})),
        )
        .await;
    assert_eq!(v["reranker"], Value::Null);
}

/// A page of another space is never a semantic candidate nor sent
/// to the reranker for someone who is not a member there: the vector scan
/// and the reranker only see the caller's spaces.
#[tokio::test]
async fn semantic_and_reranker_candidates_stay_in_their_space() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"reranker": {"provider_id": a.provider, "model": "rerank-1"}})),
    )
    .await;
    a.state.ai.shutdown();
    // The washing machine manual moves to the holiday flat; the reader is
    // a member of Home only.
    {
        let conn = a.db.connect().unwrap();
        let flat = manualhive_db::spaces::create(&conn, "Holiday flat").unwrap();
        conn.execute(
            "UPDATE documents SET space_id = ?1 WHERE id = ?2",
            (flat.id, a.pump_doc),
        )
        .unwrap();
        // The vector scan leaves the flat's chunks out before scoring.
        let docs_scanned = |spaces: Option<Vec<i64>>| -> Vec<i64> {
            let mut chunks = Vec::new();
            vectors::scan(
                &conn,
                &format!("{}/embed-a", a.provider),
                16,
                &ScanFilter {
                    spaces,
                    ..Default::default()
                },
                |chunk, _, _| chunks.push(chunk),
            )
            .unwrap();
            chunks
                .iter()
                .map(|c| {
                    conn.query_row(
                        "SELECT document_id FROM ai_chunks WHERE id = ?1",
                        [c],
                        |r| r.get(0),
                    )
                    .unwrap()
                })
                .collect()
        };
        assert!(docs_scanned(None).contains(&a.pump_doc));
        let home = docs_scanned(Some(vec![manualhive_db::spaces::DEFAULT_SPACE_ID]));
        assert!(!home.is_empty() && !home.contains(&a.pump_doc));
        assert_eq!(docs_scanned(Some(vec![flat.id])), vec![a.pump_doc]);
    }
    a.state.search.sync().unwrap();
    let before = a.fake.calls("/v1/rerank").len();
    let found = a.search(PARAPHRASE).await;
    assert!(!found.iter().any(|h| h.0 == a.pump_doc), "{found:?}");
    let reranks = a.fake.calls("/v1/rerank");
    assert!(reranks.len() > before, "the reranker ran");
    for (_, sent) in &reranks[before..] {
        assert!(
            !sent.iter().any(|t| t.contains("emergency hose")),
            "a flat page reached the reranker: {sent:?}"
        );
    }
    // The admin (every space) still finds it by meaning.
    let (s, v) = a
        .send(
            Method::GET,
            &format!("/api/search?q={}", urlencode(PARAPHRASE)),
            Some(&a.admin),
            "127.0.0.1",
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(hits(&v).iter().any(|h| h.0 == a.pump_doc), "{v}");
}

/// Adds a finished document of `doc_type` with one page of `text`.
fn add_doc(a: &App, n: u64, doc_type: manualhive_core::DocType, text: &str) -> i64 {
    let conn = a.db.connect().unwrap();
    let id = manualhive_db::documents::insert_or_get(
        &conn,
        &manualhive_db::documents::NewDocument {
            space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
            sha256: format!("{n:064x}"),
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: format!("doc{n}.pdf"),
            title: Some(format!("Document {n}")),
            doc_type,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id;
    fixtures::add_page(&conn, id, 1, text, "en", false);
    conn.execute("UPDATE documents SET status = 'ready' WHERE id = ?1", [id])
        .unwrap();
    id
}

fn chunks_of(a: &App, doc: i64) -> (i64, i64) {
    let conn = a.db.connect().unwrap();
    conn.query_row(
        "SELECT count(*), (SELECT count(*) FROM ai_vectors v JOIN ai_chunks c ON c.id = v.chunk_id
                           WHERE c.document_id = ?1)
         FROM ai_chunks WHERE document_id = ?1",
        [doc],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

/// Every text the fake embedding model and reranker were sent.
fn sent_texts(a: &App) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in ["/v1/embeddings", "/v1/rerank"] {
        for (_, inputs) in a.fake.calls(path) {
            out.extend(inputs);
        }
    }
    out
}

/// The standing AI rule: receipts, warranty papers and links are
/// never chunked, embedded or sent to the reranker; a manual retyped to a
/// receipt loses its chunks and vectors at once.
#[tokio::test]
async fn receipts_warranty_papers_and_links_never_reach_a_model() {
    use manualhive_core::DocType;
    let a = app().await;
    let receipt = add_doc(
        &a,
        901,
        DocType::Receipt,
        "Receipt QUOKKARECEIPT: emergency drain pump for water, liquid hose, total 129.00",
    );
    let warranty = add_doc(
        &a,
        902,
        DocType::Warranty,
        "Warranty QUOKKAWARRANTY: emergency drain pump, water and liquid damage covered",
    );
    let link = add_doc(
        &a,
        903,
        DocType::WebManual,
        "Web manual QUOKKALINK: emergency drain pump, water and liquid",
    );
    {
        let conn = a.db.connect().unwrap();
        conn.execute("UPDATE documents SET kind = 'link' WHERE id = ?1", [link])
            .unwrap();
    }
    a.state.search.sync().unwrap();
    a.embeddings(true).await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"reranker": {"provider_id": a.provider, "model": "rerank-1"}})),
    )
    .await;
    a.state.ai.shutdown();
    a.run_queue().await;
    a.run_queue().await;

    for doc in [receipt, warranty, link] {
        assert_eq!(chunks_of(&a, doc), (0, 0), "document {doc} was chunked");
    }
    let (chunks, vectors) = chunks_of(&a, a.pump_doc);
    assert!(chunks > 0 && vectors == chunks, "{chunks} {vectors}");
    {
        let conn = a.db.connect().unwrap();
        let cov = vectors::coverage(&conn, None).unwrap();
        assert_eq!(cov.pages_waiting, 0, "never-read pages are not waiting");
    }

    // The signed-in reader's plain search still finds them by their words
    // (BM25, no model involved) ...
    let found = a.search(PARAPHRASE).await;
    assert!(found.iter().any(|h| h.0 == receipt), "{found:?}");
    assert!(
        found.iter().any(|h| h.0 == a.pump_doc && h.2 == "semantic"),
        "{found:?}"
    );
    // ... but the reranker ran without their text.
    assert!(!a.fake.calls("/v1/rerank").is_empty(), "the reranker ran");
    let sent = sent_texts(&a);
    assert!(
        sent.iter().any(|t| t.contains("emergency hose")),
        "{sent:?}"
    );
    for word in ["QUOKKARECEIPT", "QUOKKAWARRANTY", "QUOKKALINK", "129.00"] {
        assert!(
            !sent.iter().any(|t| t.contains(word)),
            "{word} was sent to a model: {sent:?}"
        );
    }

    // Retyping the manual to a receipt removes its chunks and vectors at
    // once, and its pages are never chunked again.
    let (s, v) = a
        .send(
            Method::PUT,
            &format!("/api/documents/{}", a.pump_doc),
            Some(&a.admin),
            "127.0.0.1",
            Some(json!({"title": "Washing machine receipt", "doc_type": "receipt"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(chunks_of(&a, a.pump_doc), (0, 0));
    let before = a.fake.calls("/v1/embeddings").len();
    a.run_queue().await;
    assert_eq!(chunks_of(&a, a.pump_doc), (0, 0));
    for (_, inputs) in a.fake.calls("/v1/embeddings").iter().skip(before) {
        assert!(
            !inputs.iter().any(|t| t.contains("emergency hose")),
            "{inputs:?}"
        );
    }
    // Found by meaning no more, and never reranked.
    let reranks = a.fake.calls("/v1/rerank").len();
    let found = a.search(PARAPHRASE).await;
    assert!(
        !found.iter().any(|h| h.0 == a.pump_doc && h.2 == "semantic"),
        "{found:?}"
    );
    for (_, inputs) in a.fake.calls("/v1/rerank").iter().skip(reranks) {
        assert!(
            !inputs.iter().any(|t| t.contains("emergency hose")),
            "{inputs:?}"
        );
    }

    // Retyped back to a manual, it is embedded again by
    // itself, under a job key that carries the retype counter (`|r1`).
    let (s, v) = a
        .send(
            Method::PUT,
            &format!("/api/documents/{}", a.pump_doc),
            Some(&a.admin),
            "127.0.0.1",
            Some(json!({"title": "Washing machine manual", "doc_type": "manual"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    a.run_queue().await;
    let (chunks, vectors) = chunks_of(&a, a.pump_doc);
    assert!(
        chunks > 0 && vectors > 0,
        "{chunks} chunks, {vectors} vectors"
    );
    let keys: Vec<String> = {
        let conn = a.db.connect().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT dedupe_key FROM ai_jobs
                 WHERE kind = 'embed_document'
                   AND json_extract(payload, '$.document_id') = ?1
                 ORDER BY id",
            )
            .unwrap();
        stmt.query_map([a.pump_doc], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert!(
        keys.first().is_some_and(|k| !k.contains("|r")),
        "the first key has no suffix: {keys:?}"
    );
    assert!(
        keys.last().is_some_and(|k| k.ends_with("|r1")),
        "the job after the round trip ends in |r1: {keys:?}"
    );
}

#[tokio::test]
async fn filters_apply_to_semantic_matches_and_paging_stays_consistent() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    // Scoped to the dishwasher: the washing machine page is not offered.
    let (_, v) = a
        .send(
            Method::GET,
            &format!(
                "/api/search?q={}&device={}",
                urlencode(PARAPHRASE),
                a.corpus.dishwasher
            ),
            Some(&a.reader),
            "127.0.0.1",
            None,
        )
        .await;
    assert!(hits(&v).iter().all(|h| h.0 == a.corpus.dishwasher_doc));
    // Pages of one search, one at a time, add up to the whole list.
    let (_, all) = a
        .send(
            Method::GET,
            &format!("/api/search?q={}&limit=50", urlencode(PARAPHRASE)),
            Some(&a.reader),
            "127.0.0.1",
            None,
        )
        .await;
    let all_hits = hits(&all);
    assert_eq!(all["total"].as_u64().unwrap() as usize, all_hits.len());
    let mut paged = Vec::new();
    for offset in 0..all_hits.len() {
        let (_, v) = a
            .send(
                Method::GET,
                &format!(
                    "/api/search?q={}&limit=1&offset={offset}",
                    urlencode(PARAPHRASE)
                ),
                Some(&a.reader),
                "127.0.0.1",
                None,
            )
            .await;
        paged.extend(hits(&v));
    }
    assert_eq!(paged, all_hits);
}

/// More text matches than the fusion window, and a page the text search
/// ranks below the window that also matches by meaning: it is listed once,
/// as a text match with its text snippet, and paging through everything
/// gives each page once, adding up to `total`.
#[tokio::test]
async fn a_text_match_below_the_window_is_listed_once_and_as_text() {
    const Q: &str = "drain hose problems";
    let a = app().await;
    {
        let conn = a.db.connect().unwrap();
        let doc = manualhive_db::documents::insert_or_get(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 98),
                size: 1000,
                mime: "application/pdf".into(),
                original_filename: "hoses.pdf".into(),
                title: Some("Hose guide".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        // Strong text matches that mean something else (no drain, no water).
        for p in 1..=70 {
            fixtures::add_page(
                &conn,
                doc,
                p,
                "Hose problems: check the hose for problems, hose problems listed.",
                "en",
                false,
            );
        }
        conn.execute("UPDATE documents SET status = 'ready'", [])
            .unwrap();
    }
    a.state.search.sync().unwrap();
    let pump = |h: &(i64, i64, String)| (h.0, h.1) == (a.pump_doc, 1);

    // Text only: the pump page ("emergency hose") is ranked below the
    // window.
    let (off_total, off) = a.all_pages(Q, 50).await;
    assert!(off_total > search_window() + 10, "{off_total}");
    let at = off.iter().position(pump).unwrap();
    assert!(at >= search_window(), "ranked {at}");

    a.embeddings(true).await;
    a.run_queue().await;
    let (total, on) = a.all_pages(Q, 50).await;
    // Found by meaning too (it moves up), but it is a text match: once,
    // labelled as such, with the text snippet.
    let mine: Vec<_> = on.iter().filter(|h| pump(h)).collect();
    assert_eq!(mine.len(), 1, "{on:?}");
    assert_eq!(mine[0].2, "text");
    let now_at = on.iter().position(pump).unwrap();
    assert!(now_at < 20, "fused rank {now_at}");
    let (_, v) = a
        .send(
            Method::GET,
            &format!("/api/search?q={}&limit=20", urlencode(Q)),
            Some(&a.reader),
            "127.0.0.1",
            None,
        )
        .await;
    let hit = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["document"]["id"] == json!(a.pump_doc))
        .unwrap();
    assert!(
        !hit["snippet"]["highlights"].as_array().unwrap().is_empty(),
        "the text snippet: {hit}"
    );
    // Each page once; the total counts the pages found by meaning alone on
    // top of the text matches.
    let keys: std::collections::HashSet<(i64, i64)> = on.iter().map(|h| (h.0, h.1)).collect();
    assert_eq!(keys.len(), on.len(), "{on:?}");
    assert_eq!(on.len(), total);
    let semantic: Vec<_> = on.iter().filter(|h| h.2 == "semantic").collect();
    assert_eq!(total, off_total + semantic.len());
    for h in &semantic {
        assert!(!off.iter().any(|o| (o.0, o.1) == (h.0, h.1)), "{h:?}");
    }
    let off_keys: std::collections::HashSet<(i64, i64)> = off.iter().map(|h| (h.0, h.1)).collect();
    assert!(off_keys.is_subset(&keys));
    // Other page sizes cut the same list.
    for limit in [7, 1] {
        let (t, other) = a.all_pages(Q, limit).await;
        assert_eq!((t, &other), (total, &on), "limit {limit}");
    }
}

/// The same with a device filter, in-document search and "My language
/// only" (BACKLOG P3-3r2/3): the filter applies to the semantic matches
/// as well, every page comes once and the pages add up to `total` at any
/// page size.
#[tokio::test]
async fn filtered_hybrid_results_over_the_window_page_consistently() {
    const Q: &str = "drain hose problems";
    let a = app().await;
    let (hoses, device) = {
        let conn = a.db.connect().unwrap();
        manualhive_db::settings::set(&conn, manualhive_db::settings::LANGUAGES, &["en", "de"])
            .unwrap();
        let doc = manualhive_db::documents::insert_or_get(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 98),
                size: 1000,
                mime: "application/pdf".into(),
                original_filename: "hoses.pdf".into(),
                title: Some("Hose guide".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        for p in 1..=70 {
            fixtures::add_page(
                &conn,
                doc,
                p,
                "Hose problems: check the hose for problems, hose problems listed.",
                "en",
                false,
            );
        }
        // German pages that match too (the words are the same).
        for p in 71..=75 {
            fixtures::add_page(
                &conn,
                doc,
                p,
                "Schlauch: hose problems beim Ablauf, drain hose prüfen.",
                "de",
                false,
            );
        }
        conn.execute("UPDATE documents SET status = 'ready'", [])
            .unwrap();
        let device = manualhive_db::devices::create(
            &conn,
            manualhive_db::spaces::DEFAULT_SPACE_ID,
            &manualhive_db::devices::DeviceInput {
                name: "Washer".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        manualhive_db::documents::link(&conn, device, doc).unwrap();
        manualhive_db::documents::link(&conn, device, a.pump_doc).unwrap();
        (doc, device)
    };
    a.state.search.sync().unwrap();
    a.embeddings(true).await;
    a.run_queue().await;
    let pump = |h: &(i64, i64, String)| (h.0, h.1) == (a.pump_doc, 1);
    // Every page once, adding up to the total, the same at any page size.
    let consistent = async |filter: &str| -> Vec<(i64, i64, String)> {
        let (total, all) = a.all_pages_with(Q, filter, 50).await;
        let keys: std::collections::HashSet<(i64, i64)> = all.iter().map(|h| (h.0, h.1)).collect();
        assert_eq!(keys.len(), all.len(), "{filter}: {all:?}");
        assert_eq!(all.len(), total, "{filter}");
        assert!(total > search_window(), "{filter}: {total}");
        for limit in [7, 1] {
            let (t, other) = a.all_pages_with(Q, filter, limit).await;
            assert_eq!((t, &other), (total, &all), "{filter} limit {limit}");
        }
        all
    };

    // The device: its two documents only; the pump page once, as text.
    let on = consistent(&format!("&device={device}")).await;
    assert!(
        on.iter().all(|h| h.0 == hoses || h.0 == a.pump_doc),
        "{on:?}"
    );
    let mine: Vec<_> = on.iter().filter(|h| pump(h)).collect();
    assert_eq!(mine.len(), 1, "{on:?}");
    assert_eq!(mine[0].2, "text");
    assert!(on.iter().position(pump).unwrap() < 20);

    // In-document search: the hose guide's 75 pages, nothing else.
    let inside = consistent(&format!("&document={hoses}")).await;
    assert!(inside.iter().all(|h| h.0 == hoses), "{inside:?}");
    assert_eq!(inside.len(), 75);

    // "My language only" (English): no German page, the pump page once.
    let (s, v) = a
        .send(
            Method::PUT,
            "/api/me/preferences",
            Some(&a.reader),
            "127.0.0.1",
            Some(json!({"language_only": "en"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let english = consistent("").await;
    assert!(
        !english.iter().any(|h| h.0 == hoses && h.1 > 70),
        "{english:?}"
    );
    assert_eq!(english.iter().filter(|h| pump(h)).count(), 1);
    let english_device = consistent(&format!("&device={device}")).await;
    assert_eq!(english_device.len(), 71, "{english_device:?}");
    // Ignoring the preference brings the German pages back.
    let all = consistent("&all_languages=true").await;
    assert_eq!(all.iter().filter(|h| h.0 == hoses && h.1 > 70).count(), 5);
}

fn search_window() -> usize {
    manualhive_server::api::search::HYBRID_WINDOW
}

/// A reranker that accepts the connection and never answers: the first
/// search waits for the timeout, then the reranker is left alone for a
/// while and searches are quick again (in the fused order).
#[tokio::test]
async fn a_hanging_reranker_costs_one_search_the_timeout() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    let fused = a.search(PARAPHRASE).await;

    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_addr = silent.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    {
        let accepted = accepted.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = silent.accept().await {
                accepted.fetch_add(1, Ordering::SeqCst);
                held.push(s);
            }
        });
    }
    let p = a
        .ok(
            Method::POST,
            "/api/ai/providers",
            Some(json!({"kind": "openai", "name": "Silent", "base_url": format!("http://{silent_addr}")})),
        )
        .await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"reranker": {"provider_id": p["id"], "model": "hang"}})),
    )
    .await;
    a.state.ai.shutdown();
    let timeout = Duration::from_millis(1000);
    let mut t = fast();
    t.search_timeout = timeout;
    a.state.ai.set_tuning(t);

    let started = Instant::now();
    assert_eq!(a.search(PARAPHRASE).await, fused);
    let first = started.elapsed();
    assert!(first >= timeout, "the reranker was asked: {first:?}");
    assert!(first < timeout * 4, "{first:?}");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    // The later searches do not wait for the reranker: `accepted` staying
    // at 1 proves it is not asked; the time only shows no search waits a
    // whole timeout (a tighter bound was flaky under a loaded debug build).
    for _ in 0..4 {
        let started = Instant::now();
        assert_eq!(a.search(PARAPHRASE).await, fused);
        let took = started.elapsed();
        assert!(took < timeout, "{took:?}");
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "not asked again");
}

/// A document whose embedding job is still queued or running gets no
/// second job when its text changes: that job embeds the new chunks too,
/// so no chunk is embedded twice.
#[tokio::test]
async fn a_document_with_embedding_work_under_way_gets_no_second_job() {
    let a = app().await;
    a.embeddings(true).await;
    let ai = Ai::new(a.db.clone());
    ai.set_tuning(fast());
    assert_eq!(embed::plan(&ai).await, 4);
    let conn = a.db.connect().unwrap();
    let change = |text: &str| {
        conn.execute(
            "UPDATE pages SET text = ?2 WHERE document_id = ?1",
            manualhive_db::rusqlite::params![a.pump_doc, text],
        )
        .unwrap();
    };
    let set_state = |state: &str| {
        conn.execute(
            "UPDATE ai_jobs SET state = ?2
             WHERE json_extract(payload, '$.document_id') = ?1",
            manualhive_db::rusqlite::params![a.pump_doc, state],
        )
        .unwrap();
    };
    // New text (a new chunk, so a new key), but the job is still queued.
    change("Drain the liquid with the pump.");
    assert_eq!(embed::plan(&ai).await, 0);
    // Or running.
    set_state("running");
    change("Drain the liquid with the pump, then close the flap.");
    assert_eq!(embed::plan(&ai).await, 0);
    set_state("queued");
    // The queued jobs embed everything, each chunk once.
    assert_eq!(a.run_queue().await, 4);
    let (chunks, embedded) = a.coverage();
    assert_eq!(chunks, embedded);
    let sent: usize = a
        .fake
        .calls("/v1/embeddings")
        .iter()
        .map(|(_, inputs)| inputs.len())
        .sum();
    assert_eq!(sent as i64, chunks);
    // Once that work is done, a change is new work again.
    change("Pump out the water.");
    assert_eq!(embed::plan(&ai).await, 1);
}

/// Exact vector search over 20,000 chunks of 768 dimensions, streamed
/// from SQLite: the plan's budget is 300 ms in the dev container (run in
/// release: `cargo test --release -p manualhive-server --test semantic --
/// --ignored --nocapture`).
#[test]
#[ignore = "benchmark; run in release"]
fn benchmark_20000_chunks_of_768_dims() {
    const CHUNKS: usize = 20_000;
    const DIMS: usize = 768;
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    let mut conn = db.connect().unwrap();
    {
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO documents (id, space_id, sha256, size, mime, original_filename, status)
             VALUES (1, 1, ?1, 1, 'application/pdf', 'b.pdf', 'ready')",
            [format!("{:064x}", 1)],
        )
        .unwrap();
        let mut page = tx
            .prepare("INSERT INTO pages (id, document_id, page_no, text) VALUES (?1, 1, ?1, 'x')")
            .unwrap();
        let mut chunk = tx
            .prepare(
                "INSERT INTO ai_chunks (id, page_id, document_id, page_no, seq, text)
                 VALUES (?1, ?2, 1, ?2, ?3, 'chunk text of a realistic length for a page')",
            )
            .unwrap();
        for i in 0..CHUNKS as i64 {
            let p = i / 10 + 1;
            if i % 10 == 0 {
                page.execute([p]).unwrap();
            }
            chunk.execute([i + 1, p, i % 10]).unwrap();
        }
        drop((page, chunk));
        tx.commit().unwrap();
    }
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 2001) as f32 / 1000.0 - 1.0
    };
    for batch in 0..CHUNKS / 1000 {
        let vs: Vec<NewVector> = (0..1000)
            .map(|i| {
                let v: Vec<f32> = (0..DIMS).map(|_| rnd()).collect();
                let (scale, q) = embed::quantize(&v);
                NewVector {
                    chunk_id: (batch * 1000 + i + 1) as i64,
                    scale,
                    bytes: embed::to_bytes(&q),
                }
            })
            .collect();
        vectors::store_vectors(&mut conn, "1/bench", &vs).unwrap();
    }
    drop(conn);
    let query = QueryVector::new(&(0..DIMS).map(|_| rnd()).collect::<Vec<_>>());
    let rss = || {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            })
            .unwrap_or(0)
    };
    let rss_before = rss();
    let mut times = Vec::new();
    for _ in 0..5 {
        // A fresh connection each time, as a search makes.
        let conn = db.connect().unwrap();
        let t = Instant::now();
        let top = embed::top_chunks(&conn, "1/bench", &query, &ScanFilter::default(), 100).unwrap();
        times.push(t.elapsed());
        assert_eq!(top.len(), 100);
        assert!(top.windows(2).all(|w| w[0].1 >= w[1].1));
    }
    let best = times.iter().min().unwrap();
    let rss_after = rss();
    println!("vector scan of {CHUNKS} x {DIMS}: runs {times:?}, best {best:?}");
    println!(
        "RSS before the scans {} KiB, after {} KiB ({} MiB of vectors scanned 5 times)",
        rss_before,
        rss_after,
        CHUNKS * DIMS * 5 / (1024 * 1024)
    );
    // The scan streams: memory does not grow with the vectors scanned.
    assert!(
        rss_after < rss_before + 8 * 1024,
        "{rss_before} -> {rss_after} KiB"
    );
    assert!(
        times[1..].iter().all(|t| *t < Duration::from_millis(300)),
        "{times:?}"
    );
}

#[tokio::test]
async fn a_page_found_by_meaning_in_its_ai_text_is_labelled_as_ai_text() {
    let a = app().await;
    let doc = {
        let conn = a.db.connect().unwrap();
        let doc = manualhive_db::documents::insert_or_get(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 78),
                size: 1000,
                mime: "application/pdf".into(),
                original_filename: "tub.pdf".into(),
                title: Some("Tub manual".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        fixtures::add_page(
            &conn,
            doc,
            1,
            "Figure 3 shows the tub and the hose.",
            "en",
            false,
        );
        conn.execute("UPDATE documents SET status = 'ready' WHERE id = ?1", [doc])
            .unwrap();
        let page = manualhive_db::pages::get(&conn, doc, 1).unwrap().id;
        // AI text (written by an earlier ingest run) that says what the
        // figure shows; its keywords and questions are part of the chunk.
        manualhive_db::ai_text::store_page(
            &conn,
            page,
            "en",
            &manualhive_db::ai_text::PageContent {
                summary: "Emptying the remaining fluid from the tub.".into(),
                keywords: vec!["emptying".into()],
                questions: vec!["How is the fluid emptied?".into()],
            },
            &manualhive_db::ai_text::Provenance {
                model: "1/chat".into(),
                prompt_version: 1,
                generated_at: 1,
            },
            0,
            manualhive_db::ai_text::Write::Background,
        )
        .unwrap();
        doc
    };
    a.state.search.sync().unwrap();
    a.embeddings(true).await;
    a.run_queue().await;
    let (s, v) = a
        .send(
            Method::GET,
            &format!("/api/search?q={}", urlencode(PARAPHRASE)),
            Some(&a.reader),
            "127.0.0.1",
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let hit = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["document"]["id"] == json!(doc))
        .unwrap_or_else(|| panic!("found by meaning: {v}"));
    assert_eq!(hit["source"], "semantic");
    // The chunk holds summaries, keywords and questions: a generic label.
    assert_eq!(hit["ai"]["kind"], "text", "{hit}");
}

#[tokio::test]
async fn changing_or_removing_a_provider_ends_the_search_pause() {
    let a = app().await;
    a.embeddings(true).await;
    a.run_queue().await;
    // The model now fails; make its vectors look present so search asks it.
    a.model("broken").await;
    a.state.ai.shutdown();
    let conn = a.db.connect().unwrap();
    conn.execute(
        "UPDATE ai_vectors SET model = ?1",
        [format!("{}/broken", a.provider)],
    )
    .unwrap();
    let calls = || a.fake.calls("/v1/embeddings").len();
    let before = calls();
    a.search(PARAPHRASE).await;
    assert_eq!(calls(), before + 1, "asked once");
    a.search("pump problems").await;
    assert_eq!(calls(), before + 1, "then left alone for a while");

    // Changing the provider ends the pause: the next search asks again.
    a.ok(
        Method::PUT,
        &format!("/api/ai/providers/{}", a.provider),
        Some(json!({"name": "Local (fixed)"})),
    )
    .await;
    a.state.ai.shutdown();
    a.search("pump problems again").await;
    assert_eq!(calls(), before + 2, "asked again after the change");
    a.search("pump problems once more").await;
    assert_eq!(calls(), before + 2, "paused again");

    // So does removing a provider (here another, unused one).
    let other = a
        .ok(
            Method::POST,
            "/api/ai/providers",
            Some(json!({"kind": "openai", "name": "Other", "base_url": "http://127.0.0.1:9"})),
        )
        .await;
    a.state.ai.shutdown();
    let (s, _) = a
        .send(
            Method::DELETE,
            &format!("/api/ai/providers/{}", other["id"]),
            Some(&a.admin),
            "127.0.0.1",
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    a.state.ai.shutdown();
    a.search("drain trouble").await;
    assert_eq!(calls(), before + 3, "asked again after the removal");
}
