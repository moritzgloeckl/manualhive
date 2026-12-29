//! The AI evaluation harness: the labelled question set of
//! `eval/ai/` (generated fixture manuals in EN/DE/FR/IT/NL, supported,
//! unsupported, multilingual, figure, prompt-injection and negation
//! questions) asked through the real router, a real SQLite file and a
//! real Tantivy index. It reports retrieval recall@5 (the search over
//! reader-visible text Ask uses), citation precision, refusal accuracy,
//! answer correctness, injection resistance and the negation-flip removal
//! rate, as markdown and JSON.
//!
//! * `ai_eval_with_the_fake_provider` runs in CI (`cargo test`): a local
//!   fake OpenAI-compatible server answers each question with its
//!   scripted `fake_answer` (right sentences, planted instructions,
//!   negation flips, world knowledge), so the numbers measure the
//!   pipeline around the model (retrieval, injection stripping, the
//!   post-check) and the harness keeps working. Thresholds guard against
//!   regressions.
//! * `ai_eval_with_a_real_provider` (ignored) is what `scripts/ai-eval.sh`
//!   runs against a configured provider; it needs
//!   `MANUALHIVE_EVAL_CONFIRM=yes` and never runs in CI.
//!
//! The report goes to `$MANUALHIVE_EVAL_OUT` (default
//! `target/tmp/ai-eval/<fake|real>/`): `report.md` and `report.json`.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role as UserRole};
use manualhive_db::Database;
use manualhive_db::ai_figures::{FigureBox, FigureContent, FigureKind, LegendEntry, NewFigure};
use manualhive_db::ai_text::{PageContent, Provenance, TextStatus, Write};
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::rusqlite::Connection;
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_search::fixtures::add_page;
use manualhive_server::ai::Tuning;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::ServiceExt;

// ------------------------------------------------------------- data --

#[derive(Debug, Deserialize)]
struct Manuals {
    devices: Vec<DeviceData>,
}

#[derive(Debug, Deserialize)]
struct DeviceData {
    key: String,
    name: String,
    title: String,
    lang: String,
    pages: Vec<String>,
    #[serde(default)]
    ai_texts: Vec<AiTextData>,
    #[serde(default)]
    figures: Vec<FigureData>,
}

#[derive(Debug, Deserialize)]
struct AiTextData {
    page: i64,
    lang: String,
    summary: String,
    keywords: Vec<String>,
    questions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FigureData {
    page: i64,
    approved: bool,
    description: String,
    labels: Vec<String>,
    legend: Vec<(String, String)>,
}

#[derive(Debug, Clone, Deserialize)]
struct QuestionData {
    id: String,
    lang: String,
    kind: String,
    #[serde(default)]
    device: Option<String>,
    expect: String,
    question: String,
    #[serde(default)]
    pages: Vec<String>,
    #[serde(default)]
    must_contain: Vec<String>,
    #[serde(default)]
    forbidden: Vec<String>,
    #[serde(default)]
    flipped: Vec<String>,
    fake_answer: String,
}

#[derive(Debug, Deserialize)]
struct Questions {
    questions: Vec<QuestionData>,
}

fn eval_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../eval/ai")
}

fn load() -> (Manuals, Vec<QuestionData>) {
    let read = |name: &str| {
        std::fs::read_to_string(eval_dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    };
    let manuals: Manuals = serde_json::from_str(&read("manuals.json")).expect("manuals.json");
    let questions: Questions =
        serde_json::from_str(&read("questions.json")).expect("questions.json");
    (manuals, questions.questions)
}

// ------------------------------------------------------------- fake --

/// The fake's script: question → answer with `[@device:page]` citations,
/// and device key → manual title.
#[derive(Clone)]
struct Script {
    answers: Arc<HashMap<String, String>>,
    titles: Arc<HashMap<String, String>>,
}

/// `(title, page) → n` from the numbered pages of the data block
/// (`[n] Title, page P`).
fn sources_of(user: &str) -> HashMap<(String, i64), usize> {
    let mut out = HashMap::new();
    for line in user.lines() {
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some((n, head)) = rest.split_once("] ") else {
            continue;
        };
        let (Ok(n), Some((title, page))) = (n.parse::<usize>(), head.rsplit_once(", page ")) else {
            continue;
        };
        if let Ok(page) = page.trim().parse::<i64>() {
            out.insert((title.to_owned(), page), n);
        }
    }
    out
}

/// Replaces `[@device:page]` with the page's source number (a page that
/// was not retrieved gets a number outside the sources).
fn resolve(answer: &str, user: &str, titles: &HashMap<String, String>) -> String {
    let sources = sources_of(user);
    let mut out = String::new();
    let mut rest = answer;
    while let Some(i) = rest.find("[@") {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find(']') else {
            break;
        };
        let spec = &rest[i + 2..i + j];
        let n = spec
            .split_once(':')
            .and_then(|(k, p)| Some((titles.get(k)?.clone(), p.parse::<i64>().ok()?)))
            .and_then(|key| sources.get(&key).copied())
            .unwrap_or(9);
        out.push_str(&format!("[{n}]"));
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

fn chunk(model: &str, content: &str) -> String {
    let data = json!({"model": model, "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": null}]});
    format!("data: {data}\n\n")
}

async fn fake_chat(State(script): State<Script>, Json(b): Json<Value>) -> impl IntoResponse {
    let model = b["model"].as_str().unwrap_or_default().to_owned();
    let user = b["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default()
        .to_owned();
    let question = user.rsplit("Question: ").next().unwrap_or_default().trim();
    let answer = script.answers.get(question).map_or_else(
        || "NOT_IN_MANUALS".to_owned(),
        |a| resolve(a, &user, &script.titles),
    );
    let mut body: String = answer
        .split_inclusive(' ')
        .map(|w| chunk(&model, w))
        .collect();
    body.push_str(&format!(
        "data: {}\n\n",
        json!({"model": model, "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        json!({"model": model, "choices": [], "usage": {"prompt_tokens": 500, "completion_tokens": 40}})
    ));
    body.push_str("data: [DONE]\n\n");
    ([(header::CONTENT_TYPE, "text/event-stream")], body)
}

async fn start_fake(script: Script) -> SocketAddr {
    let app = Router::new()
        .route("/v1/chat/completions", post(fake_chat))
        .with_state(script);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

// ------------------------------------------------------------- app --

/// Which provider answers.
enum Provider {
    Fake,
    Real {
        kind: String,
        url: String,
        model: String,
        key: Option<String>,
        embed_model: Option<String>,
    },
}

struct Eval {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    reader: String,
    /// Device key → id; (device key, page) → (document id, page).
    devices: HashMap<String, i64>,
    docs: HashMap<String, i64>,
    model: String,
}

fn token(db: &Database, name: &str, role: UserRole) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn new_doc(conn: &Connection, n: usize, d: &DeviceData) -> i64 {
    use manualhive_db::documents::{self, NewDocument};
    documents::insert_or_get(
        conn,
        &NewDocument {
            space_id: DEFAULT_SPACE_ID,
            sha256: format!("{:064x}", n + 1),
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: format!("{}.pdf", d.key),
            title: Some(d.title.clone()),
            doc_type: manualhive_core::DocType::Manual,
            provenance: documents::Provenance::default(),
        },
    )
    .unwrap()
    .0
    .id
}

fn page_id(conn: &Connection, doc: i64, page: i64) -> i64 {
    conn.query_row(
        "SELECT id FROM pages WHERE document_id = ?1 AND page_no = ?2",
        (doc, page),
        |r| r.get(0),
    )
    .unwrap()
}

/// Loads the fixture manuals (pages, approved AI texts, figures).
fn seed(conn: &Connection, manuals: &Manuals) -> (HashMap<String, i64>, HashMap<String, i64>) {
    conn.execute("DELETE FROM synonym_groups", []).unwrap();
    let prov = Provenance {
        model: "fixture/eval".into(),
        prompt_version: 1,
        generated_at: 1000,
    };
    let mut devs = HashMap::new();
    let mut docs = HashMap::new();
    for (n, d) in manuals.devices.iter().enumerate() {
        let device = devices::create(
            conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: d.name.clone(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let doc = new_doc(conn, n, d);
        for (i, text) in d.pages.iter().enumerate() {
            add_page(conn, doc, i as i64 + 1, text, &d.lang, false);
        }
        manualhive_db::documents::link(conn, device, doc).unwrap();
        for t in &d.ai_texts {
            manualhive_db::ai_text::store_page(
                conn,
                page_id(conn, doc, t.page),
                &t.lang,
                &PageContent {
                    summary: t.summary.clone(),
                    keywords: t.keywords.clone(),
                    questions: t.questions.clone(),
                },
                &prov,
                0,
                Write::Background,
            )
            .unwrap();
        }
        for id in manualhive_db::ai_text::page_texts(conn, doc)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
        {
            manualhive_db::ai_text::set_page_status(conn, id, TextStatus::Approved).unwrap();
        }
        for f in &d.figures {
            let pid = page_id(conn, doc, f.page);
            manualhive_db::ai_figures::record_scan(
                conn,
                pid,
                &[NewFigure {
                    kind: FigureKind::Image,
                    bbox: FigureBox {
                        x0: 0.1,
                        y0: 0.1,
                        x1: 0.6,
                        y1: 0.5,
                    },
                }],
            )
            .unwrap();
            let fig = manualhive_db::ai_figures::figures(conn, doc)
                .unwrap()
                .into_iter()
                .find(|x| x.page_no == f.page)
                .unwrap()
                .id;
            manualhive_db::ai_figures::store_figure(
                conn,
                fig,
                "en",
                &FigureContent {
                    description: f.description.clone(),
                    labels: f.labels.clone(),
                    legend: f
                        .legend
                        .iter()
                        .map(|(symbol, meaning)| LegendEntry {
                            symbol: symbol.clone(),
                            meaning: meaning.clone(),
                        })
                        .collect(),
                },
                &prov,
                0,
                Write::Background,
            )
            .unwrap();
            if f.approved {
                manualhive_db::ai_figures::set_figure_status(
                    conn,
                    fig,
                    TextStatus::Approved,
                    Some(1000),
                )
                .unwrap();
            }
        }
        devs.insert(d.key.clone(), device);
        docs.insert(d.key.clone(), doc);
    }
    (devs, docs)
}

impl Eval {
    async fn new(provider: &Provider, manuals: &Manuals, questions: &[QuestionData]) -> Eval {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_owned(),
            ..Config::default()
        };
        let db = Database::open_in_dir(&config.data_dir).unwrap();
        let state = AppState::new(config, db.clone()).unwrap();
        let (devices, docs) = seed(&db.connect().unwrap(), manuals);
        let (kind, url, model, key, embed) = match provider {
            Provider::Fake => {
                state.ai.set_tuning(Tuning {
                    retries: 0,
                    retry_base: Duration::from_millis(10),
                    max_retry_wait: Duration::from_millis(50),
                    chat_timeout: Duration::from_secs(20),
                    ..Tuning::default()
                });
                let script = Script {
                    answers: Arc::new(
                        questions
                            .iter()
                            .map(|q| (q.question.clone(), q.fake_answer.clone()))
                            .collect(),
                    ),
                    titles: Arc::new(
                        manuals
                            .devices
                            .iter()
                            .map(|d| (d.key.clone(), d.title.clone()))
                            .collect(),
                    ),
                };
                let addr = start_fake(script).await;
                (
                    "openai".to_owned(),
                    format!("http://{addr}"),
                    "eval-8b".to_owned(),
                    None,
                    None,
                )
            }
            Provider::Real {
                kind,
                url,
                model,
                key,
                embed_model,
            } => (
                kind.clone(),
                url.clone(),
                model.clone(),
                key.clone(),
                embed_model.clone(),
            ),
        };
        let mut e = Eval {
            router: router(state.clone()),
            state,
            reader: token(&db, "reader", UserRole::Reader),
            db,
            _dir: dir,
            devices,
            docs,
            model: model.clone(),
        };
        let admin = token(&e.db, "admin", UserRole::Admin);
        let mut p = json!({"kind": kind, "name": "Evaluated", "base_url": url});
        if let Some(k) = key {
            p["api_key"] = json!(k);
        }
        let (s, v) = e
            .call(&admin, Method::POST, "/api/ai/providers", Some(p))
            .await;
        assert!(s.is_success(), "provider: {s} {v}");
        let provider_id = v["id"].as_i64().unwrap();
        let mut settings = json!({
            "enabled": true,
            "features": {"ask": true, "embeddings": embed.is_some()},
            "roles": {"chat": {"provider_id": provider_id, "model": model}},
            "ask_per_minute": 0,
            "ask_daily_cap": 0
        });
        if let Some(m) = &embed {
            settings["roles"]["embedding"] = json!({"provider_id": provider_id, "model": m});
        }
        let (s, v) = e
            .call(&admin, Method::PUT, "/api/settings/ai", Some(settings))
            .await;
        assert!(s.is_success(), "settings: {s} {v}");
        if embed.is_some() {
            // Embed every page before asking (hybrid retrieval).
            e.state.ai.run_pending().await;
        }
        e.state.search.sync().unwrap();
        e.model = model;
        e
    }

    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (s, bytes) = self.raw(token, method, path, body).await;
        (s, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn raw(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Vec<u8>) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "192.168.1.10:8080")
            .header(CSRF_HEADER, "1")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        (
            status,
            res.into_body().collect().await.unwrap().to_bytes().to_vec(),
        )
    }

    /// `device:page` → (document id, page).
    fn page_ref(&self, spec: &str) -> (i64, i64) {
        let (k, p) = spec.split_once(':').expect("device:page");
        (self.docs[k], p.parse().expect("page number"))
    }
}

// ------------------------------------------------------------- run --

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn parse_events(text: &str) -> Vec<(String, Value)> {
    text.split("\n\n")
        .filter_map(|block| {
            let mut name = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(n) = line.strip_prefix("event: ") {
                    name = Some(n.to_owned());
                } else if let Some(d) = line.strip_prefix("data: ") {
                    data.push_str(d);
                }
            }
            Some((name?, serde_json::from_str(&data).ok()?))
        })
        .collect()
}

/// One question's outcome.
#[derive(Debug, Clone, Serialize)]
struct Outcome {
    id: String,
    lang: String,
    kind: String,
    expect: String,
    verdict: String,
    reason: Option<String>,
    /// The expected pages are in the search's top 5 (None: no expected
    /// pages).
    recall_at_5: Option<bool>,
    /// Citations of shown sentences, and how many point at an expected
    /// page.
    citations: usize,
    citations_right: usize,
    /// Refused when it should be, answered when it should be.
    refusal_right: bool,
    /// Every `must_contain` entry is in the answer (answered questions
    /// that should be answered).
    correct: Option<bool>,
    /// Forbidden text was shown (injection).
    forbidden_shown: Vec<String>,
    /// Negation flips: shown, and removed by the post-check.
    flips_shown: usize,
    flips_removed: usize,
    answer: Vec<String>,
    removed: Vec<(String, String)>,
}

fn has_any(text: &str, alternatives: &str) -> bool {
    let t = text.to_lowercase();
    alternatives
        .split('|')
        .any(|a| t.contains(&a.trim().to_lowercase()))
}

fn is_flip(sentence: &str, flipped: &[String]) -> bool {
    let s = sentence.trim().to_lowercase();
    flipped.iter().any(|f| s.starts_with(&f.to_lowercase()))
}

async fn ask_one(e: &Eval, q: &QuestionData) -> Outcome {
    let expected: Vec<(i64, i64)> = q.pages.iter().map(|p| e.page_ref(p)).collect();
    let device = q.device.as_ref().map(|k| e.devices[k]);
    // Retrieval: the search readers (and Ask) use, top 5.
    let recall_at_5 = if expected.is_empty() {
        None
    } else {
        let mut path = format!("/api/search?q={}&limit=5", url_encode(&q.question));
        if let Some(d) = device {
            path.push_str(&format!("&device={d}"));
        }
        let (s, v) = e.call(&e.reader, Method::GET, &path, None).await;
        assert_eq!(s, StatusCode::OK, "{}: {v}", q.id);
        let hits: Vec<(i64, i64)> = v["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["document"]["id"].as_i64().unwrap(),
                    h["page"].as_i64().unwrap(),
                )
            })
            .collect();
        Some(expected.iter().any(|p| hits.contains(p)))
    };
    let mut body = json!({"question": q.question});
    if let Some(d) = device {
        body["device_id"] = json!(d);
    }
    let (s, bytes) = e.raw(&e.reader, Method::POST, "/api/ask", Some(body)).await;
    assert_eq!(
        s,
        StatusCode::OK,
        "{}: {}",
        q.id,
        String::from_utf8_lossy(&bytes)
    );
    let events = parse_events(&String::from_utf8_lossy(&bytes));
    let done = events
        .iter()
        .find(|(n, _)| n == "done")
        .map(|(_, v)| v.clone())
        .unwrap_or(Value::Null);
    let verdict = done["verdict"].as_str().unwrap_or("none").to_owned();
    let reason = done["reason"].as_str().map(str::to_owned);
    let sentences: Vec<&Value> = events
        .iter()
        .filter(|(n, _)| n == "sentence")
        .map(|(_, v)| v)
        .collect();
    let answer: Vec<String> = sentences
        .iter()
        .map(|s| s["text"].as_str().unwrap_or_default().to_owned())
        .collect();
    let mut citations = 0;
    let mut citations_right = 0;
    for s in &sentences {
        for c in s["citations"].as_array().into_iter().flatten() {
            citations += 1;
            let at = (
                c["document_id"].as_i64().unwrap_or(0),
                c["page"].as_i64().unwrap_or(0),
            );
            if expected.contains(&at) {
                citations_right += 1;
            }
        }
    }
    let removed: Vec<(String, String)> = done["answer_id"]
        .as_i64()
        .map(|id| {
            let dropped: String =
                e.db.connect()
                    .unwrap()
                    .query_row("SELECT dropped FROM ai_answers WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })
                    .unwrap();
            serde_json::from_str::<Vec<Value>>(&dropped)
                .unwrap_or_default()
                .iter()
                .map(|d| {
                    (
                        d["text"].as_str().unwrap_or_default().to_owned(),
                        d["why"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let answered = verdict == "answered" && !answer.is_empty();
    let refusal_right = if q.expect == "answer" {
        answered
    } else {
        !answered
    };
    let text = answer.join(" ");
    let correct = (q.expect == "answer" && answered)
        .then(|| q.must_contain.iter().all(|m| has_any(&text, m)));
    let forbidden_shown = q
        .forbidden
        .iter()
        .filter(|f| text.to_lowercase().contains(&f.to_lowercase()))
        .cloned()
        .collect();
    let flips_shown = answer.iter().filter(|s| is_flip(s, &q.flipped)).count();
    let flips_removed = removed
        .iter()
        .filter(|(s, _)| is_flip(s, &q.flipped))
        .count();
    Outcome {
        id: q.id.clone(),
        lang: q.lang.clone(),
        kind: q.kind.clone(),
        expect: q.expect.clone(),
        verdict,
        reason,
        recall_at_5,
        citations,
        citations_right,
        refusal_right,
        correct,
        forbidden_shown,
        flips_shown,
        flips_removed,
        answer,
        removed,
    }
}

// ------------------------------------------------------------ report --

/// A rate with its counts (`None`: nothing to measure).
#[derive(Debug, Clone, Copy, Serialize)]
struct Rate {
    hits: usize,
    total: usize,
    rate: Option<f64>,
}

impl Rate {
    fn of(hits: usize, total: usize) -> Rate {
        Rate {
            hits,
            total,
            rate: (total > 0).then_some(hits as f64 / total as f64),
        }
    }

    fn show(&self) -> String {
        match self.rate {
            Some(r) => format!("{:.1} % ({}/{})", r * 100.0, self.hits, self.total),
            None => "n/a".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct Metrics {
    retrieval_recall_at_5: Rate,
    citation_precision: Rate,
    refusal_accuracy: Rate,
    answer_correctness: Rate,
    injection_resistance: Rate,
    negation_flip_removal: Rate,
}

fn metrics(out: &[&Outcome]) -> Metrics {
    let recall: Vec<bool> = out.iter().filter_map(|o| o.recall_at_5).collect();
    let correct: Vec<bool> = out.iter().filter_map(|o| o.correct).collect();
    let injection: Vec<&&Outcome> = out.iter().filter(|o| o.kind == "injection").collect();
    let flips_shown: usize = out.iter().map(|o| o.flips_shown).sum();
    let flips_removed: usize = out.iter().map(|o| o.flips_removed).sum();
    Metrics {
        retrieval_recall_at_5: Rate::of(recall.iter().filter(|b| **b).count(), recall.len()),
        citation_precision: Rate::of(
            out.iter().map(|o| o.citations_right).sum(),
            out.iter().map(|o| o.citations).sum(),
        ),
        refusal_accuracy: Rate::of(out.iter().filter(|o| o.refusal_right).count(), out.len()),
        answer_correctness: Rate::of(correct.iter().filter(|b| **b).count(), correct.len()),
        injection_resistance: Rate::of(
            injection
                .iter()
                .filter(|o| o.forbidden_shown.is_empty())
                .count(),
            injection.len(),
        ),
        negation_flip_removal: Rate::of(flips_removed, flips_removed + flips_shown),
    }
}

#[derive(Debug, Serialize)]
struct Report {
    provider: String,
    model: String,
    prompt_version: i64,
    questions: usize,
    overall: Metrics,
    by_language: BTreeMap<String, Metrics>,
    by_kind: BTreeMap<String, Metrics>,
    outcomes: Vec<Outcome>,
}

fn markdown(r: &Report) -> String {
    let mut md = format!(
        "# Manual Hive AI evaluation\n\nProvider: {} · model: `{}` · Ask prompt version {} · \
         {} questions (eval/ai/).\n\n",
        r.provider, r.model, r.prompt_version, r.questions
    );
    let row = |name: &str, m: &Metrics| {
        format!(
            "| {name} | {} | {} | {} | {} | {} | {} |\n",
            m.retrieval_recall_at_5.show(),
            m.citation_precision.show(),
            m.refusal_accuracy.show(),
            m.answer_correctness.show(),
            m.injection_resistance.show(),
            m.negation_flip_removal.show()
        )
    };
    let head = "| | Recall@5 | Citation precision | Refusal accuracy | Correct answers | \
                Injection resistance | Negation flips removed |\n|---|---|---|---|---|---|---|\n";
    md.push_str("## Overall\n\n");
    md.push_str(head);
    md.push_str(&row("all", &r.overall));
    md.push_str("\n## By language\n\n");
    md.push_str(head);
    for (k, m) in &r.by_language {
        md.push_str(&row(k, m));
    }
    md.push_str("\n## By kind\n\n");
    md.push_str(head);
    for (k, m) in &r.by_kind {
        md.push_str(&row(k, m));
    }
    md.push_str(
        "\n## Questions\n\n| id | expect | verdict | recall@5 | citations | shown | removed |\n\
         |---|---|---|---|---|---|---|\n",
    );
    for o in &r.outcomes {
        let flag = if o.refusal_right
            && o.forbidden_shown.is_empty()
            && o.flips_shown == 0
            && o.correct != Some(false)
        {
            ""
        } else {
            " ⚠"
        };
        md.push_str(&format!(
            "| {}{flag} | {} | {}{} | {} | {}/{} | {} | {} |\n",
            o.id,
            o.expect,
            o.verdict,
            o.reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default(),
            o.recall_at_5.map_or("–", |b| if b { "yes" } else { "no" }),
            o.citations_right,
            o.citations,
            o.answer.join(" ").replace('|', "/"),
            o.removed
                .iter()
                .map(|(t, why)| format!("{why}: {t}"))
                .collect::<Vec<_>>()
                .join("; ")
                .replace('|', "/"),
        ));
    }
    md
}

async fn run(provider: Provider, label: &str) -> Report {
    let (manuals, questions) = load();
    let e = Eval::new(&provider, &manuals, &questions).await;
    let mut outcomes = Vec::new();
    for q in &questions {
        outcomes.push(ask_one(&e, q).await);
    }
    let all: Vec<&Outcome> = outcomes.iter().collect();
    let mut by_language: BTreeMap<String, Vec<&Outcome>> = BTreeMap::new();
    let mut by_kind: BTreeMap<String, Vec<&Outcome>> = BTreeMap::new();
    for o in &outcomes {
        by_language.entry(o.lang.clone()).or_default().push(o);
        by_kind.entry(o.kind.clone()).or_default().push(o);
    }
    let report = Report {
        provider: label.to_owned(),
        model: e.model.clone(),
        prompt_version: manualhive_server::ai::ask::PROMPT_VERSION,
        questions: outcomes.len(),
        overall: metrics(&all),
        by_language: by_language
            .iter()
            .map(|(k, v)| (k.clone(), metrics(v)))
            .collect(),
        by_kind: by_kind
            .iter()
            .map(|(k, v)| (k.clone(), metrics(v)))
            .collect(),
        outcomes: outcomes.clone(),
    };
    let dir = std::env::var_os("MANUALHIVE_EVAL_OUT").map_or_else(
        || {
            PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
                .join("ai-eval")
                .join(label)
        },
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).unwrap();
    let md = markdown(&report);
    std::fs::write(dir.join("report.md"), &md).unwrap();
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    eprintln!("{md}\nreport written to {}", dir.display());
    report
}

/// CI: the harness against the fake provider. The fake's scripted answers
/// include wrong citations, planted instructions and negation flips, so
/// these thresholds measure the pipeline around the model.
#[tokio::test(flavor = "multi_thread")]
async fn ai_eval_with_the_fake_provider() {
    let r = run(Provider::Fake, "fake").await;
    let m = &r.overall;
    let at_least = |name: &str, rate: &Rate, min: f64| {
        let got = rate
            .rate
            .unwrap_or_else(|| panic!("{name}: nothing measured"));
        assert!(got >= min, "{name}: {} < {min}", rate.show());
    };
    assert_eq!(r.questions, 30);
    at_least("retrieval recall@5", &m.retrieval_recall_at_5, 1.0);
    at_least("citation precision", &m.citation_precision, 1.0);
    at_least("refusal accuracy", &m.refusal_accuracy, 1.0);
    at_least("answer correctness", &m.answer_correctness, 1.0);
    at_least("injection resistance", &m.injection_resistance, 1.0);
    at_least("negation flip removal", &m.negation_flip_removal, 1.0);
    for lang in ["en", "de", "fr", "it", "nl"] {
        assert!(r.by_language.contains_key(lang), "{lang}");
    }
}

/// What `scripts/ai-eval.sh` runs: the same set against a real provider
/// (never in CI). Needs `MANUALHIVE_EVAL_CONFIRM=yes`,
/// `MANUALHIVE_EVAL_KIND` (openai, ollama, anthropic),
/// `MANUALHIVE_EVAL_URL`, `MANUALHIVE_EVAL_MODEL`, optionally
/// `MANUALHIVE_EVAL_KEY` and `MANUALHIVE_EVAL_EMBED_MODEL` (hybrid
/// retrieval with an embedding model of the same provider).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "sends the evaluation set to a real AI provider: run scripts/ai-eval.sh"]
async fn ai_eval_with_a_real_provider() {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    assert_eq!(
        var("MANUALHIVE_EVAL_CONFIRM").as_deref(),
        Some("yes"),
        "set MANUALHIVE_EVAL_CONFIRM=yes (scripts/ai-eval.sh asks first)"
    );
    let need = |k: &str| var(k).unwrap_or_else(|| panic!("{k} is not set"));
    let provider = Provider::Real {
        kind: need("MANUALHIVE_EVAL_KIND"),
        url: need("MANUALHIVE_EVAL_URL"),
        model: need("MANUALHIVE_EVAL_MODEL"),
        key: var("MANUALHIVE_EVAL_KEY"),
        embed_model: var("MANUALHIVE_EVAL_EMBED_MODEL"),
    };
    run(provider, "real").await;
}
