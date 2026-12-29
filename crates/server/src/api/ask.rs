//! "Ask your manuals". Signed-in readers, editors and admins; the
//! home network's guest gets none of it (the routes are not in
//! [`crate::lan::LAN_READS`], so a guest's request needs a real sign-in).
//! Needs AI and its `ask` switch on (409 otherwise).
//!
//! * `GET /api/ask` — whether Ask is available, and whether it writes
//!   answers (`mode: "answer"`) or shows the best pages only
//!   (`"pages_only"`, with the reason: no chat model, a model under 3B
//!   parameters, or one too slow for interactive answers).
//! * `POST /api/ask` `{question, device_id?, location_id?, follow_up_of?}`
//!   — answers as a stream of server-sent events (relative path, so it
//!   works behind Home Assistant Ingress):
//!   1. `pages` at once: `{answer_id, mode, pages: [{n, …search hit}]}`,
//!      the best pages in the scope (a device, the devices of a location
//!      and the locations inside it, or everything), found by the same
//!      search as everyone's over reader-visible text only (see
//!      [`crate::ai::ask`]), never in a receipt, a warranty paper or a
//!      link (`manualhive_db::ai_text::AI_READABLE`: such pages are
//!      neither listed here nor sent to any model);
//!   2. `sentence` for each answer sentence that passed the post-check:
//!      `{text, citations: [{n, document_id, page, passage}]}` (`passage`:
//!      the words of the page to highlight);
//!   3. `done`: `{answer_id, verdict, reason, removed}`: `answered`,
//!      `refused` ("Your manuals don't cover this": `no_pages`,
//!      `low_retrieval`, `nothing_grounded`, `model_declined`),
//!      `pages_only` (`no_chat_model`, `small_model`, `slow_model`) or
//!      `error` (with `message`).
//!
//!   A follow-up names the answer it follows (`follow_up_of`, one of the
//!   user's own): it keeps that conversation's scope (any scope sent is
//!   ignored) and the model sees the earlier turns. Closing the stream
//!   cancels the provider call. Each answer is logged (question, scope,
//!   pages, model, verdict, sentences kept and removed) for the
//!   evaluation.
//! * `POST /api/ask/{id}/rating` `{helpful}` — rate one's own answer.
//! * `GET /api/ai/answers?limit=` — the log (admins).
//!
//! The call goes through the AI client (outbound ledger `ai`, usage ledger
//! feature `ask` with the user); answers never wait for the queue and do
//! not count against the queue's daily budget (the budget counts
//! queued jobs). Ask has its own throttle instead: one answer in
//! flight per user (a new question cancels the earlier answer, whose
//! stream ends with `cancelled`/`superseded`), at most
//! `ask_concurrency` answers at once for everyone (default 2; a question
//! that finds no free slot within 20 s ends with `error`/`busy`), and
//! at most `ask_daily_cap` answers a day (default 200, 0 = no cap; past it
//! Ask shows the best pages with `pages_only`/`daily_cap`).
//!
//! Hardening: at most `ask_per_minute` questions per user and
//! minute (default 6, 0 = no limit; past it 429 `rate_limited` with
//! `Retry-After`, nothing logged); questions of at most 500 characters;
//! the prompt stays under [`ask::MAX_PROMPT_BYTES`] (pages and earlier
//! turns cut); the answer is read up to [`ask::MAX_STREAM_BYTES`] or
//! [`ask::MAX_ANSWER_SENTENCES`] sentences, then the provider call is
//! stopped (logged as removed `too_long`); once this month's hard cap
//! on AI calls is reached Ask shows pages only (`monthly_cap`).

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use manualhive_db::ai::{self as aistore, Role};
use manualhive_db::ai_answers::{
    self as log, AnswerPage, AnswerSentence, AskScope, DroppedSentence, Finished, NewAnswer,
    Verdict,
};
use manualhive_db::{devices, outbound};
use manualhive_search::SearchRequest;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::search::{BEST_SNIPPET_CHARS, SearchHit};
use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::ai::ask::{
    self, ASK_PAGES, Assembler, Checker, MAX_HISTORY, MAX_QUESTION_CHARS, Removed, Source,
};
use crate::ai::{AiError, Scope};
use crate::auth::{AdminUser, AuthVia, ReaderUser};

/// Whether Ask writes answers or shows pages only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Answer,
    PagesOnly,
}

#[derive(Debug, Clone, Serialize)]
pub struct AskStatus {
    /// AI and its `ask` switch are on.
    pub available: bool,
    pub mode: Mode,
    /// Why pages only: `no_chat_model`, `small_model`, `slow_model`.
    pub reason: Option<&'static str>,
}

/// What Ask can do now, and the chat model it would use.
fn status_of(
    conn: &manualhive_db::rusqlite::Connection,
) -> Result<(AskStatus, Option<String>), ApiError> {
    let on = outbound::feature_enabled(conn, outbound::AI)?;
    let s = aistore::get_settings(conn)?;
    let available = on && s.feature_on(ask::FEATURE);
    let chat = s.roles.get(Role::Chat).cloned();
    let reason = match &chat {
        None => Some("no_chat_model"),
        Some(_) if s.ask_pages_only => Some("slow_model"),
        Some(rm)
            if crate::ai::probe::params_from_name(&rm.model)
                .is_some_and(|b| b < ask::MIN_PARAMS_B) =>
        {
            Some("small_model")
        }
        Some(_) => None,
    };
    Ok((
        AskStatus {
            available,
            mode: if reason.is_some() {
                Mode::PagesOnly
            } else {
                Mode::Answer
            },
            reason,
        },
        chat.map(|rm| crate::ai::embed::model_id(&rm)),
    ))
}

/// Whether Ask is switched on (AI and its `ask` feature): the MCP server
/// offers `ask_manuals` only then.
pub(crate) async fn available(state: &AppState) -> bool {
    db(state, |conn| Ok(status_of(conn)?.0.available))
        .await
        .unwrap_or(false)
}

fn no_guest(user: &ReaderUser) -> Result<(), ApiError> {
    if user.0.via == AuthVia::Lan {
        return Err(ApiError::forbidden("Ask needs your own account"));
    }
    Ok(())
}

/// `GET /api/ask`.
pub async fn status(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<AskStatus>, ApiError> {
    no_guest(&user)?;
    Ok(Json(db(&state, |conn| Ok(status_of(conn)?.0)).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskInput {
    pub question: String,
    pub device_id: Option<i64>,
    pub location_id: Option<i64>,
    /// The user's own earlier answer this question follows (keeps its
    /// scope).
    pub follow_up_of: Option<i64>,
}

#[derive(Debug, Serialize)]
struct PageOut {
    n: usize,
    #[serde(flatten)]
    hit: SearchHit,
}

#[derive(Debug, Serialize)]
struct PagesEvent {
    answer_id: i64,
    mode: Mode,
    scope: AskScope,
    pages: Vec<PageOut>,
}

#[derive(Debug, Serialize)]
struct CitationOut {
    n: usize,
    document_id: i64,
    page: i64,
    /// Words of the page to highlight in the viewer.
    passage: Option<String>,
}

#[derive(Debug, Serialize)]
struct SentenceEvent {
    text: String,
    citations: Vec<CitationOut>,
}

#[derive(Debug, Serialize)]
struct DoneEvent {
    answer_id: i64,
    verdict: Verdict,
    reason: Option<String>,
    /// Sentences the post-check removed.
    removed: usize,
    message: Option<String>,
}

fn event(name: &str, data: &impl Serialize) -> Event {
    Event::default()
        .event(name)
        .data(serde_json::to_string(data).unwrap_or_else(|_| "{}".into()))
}

/// The search query of a question: no quotes (no required phrases), and
/// the last word not searched as a prefix; at most the search's length.
fn retrieval_query(text: &str) -> String {
    let mut q: String = text
        .replace('"', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let max = manualhive_search::MAX_QUERY_LEN - 1;
    if q.len() > max {
        let mut cut = max;
        while !q.is_char_boundary(cut) {
            cut -= 1;
        }
        q.truncate(cut);
    }
    q.push(' ');
    q
}

/// What a request resolved to before anything is streamed.
struct Prepared {
    /// Documents no AI feature reads (`ai_text::AI_READABLE`): receipts,
    /// warranty papers and links, left out of Ask entirely.
    never_read: Vec<i64>,
    /// The spaces searched.
    spaces: Vec<i64>,
    scope: AskScope,
    devices: Option<Vec<i64>>,
    device: Option<i64>,
    history: Vec<(String, String)>,
    retrieval: String,
    status: AskStatus,
    model: Option<String>,
    /// Today's answer cap is reached.
    capped: bool,
    /// Answers written at once, for everyone.
    parallel: usize,
    /// This month's hard cap on AI calls is reached.
    over_budget: bool,
}

/// The reason of an answer dropped because a source document became one
/// AI may not read while it was written.
pub const SOURCES_CHANGED: &str = "sources_changed";

/// `POST /api/ask`: a stream of server-sent events (see the module docs).
pub async fn ask(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<AskInput>,
) -> Result<Response, ApiError> {
    no_guest(&user)?;
    let question = input
        .question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if question.is_empty() {
        return Err(ApiError::bad_request("ask a question"));
    }
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(ApiError::bad_request(format!(
            "the question is too long (at most {MAX_QUESTION_CHARS} characters)"
        )));
    }
    if input.device_id.is_some() && input.location_id.is_some() {
        return Err(ApiError::bad_request(
            "ask about a device or a location, not both",
        ));
    }
    // Counted until the answer is logged; refused while "Delete all AI
    // data" runs, so no logged question lands after the wipe.
    let asking = state.ai.ask_guard().map_err(|_| {
        ApiError::new(
            StatusCode::CONFLICT,
            "ai_deleting",
            "all AI data is being deleted; try again in a moment",
        )
    })?;
    let user_id = user.user.id;
    let q = question.clone();
    let gate = state.ai.ask_gate().clone();
    let access = user.spaces.clone();
    let prepared = db(&state, move |conn| {
        let (status, model) = status_of(conn)?;
        if !status.available {
            return Err(ApiError::conflict("Ask is switched off (Manage › AI)"));
        }
        let settings = aistore::get_settings(conn)?;
        // The per-user rate limit: a refused question is not
        // logged and costs nothing. An admitted question counts against
        // the limit even when it later fails or ends as pages only (no
        // chat model, daily cap, budget): intentional, so retrying a
        // failing question cannot bypass the limit and each attempt still
        // costs a retrieval.
        if let Err(wait) = gate.admit(user_id, settings.ask_rate(), std::time::Instant::now()) {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!(
                    "you asked {} questions in the last minute; wait a moment",
                    settings.ask_rate()
                ),
            )
            .with_retry_after(wait.max(Duration::from_secs(1))));
        }
        let over_budget = crate::ai::queue::budget_status(conn, &settings)?.monthly_reached;
        let cap = settings.ask_cap();
        let capped = cap > 0
            && log::written_since(conn, aistore::day_start(manualhive_db::now_ms()))? >= cap;
        let parallel = usize::try_from(settings.ask_parallel()).unwrap_or(1);
        let (scope, history, retrieval) = match input.follow_up_of {
            Some(prev) => {
                let last = log::own(conn, prev, user_id)?;
                // Turns given from (or following one given from) a page AI
                // may no longer read are left out.
                let chain = log::readable_history(conn, prev, MAX_HISTORY)?;
                let history: Vec<(String, String)> = chain
                    .iter()
                    .map(|a| {
                        let said: Vec<&str> = a.sentences.iter().map(|s| s.text.as_str()).collect();
                        (a.question.clone(), said.join(" "))
                    })
                    .collect();
                (last.scope, history, format!("{} {q}", last.question))
            }
            None => {
                let scope = match (input.device_id, input.location_id) {
                    (Some(d), _) => AskScope::Device(d),
                    (_, Some(l)) => AskScope::Location(l),
                    _ => AskScope::Everything,
                };
                (scope, Vec::new(), q.clone())
            }
        };
        // A device or location of a space the caller cannot see is "not
        // found"; everything else is searched in the caller's
        // spaces only, before any page is scored.
        let (device, devices, spaces) = match scope {
            AskScope::Everything => (None, None, access.view()),
            AskScope::Device(d) => {
                if !access.can_read(devices::get(conn, d)?.space_id) {
                    return Err(ApiError::not_found("device not found"));
                }
                (Some(d), None, access.readable())
            }
            AskScope::Location(l) => {
                if !manualhive_db::spaces::of_location(conn, l)?.is_some_and(|s| access.can_read(s))
                {
                    return Err(ApiError::not_found("location not found"));
                }
                (
                    None,
                    Some(log::location_devices(conn, l)?),
                    access.readable(),
                )
            }
        };
        Ok(Prepared {
            never_read: manualhive_db::ai_text::unreadable_documents(conn)?,
            spaces,
            scope,
            devices,
            device,
            history,
            retrieval: retrieval_query(&retrieval),
            status,
            model,
            capped,
            parallel,
            over_budget,
        })
    })
    .await?;

    // The best pages, at once.
    let req = SearchRequest {
        q: prepared.retrieval.clone(),
        device: prepared.device,
        devices: prepared.devices.clone(),
        document: None,
        spaces: Some(prepared.spaces.clone()),
        limit: ASK_PAGES,
        offset: 0,
        snippet_chars: BEST_SNIPPET_CHARS,
        lang_only: user.user.language_only.clone(),
        // Receipts, warranty papers and links are left out of Ask
        // entirely: neither listed nor sent to any model.
        exclude_documents: prepared.never_read.clone(),
        only_pages: None,
        exclude_pages: Vec::new(),
        ai_text: true,
        ai_review: false,
    };
    let retrieved = super::search::retrieve(&state, &user, req).await?;
    let mut hits = retrieved.hits;
    let by_meaning: Vec<bool> = hits
        .iter()
        .map(|h| {
            retrieved
                .semantic
                .iter()
                .any(|p| p.document_id == h.document.id && p.page_no == h.page)
        })
        .collect();
    let keys: Vec<(i64, i64, String)> = hits
        .iter()
        .map(|h| (h.document.id, h.page, h.document.title.clone()))
        .collect();
    // The reader-visible text of each page (one rule: the search index's).
    // A page AI may not read (also excluded from the search above) is
    // left out like a missing one.
    let found: Vec<Option<Source>> = db(&state, move |conn| {
        let mut out = Vec::new();
        for (doc, page, title) in keys {
            if !manualhive_db::ai_text::readable(conn, doc)? {
                out.push(None);
                continue;
            }
            out.push(manualhive_db::pages::index_page(conn, doc, page)?.map(|p| {
                Source::new(
                    doc,
                    page,
                    title,
                    p.lang.clone(),
                    &p.text,
                    &manualhive_db::ai_text::passage(&p.ai),
                )
            }));
        }
        Ok(out)
    })
    .await?;
    // A page gone since the index was written is left out.
    let mut keep = found.iter().map(Option::is_some);
    hits.retain(|_| keep.next().unwrap_or(false));
    let by_meaning: Vec<bool> = by_meaning
        .into_iter()
        .zip(&found)
        .filter(|(_, s)| s.is_some())
        .map(|(b, _)| b)
        .collect();
    let sources: Vec<Source> = found.into_iter().flatten().collect();
    let pages: Vec<AnswerPage> = sources
        .iter()
        .map(|s| AnswerPage {
            document_id: s.document_id,
            page_no: s.page_no,
        })
        .collect();
    let new = NewAnswer {
        user_id: Some(user_id),
        question: question.clone(),
        scope: prepared.scope,
        follow_up_of: input.follow_up_of,
        pages,
    };
    let answer_id = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(log::start(tx, &new)?))
    })
    .await?;

    // What happens next.
    let early: Option<(Verdict, &'static str)> = if sources.is_empty() {
        Some((Verdict::Refused, "no_pages"))
    } else if let Some(r) = prepared.status.reason {
        Some((Verdict::PagesOnly, r))
    } else if !ask::answerable(&question, &sources, &by_meaning) {
        Some((Verdict::Refused, "low_retrieval"))
    } else if prepared.capped {
        Some((Verdict::PagesOnly, "daily_cap"))
    } else if prepared.over_budget {
        Some((Verdict::PagesOnly, "monthly_cap"))
    } else {
        None
    };
    let pages_event = PagesEvent {
        answer_id,
        mode: if early.is_some() {
            Mode::PagesOnly
        } else {
            Mode::Answer
        },
        scope: prepared.scope,
        pages: hits
            .into_iter()
            .enumerate()
            .map(|(i, hit)| PageOut { n: i + 1, hit })
            .collect(),
    };
    let (tx, rx) = mpsc::channel::<Event>(32);
    // Never blocks: the channel is empty.
    let _ = tx.try_send(event("pages", &pages_event));
    let model = prepared.model.clone();
    match early {
        Some((verdict, reason)) => {
            let done = Finished {
                verdict,
                reason: Some(reason.into()),
                model: None,
                prompt_version: None,
                sentences: Vec::new(),
                dropped: Vec::new(),
            };
            db(&state, move |conn| Ok(log::finish(conn, answer_id, &done)?)).await?;
            let _ = tx.try_send(event(
                "done",
                &DoneEvent {
                    answer_id,
                    verdict,
                    reason: Some(reason.into()),
                    removed: 0,
                    message: None,
                },
            ));
        }
        None => {
            // One answer in flight per asker: this one cancels the
            // earlier. Through an API token (MCP, e.g. Home Assistant
            // Assist) the token asks apart from its owner in the app.
            let token_id = match user.via {
                AuthVia::Token { token_id } => Some(token_id),
                _ => None,
            };
            let turn = ask::begin(state.ai.ask_gate(), ask::Asker { user_id, token_id });
            let job = Generation {
                state: state.clone(),
                asking,
                turn,
                parallel: prepared.parallel,
                user_id,
                answer_id,
                question,
                history: prepared.history,
                model,
                checker: Checker::new(sources),
                tx,
            };
            tokio::spawn(job.run());
        }
    }
    Ok(sse(rx))
}

/// The event stream of `rx`: it ends when every sender is gone.
fn sse(rx: mpsc::Receiver<Event>) -> Response {
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|e| (Ok::<_, Infallible>(e), rx))
    });
    let mut res = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    let h = res.headers_mut();
    h.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache, no-store"),
    );
    // Reverse proxies (Home Assistant Ingress, nginx) pass it on at once.
    h.insert(
        "x-accel-buffering",
        axum::http::HeaderValue::from_static("no"),
    );
    res
}

/// Writing one answer: the provider call, the post-check of each
/// sentence as it completes, the events and the log.
struct Generation {
    state: AppState,
    /// Counts this question until its answer is logged
    /// ([`crate::ai::Ai::ask_guard`]).
    asking: crate::ai::AskGuard,
    /// The user's turn (cancelled when they ask again).
    turn: ask::Turn,
    /// Answers written at once, for everyone.
    parallel: usize,
    user_id: i64,
    answer_id: i64,
    question: String,
    history: Vec<(String, String)>,
    model: Option<String>,
    checker: Checker,
    tx: mpsc::Sender<Event>,
}

impl Generation {
    async fn run(self) {
        let cancel = self.turn.cancel.child_token();
        let finished = CancellationToken::new();
        // The asker went away (closed the stream): stop the provider call.
        let watch = {
            let tx = self.tx.clone();
            let cancel = cancel.clone();
            let finished = finished.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = tx.closed() => cancel.cancel(),
                    () = finished.cancelled() => {}
                }
            })
        };
        // A slot of the global limit; the model is not asked when
        // none frees up in time or the turn ends first.
        let gate = self.state.ai.ask_gate().clone();
        let slot = tokio::select! {
            s = ask::slot(&gate, &self.turn, self.parallel, self.state.ai.tuning().ask_slot_wait) => s,
            () = cancel.cancelled() => Err(ask::NoSlot::Cancelled),
        };
        let asked = slot.is_ok();
        let outcome = match slot {
            Ok(_slot) => self.generate(cancel.clone()).await,
            Err(ask::NoSlot::Busy) => (
                Verdict::Error,
                Some("busy".into()),
                Some("Ask is busy answering other questions. Try again in a moment.".into()),
                Vec::new(),
                Vec::new(),
            ),
            Err(ask::NoSlot::Cancelled) => (
                Verdict::Cancelled,
                Some("cancelled".into()),
                None,
                Vec::new(),
                Vec::new(),
            ),
        };
        finished.cancel();
        let _ = watch.await;
        let (verdict, mut reason, message, kept, dropped) = outcome;
        // Cancelled by a newer question of the same user (not by closing
        // the stream): say so, the earlier stream may still be open.
        let superseded = verdict == Verdict::Cancelled && self.turn.cancel.is_cancelled();
        if superseded {
            reason = Some("superseded".into());
        }
        let removed = dropped.len();
        let done = Finished {
            verdict,
            reason: reason.clone(),
            model: if asked { self.model.clone() } else { None },
            prompt_version: Some(ask::PROMPT_VERSION),
            sentences: kept,
            dropped,
        };
        let id = self.answer_id;
        // A source retyped to a receipt or warranty paper (or turned into
        // a link) while the answer was written: its sentences are not kept,
        // the asker is told the sources changed.
        let logged = db(&self.state, move |conn| {
            write_tx(conn, |tx| {
                let text = !done.sentences.is_empty() || !done.dropped.is_empty();
                if text && log::cites_unreadable(tx, id)? {
                    let cleared = Finished {
                        verdict: Verdict::Error,
                        reason: Some(SOURCES_CHANGED.into()),
                        sentences: Vec::new(),
                        dropped: Vec::new(),
                        ..done
                    };
                    log::finish(tx, id, &cleared)?;
                    return Ok(false);
                }
                log::finish(tx, id, &done)?;
                Ok(true)
            })
        })
        .await;
        let (verdict, reason, message, removed) = match logged {
            Ok(false) => (
                Verdict::Error,
                Some(SOURCES_CHANGED.to_owned()),
                Some(
                    "A source document was changed while the answer was written; ask again."
                        .to_owned(),
                ),
                0,
            ),
            Ok(true) => (verdict, reason, message, removed),
            Err(e) => {
                tracing::warn!("cannot log answer {id}: {e:?}");
                (verdict, reason, message, removed)
            }
        };
        // Logged: "Delete all AI data" need not wait for the last event.
        drop(self.asking);
        if verdict != Verdict::Cancelled || superseded {
            let _ = self
                .tx
                .send(event(
                    "done",
                    &DoneEvent {
                        answer_id: id,
                        verdict,
                        reason,
                        removed,
                        message,
                    },
                ))
                .await;
        }
    }

    /// The verdict, its reason, an error message, the sentences shown and
    /// those removed.
    async fn generate(
        &self,
        cancel: CancellationToken,
    ) -> (
        Verdict,
        Option<String>,
        Option<String>,
        Vec<AnswerSentence>,
        Vec<DroppedSentence>,
    ) {
        let mut kept: Vec<AnswerSentence> = Vec::new();
        let mut dropped: Vec<DroppedSentence> = Vec::new();
        let scope = Scope {
            user_id: Some(self.user_id),
            cancel: cancel.clone(),
            ..Scope::new(ask::FEATURE)
        };
        let client = match self.state.ai.client(Role::Chat, scope).await {
            Ok(c) => c,
            Err(e) => {
                return (
                    Verdict::Error,
                    Some("provider".into()),
                    Some(e.to_string()),
                    kept,
                    dropped,
                );
            }
        };
        let req = ask::request(
            &self.question,
            &self.history,
            self.checker.sources(),
            &crate::ai::ingest::marker(),
        );
        let (ptx, mut prx) = mpsc::channel::<String>(64);
        let call = tokio::spawn(async move { client.chat_stream(&req, ptx).await });
        let mut asm = Assembler::default();
        let mut declined = false;
        let mut gone = false;
        // Past MAX_STREAM_BYTES of answer text or
        // MAX_ANSWER_SENTENCES sentences the call is stopped and the
        // answer ends with what was checked so far.
        let mut streamed = 0usize;
        let mut too_long = false;
        while let Some(piece) = prx.recv().await {
            streamed += piece.len();
            if streamed > ask::MAX_STREAM_BYTES {
                too_long = true;
            } else {
                for s in asm.push(&piece) {
                    if kept.len() + dropped.len() >= ask::MAX_ANSWER_SENTENCES {
                        too_long = true;
                        break;
                    }
                    if !self
                        .handle(&s, &mut kept, &mut dropped, &mut declined)
                        .await
                    {
                        gone = true;
                    }
                }
            }
            if gone || too_long {
                cancel.cancel();
                break;
            }
        }
        // Wait for the call to end (a cancelled one ends at once).
        drop(prx);
        let result = call.await.unwrap_or(Err(AiError::Cancelled));
        if too_long && !gone && !self.turn.cancel.is_cancelled() {
            dropped.push(DroppedSentence {
                text: String::new(),
                why: "too_long".into(),
            });
            return if kept.is_empty() {
                (
                    Verdict::Refused,
                    Some("nothing_grounded".into()),
                    None,
                    kept,
                    dropped,
                )
            } else {
                (Verdict::Answered, None, None, kept, dropped)
            };
        }
        if gone || cancel.is_cancelled() || matches!(result, Err(AiError::Cancelled)) {
            return (
                Verdict::Cancelled,
                Some("cancelled".into()),
                None,
                kept,
                dropped,
            );
        }
        match result {
            Ok(_) | Err(AiError::Truncated) => {
                for s in asm.finish() {
                    if !self
                        .handle(&s, &mut kept, &mut dropped, &mut declined)
                        .await
                    {
                        return (
                            Verdict::Cancelled,
                            Some("cancelled".into()),
                            None,
                            kept,
                            dropped,
                        );
                    }
                }
            }
            Err(AiError::Refused { .. }) => declined = true,
            Err(e) => {
                return (
                    Verdict::Error,
                    Some("provider".into()),
                    Some(e.to_string()),
                    kept,
                    dropped,
                );
            }
        }
        if kept.is_empty() {
            let reason = if declined && dropped.iter().all(|d| d.why == Removed::Declined.as_str())
            {
                "model_declined"
            } else {
                "nothing_grounded"
            };
            (Verdict::Refused, Some(reason.into()), None, kept, dropped)
        } else {
            (Verdict::Answered, None, None, kept, dropped)
        }
    }

    /// Checks one sentence and sends it if it passes. `false`: the asker
    /// is gone.
    async fn handle(
        &self,
        raw: &str,
        kept: &mut Vec<AnswerSentence>,
        dropped: &mut Vec<DroppedSentence>,
        declined: &mut bool,
    ) -> bool {
        match self.checker.check(raw) {
            Ok(c) => {
                let sources = self.checker.sources();
                let citations = c
                    .citations
                    .iter()
                    .map(|&n| CitationOut {
                        n,
                        document_id: sources[n - 1].document_id,
                        page: sources[n - 1].page_no,
                        passage: self.checker.passage(n, &c.text),
                    })
                    .collect();
                let ok = self
                    .tx
                    .send(event(
                        "sentence",
                        &SentenceEvent {
                            text: c.text.clone(),
                            citations,
                        },
                    ))
                    .await
                    .is_ok();
                kept.push(AnswerSentence {
                    text: c.text,
                    citations: c.citations,
                });
                ok
            }
            Err(Removed::Empty) => true,
            Err(why) => {
                if why == Removed::Declined {
                    *declined = true;
                }
                dropped.push(DroppedSentence {
                    text: raw.chars().take(500).collect(),
                    why: why.as_str().into(),
                });
                true
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatingInput {
    pub helpful: bool,
}

/// `POST /api/ask/{id}/rating`.
pub async fn rate(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<RatingInput>,
) -> Result<StatusCode, ApiError> {
    no_guest(&user)?;
    let user_id = user.user.id;
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(log::rate(tx, id, user_id, input.helpful)?))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct LogParams {
    pub limit: Option<usize>,
}

/// Most answers listed at once.
const MAX_LOG: usize = 500;

/// `GET /api/ai/answers`.
pub async fn answers(
    _: AdminUser,
    State(state): State<AppState>,
    query: Result<Query<LogParams>, QueryRejection>,
) -> Result<Json<Vec<log::Answer>>, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let limit = p.limit.unwrap_or(100);
    if !(1..=MAX_LOG).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_LOG}"
        )));
    }
    Ok(Json(
        db(&state, move |conn| Ok(log::recent(conn, limit)?)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_search_without_phrases_or_prefixes() {
        assert_eq!(
            retrieval_query("What does \"E24\" mean?"),
            "What does E24 mean? "
        );
        let long = "wash ".repeat(100);
        let q = retrieval_query(&long);
        assert!(q.len() <= manualhive_search::MAX_QUERY_LEN && q.ends_with(' '));
    }
}
