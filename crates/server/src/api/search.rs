//! Page search (readers allowed).
//!
//! * `GET /api/search?q=&device=&document=&limit=&offset=` — matching
//!   pages, best first, plus the same hits grouped by document. `device`
//!   and `document` restrict the search.
//! * `GET /api/search/best?q=&device=` — the top 3 pages with longer
//!   passages (the "best pages" answer).
//!
//! The signed-in user's "My language only" preference (`language_only`)
//! hides pages in other languages; `hidden_other_languages` counts them and
//! `all_languages=true` shows them for one request. Household synonyms
//! expand query words (see `manualhive_search::query`).
//!
//! Each hit carries its document, devices, page number, language, score,
//! the codes of the query found on the page, the `source` of the best match
//! (`code`, `phrase`, `text`, `stem`, `synonym`, `prefix`, `fuzzy`) and a
//! snippet.
//!
//! **AI text**: pages are also found through their AI summaries,
//! keywords, questions and outline titles (ranked below the page's own
//! text; hidden AI text is never searched, and stored AI text stays
//! searchable when AI is switched off). A hit found there has `source:
//! "ai"`, a snippet of the AI text and `ai: {kind, lang}` (`summary`,
//! `keywords`, `question` or `outline`), so the result can say "found in
//! the AI summary of p. 34"; opening it opens the original page. A page
//! found by meaning through its AI text has `source: "semantic"` and `ai`
//! of kind `text` (the chunk holds all of the page's AI text). The home network's guests get no AI text in their results.
//!
//! **Figure text**: readers find a figure only through text
//! they may see: an approved or edited figure's text, or the labels of an
//! unreviewed one printed on the page or in the picture
//! ([`manualhive_db::ai_figures::INDEX_FIGURE_ROWS_SQL`]). Such a hit has
//! `ai: {kind, figure: {id, x, y, w, h}}` (kind `figure` or `photo`, or
//! `figure_labels`/`photo_labels` when only printed labels matched) so the
//! viewer can outline the figure. Unreviewed AI figure text is searched
//! for editors and admins only; it is never in the meaning-search chunks.
//! `snippet.highlights` are half-open `[start, end)` ranges in **characters**
//! (Unicode code points, i.e. indexes into `Array.from(snippet.text)`), not
//! bytes or UTF-16 units.
//!
//! An empty `q` gives no hits; `q` longer than
//! [`MAX_QUERY_LEN`](manualhive_search::MAX_QUERY_LEN) bytes is refused.
//!
//! **Hybrid search**: while AI, the `embeddings` feature and an
//! embedding model are on and pages are embedded, signed-in users' searches
//! also look for pages by meaning ([`crate::ai::embed::search`]) and fuse
//! the text results (the best [`HYBRID_WINDOW`]) with the semantic ones by
//! reciprocal rank fusion ([`RRF_K`]); an optional reranker then reorders
//! the best [`embed::RERANK_TOP`]. Pages the text search does not match
//! at all (found by meaning alone) have `source: "semantic"` and a plain
//! excerpt; a semantic page the text search ranks below the window keeps
//! its text source and snippet. The other text matches follow the fused
//! list in text-search order, each page once, so paging stays consistent
//! and `total` counts every page once. Queries with a code or
//! a model number (any word with a digit) stay text-only, so exact matches
//! keep their priority and rank exactly as without AI; so do the home
//! network's guest reader (no AI for guests) and every search while AI is
//! off, slow or failing (it never waits longer than
//! [`crate::ai::Tuning::search_timeout`]).

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use manualhive_db::{DbError, devices, documents};
use manualhive_search::{AiOrigin, Hit, MAX_QUERY_LEN, MatchKind, SearchRequest, Snippet};
use serde::{Deserialize, Serialize};

use super::{ApiError, db};
use crate::AppState;
use crate::ai::embed::{self, SemanticPage};
use crate::auth::ReaderUser;

pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 50;
pub const MAX_OFFSET: usize = 1000;
/// Hits of the best-pages answer.
pub const BEST_PAGES: usize = 3;
const SNIPPET_CHARS: usize = 180;
pub(crate) const BEST_SNIPPET_CHARS: usize = 360;
/// Text results a hybrid search fuses with the semantic ones.
pub const HYBRID_WINDOW: usize = 50;
/// The reciprocal rank fusion constant: a page's score is the sum of
/// `1 / (RRF_K + rank)` over the lists it is in.
pub const RRF_K: f32 = 60.0;

#[derive(Debug, Deserialize)]
pub struct SearchParams {
    #[serde(default)]
    pub q: String,
    pub device: Option<i64>,
    /// Only pages of this document (in-document search).
    pub document: Option<i64>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// Ignore the user's "My language only" preference.
    #[serde(default)]
    pub all_languages: bool,
}

#[derive(Debug, Serialize)]
pub struct DocumentRef {
    pub id: i64,
    pub title: String,
    /// `file` or `link` (a web manual or video: opens the link view).
    pub kind: manualhive_core::DocKind,
    /// A newer version of this document exists.
    pub newer_version_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct DeviceRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub document: DocumentRef,
    pub devices: Vec<DeviceRef>,
    pub page: i64,
    pub lang: Option<String>,
    pub score: f32,
    pub snippet: Snippet,
    pub codes: Vec<String>,
    pub source: MatchKind,
    /// The snippet is AI text: which piece of it.
    pub ai: Option<AiMatch>,
}

/// Where in a page's AI text a hit was found, with the box of the
/// figure or photo when it is a figure description.
#[derive(Debug, Serialize)]
pub struct AiMatch {
    /// `summary`, `keywords`, `question`, `outline`, `figure`, `photo`,
    /// `figure_labels`, `photo_labels` (printed labels of an unreviewed
    /// figure) or `text`.
    pub kind: String,
    pub lang: String,
    /// The figure that matched: its id and box (normalized to 0..1 of the
    /// page as displayed, origin top-left), for the viewer to highlight.
    pub figure: Option<FigureMatch>,
}

#[derive(Debug, Serialize)]
pub struct FigureMatch {
    pub id: i64,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// The hit's AI origin with its figure's box looked up (a figure that is
/// gone or hidden since the index was written has none).
fn ai_match(
    conn: &manualhive_db::rusqlite::Connection,
    origin: Option<AiOrigin>,
) -> Result<Option<AiMatch>, DbError> {
    let Some(o) = origin else { return Ok(None) };
    let figure = match o.figure {
        Some(id) => manualhive_db::ai_figures::visible_boxes(conn, &[id])?
            .remove(&id)
            .map(|b| FigureMatch {
                id,
                x: b.x0,
                y: b.y0,
                w: b.x1 - b.x0,
                h: b.y1 - b.y0,
            }),
        None => None,
    };
    Ok(Some(AiMatch {
        kind: o.kind,
        lang: o.lang,
        figure,
    }))
}

#[derive(Debug, Serialize)]
pub struct SearchGroup {
    pub document: DocumentRef,
    /// Page numbers in rank order.
    pub pages: Vec<i64>,
    pub best_score: f32,
}

#[derive(Debug, Serialize)]
pub struct SearchResponse {
    pub query: String,
    /// Matching pages in total (before `limit`/`offset`).
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    /// True while the index is being (re)built: results may be incomplete.
    pub indexing: bool,
    pub hits: Vec<SearchHit>,
    pub groups: Vec<SearchGroup>,
    /// The language filter applied ("My language only"), if any.
    pub language_only: Option<String>,
    /// Matching pages hidden because they are in other languages.
    pub hidden_other_languages: usize,
}

#[derive(Debug, Serialize)]
pub struct BestResponse {
    pub query: String,
    pub indexing: bool,
    pub hits: Vec<SearchHit>,
    pub language_only: Option<String>,
    pub hidden_other_languages: usize,
}

/// The language filter for a request: the user's preference unless
/// `all_languages` is set.
fn language_filter(user: &ReaderUser, p: &SearchParams) -> Option<String> {
    if p.all_languages {
        None
    } else {
        user.user.language_only.clone()
    }
}

/// The documents left out of the search itself for `user` (the virtual
/// reader does not see receipts and warranty papers, nor links whose
/// owner-entered text mentions an amount, see
/// [`crate::lan::search_exclusions`]): excluded in the index query, so
/// totals, language counts and pagination never count them. Searching
/// within a hidden document is answered like a missing one.
async fn exclusions(
    state: &AppState,
    user: &ReaderUser,
    document: Option<i64>,
) -> Result<Vec<i64>, ApiError> {
    if user.0.via != crate::auth::AuthVia::Lan {
        return Ok(Vec::new());
    }
    let (hidden, excluded) = db(state, |conn| {
        Ok((
            crate::lan::hidden_documents(conn)?,
            crate::lan::search_exclusions(conn)?,
        ))
    })
    .await?;
    if document.is_some_and(|d| hidden.contains(&d)) {
        // Like a missing document.
        return Err(manualhive_db::DbError::NotFound("document").into());
    }
    let hidden = excluded;
    let mut ids: Vec<i64> = hidden.into_iter().collect();
    ids.sort_unstable();
    Ok(ids)
}

/// Whether `user`'s search includes AI text: not for the home
/// network's guest reader, who gets no AI-derived results at all.
fn ai_text_for(user: &ReaderUser) -> bool {
    user.0.via != crate::auth::AuthVia::Lan
}

/// Whether `user`'s search includes the AI text no reader may see yet
/// (unreviewed figure text): editors and admins only.
fn ai_review_for(user: &ReaderUser) -> bool {
    ai_text_for(user) && user.user.role.allows(manualhive_core::Role::Editor)
}

fn params(query: Result<Query<SearchParams>, QueryRejection>) -> Result<SearchParams, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    if p.q.len() > MAX_QUERY_LEN {
        return Err(ApiError::bad_request(format!(
            "the query is too long (at most {MAX_QUERY_LEN} bytes)"
        )));
    }
    Ok(p)
}

/// Runs the search and resolves documents and devices. Hits whose document
/// is gone (deleted, index not yet updated) are dropped.
pub(crate) async fn run(state: &AppState, req: SearchRequest) -> Result<Found, ApiError> {
    check_scope(state, &req).await?;
    run_checked(state, req).await
}

/// The device and the document a search is restricted to must exist (in
/// the searched spaces: one elsewhere is "not found").
async fn check_scope(state: &AppState, req: &SearchRequest) -> Result<(), ApiError> {
    let spaces = req.spaces.clone();
    let inside = move |space: i64| spaces.as_ref().is_none_or(|s| s.contains(&space));
    if let Some(dev) = req.device {
        let inside = inside.clone();
        db(state, move |conn| {
            if inside(devices::get(conn, dev)?.space_id) {
                Ok(())
            } else {
                Err(ApiError::not_found("device not found"))
            }
        })
        .await?;
    }
    if let Some(doc) = req.document {
        db(state, move |conn| {
            if inside(documents::get(conn, doc)?.space_id) {
                Ok(())
            } else {
                Err(ApiError::not_found("document not found"))
            }
        })
        .await?;
    }
    Ok(())
}

/// [`run`] once [`check_scope`] passed.
async fn run_checked(state: &AppState, req: SearchRequest) -> Result<Found, ApiError> {
    let spaces = req.spaces.clone();
    let search = state.search.clone();
    let results = tokio::task::spawn_blocking(move || search.search(&req))
        .await
        .map_err(|e| ApiError::internal(format!("search task failed: {e}")))?
        .map_err(ApiError::internal)?;
    let total = results.total;
    let hidden_other_languages = results.hidden_other_languages;
    let mut hits = results.hits;
    // The index filters by space already; this is the second layer.
    if let Some(spaces) = &spaces {
        hits.retain(|h| spaces.contains(&h.space_id));
    }
    let resolved = db(state, move |conn| {
        let mut docs: HashMap<i64, Option<DocumentRef>> = HashMap::new();
        let mut devs: HashMap<i64, Option<String>> = HashMap::new();
        let mut out = Vec::with_capacity(hits.len());
        for h in hits {
            let Hit {
                document_id,
                page_no,
                device_ids,
                lang,
                score,
                snippet,
                codes,
                source,
                ai,
                ..
            } = h;
            let doc = match docs.entry(document_id) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(match documents::get(conn, document_id) {
                    Ok(d) => Some(DocumentRef {
                        id: d.id,
                        kind: d.kind,
                        newer_version_id: d.newer_version_id,
                        title: manualhive_core::display_title(
                            d.title.as_deref(),
                            d.pdf_metadata
                                .as_ref()
                                .and_then(|m| m.get("Title"))
                                .and_then(|t| t.as_str()),
                            &d.original_filename,
                        ),
                    }),
                    Err(DbError::NotFound(_)) => None,
                    Err(e) => return Err(e.into()),
                }),
            };
            let Some(doc) = doc else {
                continue;
            };
            let mut devices_out = Vec::new();
            for id in device_ids {
                let name = match devs.entry(id) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => e.insert(match devices::get(conn, id) {
                        Ok(d) => Some(d.name),
                        Err(DbError::NotFound(_)) => None,
                        Err(e) => return Err(e.into()),
                    }),
                };
                if let Some(name) = name {
                    devices_out.push(DeviceRef {
                        id,
                        name: name.clone(),
                    });
                }
            }
            out.push(SearchHit {
                document: DocumentRef {
                    id: doc.id,
                    title: doc.title.clone(),
                    kind: doc.kind,
                    newer_version_id: doc.newer_version_id,
                },
                devices: devices_out,
                page: page_no,
                lang,
                score,
                snippet,
                codes,
                source,
                ai: ai_match(conn, ai)?,
            });
        }
        Ok(out)
    })
    .await?;
    Ok(Found {
        total,
        hits: resolved,
        hidden_other_languages,
        semantic: Vec::new(),
    })
}

pub(crate) struct Found {
    pub total: usize,
    pub hits: Vec<SearchHit>,
    pub hidden_other_languages: usize,
    /// The pages found by meaning, with their similarity (hybrid search
    /// only).
    semantic: Vec<SemanticPage>,
}

/// What "Ask" retrieves: the best pages, and the similarity of
/// those found by meaning.
pub(crate) struct Retrieved {
    pub hits: Vec<SearchHit>,
    pub semantic: Vec<SemanticPage>,
}

/// The search behind "Ask your manuals": the same hybrid search as
/// [`search`] (BM25 alone when meaning search is not available), over
/// reader-visible text only for everyone (`req.ai_review` must be off), so
/// every user's answers rest on the same text.
pub(crate) async fn retrieve(
    state: &AppState,
    user: &ReaderUser,
    req: SearchRequest,
) -> Result<Retrieved, ApiError> {
    debug_assert!(!req.ai_review);
    let req = SearchRequest {
        ai_review: false,
        ..req
    };
    let found = run_hybrid(state, user, req).await?;
    Ok(Retrieved {
        hits: found.hits,
        semantic: found.semantic,
    })
}

/// `GET /api/search`.
pub async fn search(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<SearchParams>, QueryRejection>,
) -> Result<Json<SearchResponse>, ApiError> {
    let p = params(query)?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let offset = p.offset.unwrap_or(0);
    if offset > MAX_OFFSET {
        return Err(ApiError::bad_request(format!(
            "offset must be at most {MAX_OFFSET}"
        )));
    }
    let req = SearchRequest {
        q: p.q.clone(),
        device: p.device,
        devices: None,
        document: p.document,
        spaces: Some(if p.device.is_some() || p.document.is_some() {
            user.spaces.readable()
        } else {
            user.spaces.view()
        }),
        limit,
        offset,
        snippet_chars: SNIPPET_CHARS,
        lang_only: language_filter(&user, &p),
        exclude_documents: exclusions(&state, &user, p.document).await?,
        only_pages: None,
        exclude_pages: Vec::new(),
        ai_text: ai_text_for(&user),
        ai_review: ai_review_for(&user),
    };
    let language_only = req.lang_only.clone();
    let Found {
        total,
        hits,
        hidden_other_languages,
        ..
    } = run_hybrid(&state, &user, req).await?;
    let mut groups: Vec<SearchGroup> = Vec::new();
    for h in &hits {
        match groups.iter_mut().find(|g| g.document.id == h.document.id) {
            Some(g) => g.pages.push(h.page),
            None => groups.push(SearchGroup {
                document: DocumentRef {
                    id: h.document.id,
                    title: h.document.title.clone(),
                    kind: h.document.kind,
                    newer_version_id: h.document.newer_version_id,
                },
                pages: vec![h.page],
                best_score: h.score,
            }),
        }
    }
    Ok(Json(SearchResponse {
        query: p.q,
        total,
        limit,
        offset,
        indexing: state.search.is_rebuilding(),
        hits,
        groups,
        language_only,
        hidden_other_languages,
    }))
}

/// `GET /api/search/best`.
pub async fn best(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<SearchParams>, QueryRejection>,
) -> Result<Json<BestResponse>, ApiError> {
    let p = params(query)?;
    let req = SearchRequest {
        q: p.q.clone(),
        device: p.device,
        devices: None,
        document: p.document,
        spaces: Some(if p.device.is_some() || p.document.is_some() {
            user.spaces.readable()
        } else {
            user.spaces.view()
        }),
        limit: BEST_PAGES,
        offset: 0,
        snippet_chars: BEST_SNIPPET_CHARS,
        lang_only: language_filter(&user, &p),
        exclude_documents: exclusions(&state, &user, p.document).await?,
        only_pages: None,
        exclude_pages: Vec::new(),
        ai_text: ai_text_for(&user),
        ai_review: ai_review_for(&user),
    };
    let language_only = req.lang_only.clone();
    let found = run_hybrid(&state, &user, req).await?;
    Ok(Json(BestResponse {
        query: p.q,
        indexing: state.search.is_rebuilding(),
        hits: found.hits,
        language_only,
        hidden_other_languages: found.hidden_other_languages,
    }))
}

// -------------------------------------------------------------- hybrid --

/// Whether `q` may use semantic search: not when it holds a code or a
/// model number (a word with a digit), whose exact matches must keep
/// their priority.
pub fn semantic_query(q: &str) -> bool {
    let parsed = manualhive_search::ParsedQuery::parse(q);
    !parsed.is_empty() && parsed.codes().is_empty() && !q.chars().any(|c| c.is_ascii_digit())
}

/// The text search, fused with the semantic matches when hybrid search
/// is available for this user and query (see the module docs); otherwise
/// exactly [`run`].
async fn run_hybrid(
    state: &AppState,
    user: &ReaderUser,
    req: SearchRequest,
) -> Result<Found, ApiError> {
    if user.0.via == crate::auth::AuthVia::Lan
        || !semantic_query(&req.q)
        || req.offset + req.limit > MAX_OFFSET + MAX_LIMIT
    {
        return run(state, req).await;
    }
    check_scope(state, &req).await?;
    let langs: Vec<String> = match req.lang_only.as_deref().map(str::trim) {
        None | Some("") => Vec::new(),
        Some(l) => match l.to_ascii_lowercase().as_str() {
            "no" | "nb" | "nn" => vec!["no".into(), "nb".into(), "nn".into()],
            l => vec![l.to_owned()],
        },
    };
    let filter = manualhive_db::embeddings::ScanFilter {
        device: req.device,
        devices: req.devices.clone(),
        document: req.document,
        langs,
        exclude_documents: req.exclude_documents.clone(),
        spaces: req.spaces.clone(),
    };
    let who = embed::Searcher {
        user_id: Some(user.user.id),
    };
    // Belt and braces: the calls inside have their own short timeouts.
    let limit = state.ai.tuning().search_timeout + std::time::Duration::from_millis(500);
    let semantic = tokio::time::timeout(limit, embed::search(&state.ai, &req.q, filter, who))
        .await
        .ok()
        .flatten();
    let Some((pages, reranker)) = semantic.filter(|(p, _)| !p.is_empty()) else {
        return run_checked(state, req).await;
    };
    let window = run_checked(
        state,
        SearchRequest {
            offset: 0,
            limit: HYBRID_WINDOW,
            ..req.clone()
        },
    )
    .await?;
    let mut fused = fuse(window.hits, &pages);
    // Semantic pages outside the window may still match the text search
    // (ranked below it): they are text matches, with the text snippet.
    if window.total > HYBRID_WINDOW {
        let outside: Vec<(i64, i64)> = fused
            .iter()
            .filter(|f| !f.text_match)
            .map(|f| (f.document_id, f.page_no))
            .collect();
        if !outside.is_empty() {
            let matched = run_checked(
                state,
                SearchRequest {
                    offset: 0,
                    limit: outside.len(),
                    only_pages: Some(outside),
                    ..req.clone()
                },
            )
            .await?;
            for mut h in matched.hits {
                if let Some(f) = fused
                    .iter_mut()
                    .find(|f| f.document_id == h.document.id && f.page_no == h.page)
                {
                    h.score = f.score;
                    f.hit = Some(h);
                    f.text_match = true;
                }
            }
        }
    }
    let extra = semantic_hits(state, &pages, &fused, req.snippet_chars).await?;
    for (pos, hit) in extra {
        fused[pos].hit = Some(hit);
    }
    let mut fused: Vec<Fused> = fused.into_iter().filter(|f| f.hit.is_some()).collect();
    if let Some(r) = reranker {
        rerank(state, &r, &req.q, &mut fused, who).await?;
    }
    // Every text match is counted once in the text search's total; the
    // pages found by meaning alone come on top.
    let vector_only = fused.iter().filter(|f| !f.text_match).count();
    let total = window.total + vector_only;
    let len = fused.len();
    let end = req.offset + req.limit;
    // The text matches already listed: never repeated below.
    let listed: Vec<(i64, i64)> = fused
        .iter()
        .filter(|f| f.text_match)
        .map(|f| (f.document_id, f.page_no))
        .collect();
    let mut hits: Vec<SearchHit> = fused
        .into_iter()
        .skip(req.offset)
        .take(req.limit)
        .filter_map(|f| f.hit)
        .collect();
    // Below the fused list: the other text matches, in text-search order.
    if end > len && window.total > HYBRID_WINDOW {
        let from = req.offset.max(len);
        let tail = run_checked(
            state,
            SearchRequest {
                offset: from - len,
                limit: end - from,
                exclude_pages: listed,
                ..req
            },
        )
        .await?;
        for (i, mut h) in tail.hits.into_iter().enumerate() {
            h.score = rrf(HYBRID_WINDOW + from - len + i + 1);
            hits.push(h);
        }
    }
    Ok(Found {
        total,
        hits,
        hidden_other_languages: window.hidden_other_languages,
        semantic: pages,
    })
}

#[allow(clippy::cast_precision_loss)]
fn rrf(rank: usize) -> f32 {
    1.0 / (RRF_K + rank as f32)
}

/// One entry of the fused list.
struct Fused {
    hit: Option<SearchHit>,
    document_id: i64,
    page_no: i64,
    /// 1-based rank in the text results' window, if there.
    bm25_rank: Option<usize>,
    /// The text search matches the page (in the window or below it).
    text_match: bool,
    /// Index into the semantic pages, if there.
    semantic: Option<usize>,
    score: f32,
}

/// Reciprocal rank fusion of the text results' window (in order) and the
/// semantic pages (best first). Semantic pages outside the window have no
/// hit yet. The text list is cut at the window: a page ranked below it
/// scores by its semantic rank alone.
fn fuse(text: Vec<SearchHit>, pages: &[SemanticPage]) -> Vec<Fused> {
    let mut out: Vec<Fused> = text
        .into_iter()
        .enumerate()
        .map(|(i, h)| Fused {
            document_id: h.document.id,
            page_no: h.page,
            hit: Some(h),
            bm25_rank: Some(i + 1),
            text_match: true,
            semantic: None,
            score: rrf(i + 1),
        })
        .collect();
    for (j, p) in pages.iter().enumerate() {
        match out
            .iter_mut()
            .find(|f| f.document_id == p.document_id && f.page_no == p.page_no)
        {
            Some(f) => {
                f.semantic = Some(j);
                f.score += rrf(j + 1);
            }
            None => out.push(Fused {
                hit: None,
                document_id: p.document_id,
                page_no: p.page_no,
                bm25_rank: None,
                text_match: false,
                semantic: Some(j),
                score: rrf(j + 1),
            }),
        }
    }
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(
                a.bm25_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.bm25_rank.unwrap_or(usize::MAX)),
            )
            .then(a.document_id.cmp(&b.document_id))
            .then(a.page_no.cmp(&b.page_no))
    });
    for f in &mut out {
        if let Some(h) = &mut f.hit {
            h.score = f.score;
        }
    }
    out
}

/// A plain excerpt of at most `chars` characters, cut at a word.
fn excerpt(text: &str, chars: usize) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= chars {
        return clean;
    }
    // One character more: a word ending exactly at the limit is kept.
    let cut: String = clean.chars().take(chars + 1).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > chars / 2 => cut[..i].to_owned(),
        _ => cut.chars().take(chars).collect(),
    };
    format!("{cut}…")
}

/// Hits for the pages found only by meaning (positions in `fused`).
/// Pages whose document is gone are left out.
async fn semantic_hits(
    state: &AppState,
    pages: &[SemanticPage],
    fused: &[Fused],
    snippet_chars: usize,
) -> Result<Vec<(usize, SearchHit)>, ApiError> {
    let wanted: Vec<(usize, i64, i64, String, f32, bool)> = fused
        .iter()
        .enumerate()
        .filter(|(_, f)| f.hit.is_none())
        .filter_map(|(pos, f)| {
            let p = &pages[f.semantic?];
            Some((pos, p.document_id, p.page_no, p.text.clone(), f.score, p.ai))
        })
        .collect();
    db(state, move |conn| {
        let mut out = Vec::new();
        for (pos, doc_id, page_no, text, score, ai) in wanted {
            let d = match documents::get(conn, doc_id) {
                Ok(d) => d,
                Err(DbError::NotFound(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            let lang = match manualhive_db::pages::get(conn, doc_id, page_no) {
                Ok(p) => p.lang,
                Err(DbError::NotFound(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            let mut devs = Vec::new();
            for dev in documents::devices_of(conn, doc_id)? {
                devs.push(DeviceRef {
                    id: dev.id,
                    name: dev.name,
                });
            }
            out.push((
                pos,
                SearchHit {
                    document: DocumentRef {
                        id: d.id,
                        kind: d.kind,
                        newer_version_id: d.newer_version_id,
                        title: manualhive_core::display_title(
                            d.title.as_deref(),
                            d.pdf_metadata
                                .as_ref()
                                .and_then(|m| m.get("Title"))
                                .and_then(|t| t.as_str()),
                            &d.original_filename,
                        ),
                    },
                    devices: devs,
                    page: page_no,
                    lang,
                    score,
                    snippet: Snippet {
                        text: excerpt(&text, snippet_chars),
                        highlights: Vec::new(),
                    },
                    codes: Vec::new(),
                    source: MatchKind::Semantic,
                    // The chunk holds all of a page's AI text (summaries,
                    // keywords, questions): labelled as AI text in general.
                    ai: ai.then(|| AiMatch {
                        kind: "text".into(),
                        lang: String::new(),
                        figure: None,
                    }),
                },
            ));
        }
        Ok(out)
    })
    .await
}

/// Lets the reranker reorder the best [`embed::RERANK_TOP`] entries (their
/// page text, or the chunk found by meaning). Left as it is when the
/// reranker fails or is slow. Entries of documents no AI may read
/// (`manualhive_db::ai_text::AI_READABLE`: receipts, warranty papers, links) are never sent: they keep their places and the others are
/// reordered around them.
async fn rerank(
    state: &AppState,
    reranker: &manualhive_db::ai::RoleModel,
    q: &str,
    fused: &mut Vec<Fused>,
    who: embed::Searcher,
) -> Result<(), ApiError> {
    let n = fused.len().min(embed::RERANK_TOP);
    if n < 2 {
        return Ok(());
    }
    let keys: Vec<(i64, i64)> = fused[..n]
        .iter()
        .map(|f| (f.document_id, f.page_no))
        .collect();
    let passages: Vec<Option<String>> = db(state, move |conn| {
        let mut out = Vec::with_capacity(keys.len());
        for (doc, page) in keys {
            if !manualhive_db::ai_text::readable(conn, doc)? {
                out.push(None);
                continue;
            }
            out.push(Some(match manualhive_db::pages::get(conn, doc, page) {
                Ok(p) => p.text,
                Err(DbError::NotFound(_)) => String::new(),
                Err(e) => return Err(e.into()),
            }));
        }
        Ok(out)
    })
    .await?;
    // The places of the entries the reranker may read.
    let slots: Vec<usize> = passages
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.is_some().then_some(i))
        .collect();
    if slots.len() < 2 {
        return Ok(());
    }
    let passages: Vec<String> = passages.into_iter().flatten().collect();
    let limit = state.ai.tuning().search_timeout + std::time::Duration::from_millis(500);
    let Ok(Some(order)) =
        tokio::time::timeout(limit, embed::rerank(&state.ai, reranker, q, &passages, who)).await
    else {
        return Ok(());
    };
    // The reordered entries fill the readable places and keep the scores
    // of the places they move to; the others stay where they are.
    let scores: Vec<f32> = fused[..n].iter().map(|f| f.score).collect();
    let mut head: Vec<Option<Fused>> = fused.drain(..n).map(Some).collect();
    let mut moved: Vec<Fused> = order
        .into_iter()
        .filter_map(|k| slots.get(k).and_then(|&i| head[i].take()))
        .collect();
    moved.extend(slots.iter().filter_map(|&i| head[i].take()));
    let mut moved = moved.into_iter();
    let mut ordered: Vec<Fused> = Vec::with_capacity(n);
    for (kept, score) in head.into_iter().zip(scores) {
        if let Some(f) = kept {
            ordered.push(f);
        } else if let Some(mut f) = moved.next() {
            f.score = score;
            if let Some(h) = &mut f.hit {
                h.score = score;
            }
            ordered.push(f);
        }
    }
    fused.splice(0..0, ordered);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_model_numbers_stay_text_only() {
        assert!(semantic_query("water won't drain"));
        assert!(semantic_query("Wasser läuft nicht ab"));
        for q in ["E24", "error E24", "F-05", "WM14T409", "filter 2", ""] {
            assert!(!semantic_query(q), "{q}");
        }
    }

    #[test]
    fn excerpts_are_cut_at_a_word() {
        assert_eq!(excerpt("a  b\nc", 10), "a b c");
        assert_eq!(excerpt("pump out the water now", 12), "pump out the…");
    }
}
