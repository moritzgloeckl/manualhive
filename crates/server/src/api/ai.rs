//! AI settings, providers, queue and usage, see [`crate::ai`].
//! Admins only (readers, editors and the home-network guest get 403).
//!
//! - `GET/PUT /api/settings/ai`: the AI switch (outbound feature `ai`),
//!   per-feature switches, the model per role, budgets. Switching a feature
//!   off cancels its queued and running jobs; switching AI off stops the
//!   worker (running jobs go back to the queue).
//! - `POST /api/ai/providers`, `PUT/DELETE /api/ai/providers/{id}`: the
//!   providers; the API key is write-only (absent keeps, empty removes), a
//!   new address origin needs it entered again (as for Paperless-ngx).
//! - `POST /api/ai/providers/{id}/test`: "Test connection" lists the
//!   provider's models and runs a tiny call with the chosen (or given)
//!   model.
//! - `GET /api/ai/hardware`: this machine (CPU, cores, memory,
//!   architecture, GPU), its tier and what to switch on there.
//! - `POST /api/ai/providers/{id}/probe`: lists the provider's models
//!   with their sizes, measures a model's prompt and generation speed and
//!   says whether "Ask" should generate answers or show pages only.
//! - `GET /api/ai/queue`, `POST /api/ai/queue/pause|resume`,
//!   `POST /api/ai/queue/test`: queue status and a test job.
//! - `GET /api/ai/usage`: today's totals and the latest calls.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::ai::{
    self as store, AiJob, AiSettings, Budget, Counts, JobState, NewJob, NewProvider, Provider,
    ProviderKind, ProviderOptions, ProviderUpdate, Role, RoleModel, Roles, Totals, Usage,
};
use manualhive_db::outbound;
use manualhive_db::rusqlite::Connection;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use super::integrations::check_secret;
use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::ai::hardware::{self, Hardware, Reason, Recommendation, Tier};
use crate::ai::probe::{self, Answers, Speed, Thresholds, Warning};
use crate::ai::queue::{BudgetStatus, TEST_KIND};
use crate::ai::{
    AiError, ChatRequest, PROBE_FEATURE, Scope, TEST_FEATURE, WipeError, anthropic, network,
};
use crate::auth::AdminUser;

impl From<AiError> for ApiError {
    fn from(e: AiError) -> Self {
        let msg = e.to_string();
        match e {
            AiError::Disabled(_) => ApiError::forbidden_code("feature_disabled", msg),
            AiError::NotConfigured(_) => ApiError::new(StatusCode::CONFLICT, "not_configured", msg),
            AiError::Invalid(_) | AiError::NotSupported(_) => ApiError::bad_request(msg),
            AiError::InsecureKey(_) => ApiError::bad_request_code("insecure_key", msg),
            AiError::Timeout => ApiError::new(StatusCode::GATEWAY_TIMEOUT, "upstream_timeout", msg),
            AiError::Cancelled => ApiError::new(StatusCode::CONFLICT, "cancelled", msg),
            AiError::BudgetExhausted => {
                ApiError::new(StatusCode::CONFLICT, "budget_exhausted", msg)
            }
            _ => ApiError::new(StatusCode::BAD_GATEWAY, "upstream_error", msg),
        }
    }
}

/// Missing: keep; `null`: clear; a value: set.
fn double<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

// ---------------------------------------------------------- settings --

#[derive(Debug, Serialize)]
pub struct ProviderView {
    #[serde(flatten)]
    pub provider: Provider,
    /// Requests to it leave the home network (a cloud service).
    pub leaves_home_network: bool,
    /// Its key would travel over plain `http://` outside the home network
    /// and no admin allowed that: calls are refused (`insecure_key`) until
    /// the provider is edited.
    pub key_blocked: bool,
}

fn provider_view(p: Provider) -> ProviderView {
    ProviderView {
        leaves_home_network: network::leaves_home_str(&p.base_url),
        key_blocked: network::key_unencrypted(&p.base_url, p.key_set)
            && !p.options.insecure_http_allowed,
        provider: p,
    }
}

/// Defaults the UI offers.
#[derive(Debug, Serialize)]
pub struct Defaults {
    pub anthropic_model: &'static str,
    pub anthropic_url: &'static str,
    pub anthropic_version: &'static str,
    pub efforts: &'static [&'static str],
    pub ollama_url: &'static str,
    pub max_concurrency: u32,
    /// The range of `vision_max_px`.
    pub vision_min_px: u32,
    pub vision_max_px: u32,
    pub max_ask_daily_cap: u64,
    pub max_ask_concurrency: u32,
    pub max_ask_per_minute: u32,
    /// The range of `retention_days`.
    pub min_retention_days: u32,
    pub max_retention_days: u32,
    /// What an admin types to delete all AI data.
    pub delete_phrase: &'static str,
}

#[derive(Debug, Serialize)]
pub struct AiView {
    /// The `ai` outbound switch (off by default).
    pub enabled: bool,
    /// Every AI feature with its switch.
    pub features: BTreeMap<String, bool>,
    pub roles: Roles,
    pub budget: Budget,
    pub paused: bool,
    /// The tier the setup wizard was finished for.
    pub tier: Option<String>,
    /// "Ask" shows the best pages without a generated answer.
    pub ask_pages_only: bool,
    /// The optional reranker of hybrid search (OpenAI-compatible
    /// `/v1/rerank`).
    pub reranker: Option<RoleModel>,
    /// Longest side, in pixels, of a picture sent to the vision model.
    pub vision_max_px: u32,
    /// Most Ask answers a day (0: no cap).
    pub ask_daily_cap: u64,
    /// Ask answers written at once.
    pub ask_concurrency: u32,
    /// Ask answers written today (counted against the cap).
    pub ask_answers_today: u64,
    /// Questions per user and minute (0: no limit).
    pub ask_per_minute: u32,
    /// Days the AI ledgers and the Ask log are kept.
    pub retention_days: u32,
    /// Logged Ask questions kept at most (oldest go first); a deleted
    /// user's go with them.
    pub ask_log_rows: i64,
    pub providers: Vec<ProviderView>,
    pub defaults: Defaults,
}

fn view(conn: &Connection) -> Result<AiView, ApiError> {
    let s = store::get_settings(conn)?;
    let vision_max_px = s.vision_side();
    let (ask_daily_cap, ask_concurrency) = (s.ask_cap(), s.ask_parallel());
    let (ask_per_minute, retention_days) = (s.ask_rate(), s.retention());
    Ok(AiView {
        enabled: outbound::feature_enabled(conn, outbound::AI)?,
        features: s
            .all_features()
            .into_iter()
            .map(|(f, on)| (f.to_owned(), on))
            .collect(),
        roles: s.roles,
        budget: s.budget,
        paused: s.paused,
        tier: s.tier,
        ask_pages_only: s.ask_pages_only,
        vision_max_px,
        ask_daily_cap,
        ask_concurrency,
        ask_per_minute,
        retention_days,
        ask_answers_today: manualhive_db::ai_answers::written_since(
            conn,
            store::day_start(manualhive_db::now_ms()),
        )?,
        ask_log_rows: manualhive_db::ai_answers::MAX_ROWS,
        reranker: s.reranker,
        providers: store::providers(conn)?
            .into_iter()
            .map(provider_view)
            .collect(),
        defaults: Defaults {
            anthropic_model: anthropic::DEFAULT_MODEL,
            anthropic_url: anthropic::DEFAULT_URL,
            anthropic_version: anthropic::VERSION,
            efforts: anthropic::EFFORTS,
            ollama_url: "http://localhost:11434",
            max_concurrency: store::MAX_CONCURRENCY,
            vision_min_px: *store::VISION_MAX_PX_RANGE.start(),
            vision_max_px: *store::VISION_MAX_PX_RANGE.end(),
            max_ask_daily_cap: store::MAX_ASK_DAILY_CAP,
            max_ask_concurrency: store::MAX_ASK_CONCURRENCY,
            max_ask_per_minute: store::MAX_ASK_PER_MINUTE,
            min_retention_days: store::MIN_RETENTION_DAYS,
            max_retention_days: store::MAX_RETENTION_DAYS,
            delete_phrase: DELETE_PHRASE,
        },
    })
}

/// `GET /api/settings/ai` (admins).
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<AiView>, ApiError> {
    Ok(Json(db(&state, |conn| view(conn)).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RolesInput {
    #[serde(deserialize_with = "double")]
    pub chat: Option<Option<RoleModel>>,
    #[serde(deserialize_with = "double")]
    pub vision: Option<Option<RoleModel>>,
    #[serde(deserialize_with = "double")]
    pub embedding: Option<Option<RoleModel>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetInput {
    pub daily_requests: Option<u64>,
    pub daily_tokens: Option<u64>,
    pub concurrency: Option<u32>,
    /// Hard cap on AI calls per month, every feature (0: no cap).
    pub monthly_requests: Option<u64>,
    /// Hard cap on tokens per month, every feature (0: no cap).
    pub monthly_tokens: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsInput {
    /// The `ai` outbound switch.
    pub enabled: Option<bool>,
    pub features: Option<Map<String, Value>>,
    pub roles: Option<RolesInput>,
    pub budget: Option<BudgetInput>,
    /// The tier the setup wizard was finished for (`null` clears).
    #[serde(deserialize_with = "double")]
    pub tier: Option<Option<String>>,
    pub ask_pages_only: Option<bool>,
    /// The reranker of hybrid search (`null` removes it). Only
    /// OpenAI-compatible providers serve `/v1/rerank`.
    #[serde(deserialize_with = "double")]
    pub reranker: Option<Option<RoleModel>>,
    /// Longest side of a picture sent to the vision model (256–4096).
    pub vision_max_px: Option<u32>,
    /// Most Ask answers a day (0: no cap).
    pub ask_daily_cap: Option<u64>,
    /// Ask answers written at once (1–8).
    pub ask_concurrency: Option<u32>,
    /// Questions per user and minute (0: no limit; at most 120).
    pub ask_per_minute: Option<u32>,
    /// Days the AI ledgers and the Ask log are kept (32–3650).
    pub retention_days: Option<u32>,
}

/// Most calls or tokens a daily budget may name.
const MAX_BUDGET: u64 = 1_000_000_000_000;

/// `PUT /api/settings/ai` (admins).
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SettingsInput>,
) -> Result<Json<AiView>, ApiError> {
    // A changed retention applies at once (otherwise hourly).
    let prune = input.retention_days.is_some();
    let (out, off) = db(&state, move |conn| {
        write_tx(conn, |tx| {
            if let Some(on) = input.enabled {
                outbound::set_features(tx, &[(outbound::AI.to_owned(), on)])?;
            }
            let mut s: AiSettings = store::get_settings(tx)?;
            let mut off: Vec<String> = Vec::new();
            if let Some(features) = input.features {
                for (k, v) in features {
                    if !store::FEATURES.contains(&k.as_str()) {
                        return Err(ApiError::bad_request(format!("unknown AI feature {k:?}")));
                    }
                    let on = v.as_bool().ok_or_else(|| {
                        ApiError::bad_request(format!("features.{k} must be true or false"))
                    })?;
                    if s.feature_on(&k) && !on {
                        off.push(k.clone());
                    }
                    s.features.insert(k, on);
                }
            }
            if let Some(roles) = input.roles {
                for (role, v) in [
                    (Role::Chat, roles.chat),
                    (Role::Vision, roles.vision),
                    (Role::Embedding, roles.embedding),
                ] {
                    let Some(v) = v else { continue };
                    let v = v.map(|mut r| {
                        r.model = r.model.trim().to_owned();
                        r
                    });
                    if let Some(r) = &v {
                        let p = store::provider(tx, r.provider_id).map_err(|_| {
                            ApiError::bad_request(format!(
                                "the {} provider does not exist",
                                role.as_str()
                            ))
                        })?;
                        if role == Role::Embedding && p.kind == ProviderKind::Anthropic {
                            return Err(ApiError::bad_request(
                                "Anthropic offers no embeddings; choose an OpenAI-compatible \
                                 or Ollama provider for the embedding model",
                            ));
                        }
                    }
                    s.roles.set(role, v);
                }
            }
            if let Some(b) = input.budget {
                if let Some(n) = b.daily_requests {
                    s.budget.daily_requests = n.min(MAX_BUDGET);
                }
                if let Some(n) = b.daily_tokens {
                    s.budget.daily_tokens = n.min(MAX_BUDGET);
                }
                if let Some(c) = b.concurrency {
                    s.budget.concurrency = c;
                }
                if let Some(n) = b.monthly_requests {
                    s.budget.monthly_requests = n.min(MAX_BUDGET);
                }
                if let Some(n) = b.monthly_tokens {
                    s.budget.monthly_tokens = n.min(MAX_BUDGET);
                }
            }
            if let Some(t) = input.tier {
                if let Some(t) = &t
                    && Tier::parse(t).is_none()
                {
                    return Err(ApiError::bad_request("tier must be pi, mini_pc or gpu"));
                }
                s.tier = t;
            }
            if let Some(p) = input.ask_pages_only {
                s.ask_pages_only = p;
            }
            if let Some(px) = input.vision_max_px {
                if !store::VISION_MAX_PX_RANGE.contains(&px) {
                    return Err(ApiError::bad_request(format!(
                        "the picture size for the vision model must be between {} and {} pixels",
                        store::VISION_MAX_PX_RANGE.start(),
                        store::VISION_MAX_PX_RANGE.end()
                    )));
                }
                s.vision_max_px = px;
            }
            if let Some(cap) = input.ask_daily_cap {
                if cap > store::MAX_ASK_DAILY_CAP {
                    return Err(ApiError::bad_request(format!(
                        "the daily answer cap must be between 0 and {}",
                        store::MAX_ASK_DAILY_CAP
                    )));
                }
                s.ask_daily_cap = Some(cap);
            }
            if let Some(n) = input.ask_concurrency {
                if !(1..=store::MAX_ASK_CONCURRENCY).contains(&n) {
                    return Err(ApiError::bad_request(format!(
                        "answers at once must be between 1 and {}",
                        store::MAX_ASK_CONCURRENCY
                    )));
                }
                s.ask_concurrency = Some(n);
            }
            if let Some(n) = input.ask_per_minute {
                if n > store::MAX_ASK_PER_MINUTE {
                    return Err(ApiError::bad_request(format!(
                        "questions per minute must be between 0 and {}",
                        store::MAX_ASK_PER_MINUTE
                    )));
                }
                s.ask_per_minute = Some(n);
            }
            if let Some(d) = input.retention_days {
                if !(store::MIN_RETENTION_DAYS..=store::MAX_RETENTION_DAYS).contains(&d) {
                    return Err(ApiError::bad_request(format!(
                        "the AI ledgers must be kept between {} and {} days",
                        store::MIN_RETENTION_DAYS,
                        store::MAX_RETENTION_DAYS
                    )));
                }
                s.retention_days = Some(d);
            }
            if let Some(r) = input.reranker {
                let r = r.map(|mut r| {
                    r.model = r.model.trim().to_owned();
                    r
                });
                if let Some(r) = &r {
                    let p = store::provider(tx, r.provider_id).map_err(|_| {
                        ApiError::bad_request("the reranker's provider does not exist")
                    })?;
                    if p.kind != ProviderKind::Openai {
                        return Err(ApiError::bad_request(
                            "the reranker needs an OpenAI-compatible provider (llama.cpp \
                             server, vLLM) that serves /v1/rerank",
                        ));
                    }
                    if r.model.is_empty() {
                        return Err(ApiError::bad_request("the reranker needs a model name"));
                    }
                }
                s.reranker = r;
            }
            store::set_settings(tx, &s)?;
            let refs: Vec<&str> = off.iter().map(String::as_str).collect();
            store::cancel_features(tx, &refs)?;
            Ok((view(tx)?, off))
        })
    })
    .await?;
    if !off.is_empty() {
        state.ai.cancel_running(|f| off.iter().any(|o| o == f));
    }
    state.ai.sync().await;
    if prune {
        state.ai.prune_ledgers(true).await;
    }
    tracing::info!(by = %user.user.username, "AI settings changed");
    Ok(Json(out))
}

// --------------------------------------------------------- providers --

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderInput {
    pub name: Option<String>,
    pub kind: String,
    pub base_url: String,
    /// Write-only.
    pub api_key: Option<String>,
    /// Anthropic: `low`, `medium` or `high`.
    pub effort: Option<String>,
    pub structured_output: Option<bool>,
    /// Send the key over plain `http://` to a host outside the home
    /// network anyway.
    #[serde(default)]
    pub allow_insecure_http: bool,
}

fn kind(raw: &str) -> Result<ProviderKind, ApiError> {
    ProviderKind::parse(raw)
        .ok_or_else(|| ApiError::bad_request("kind must be openai, ollama or anthropic"))
}

fn address(kind: ProviderKind, raw: &str) -> Result<String, ApiError> {
    let url = super::finder::base_url(raw, "The provider address")?;
    crate::ai::client::base_url(kind, &url)?;
    Ok(url)
}

fn effort(kind: ProviderKind, raw: Option<String>) -> Result<Option<String>, ApiError> {
    match raw
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty())
    {
        None => Ok(None),
        Some(_) if kind != ProviderKind::Anthropic => Ok(None),
        Some(e) if anthropic::EFFORTS.contains(&e.as_str()) => Ok(Some(e)),
        Some(_) => Err(ApiError::bad_request("effort must be low, medium or high")),
    }
}

/// Refuses a key sent unencrypted (`http://`) to a host outside the home
/// network, unless the admin explicitly allows it: anyone on the way could
/// read it. `Ok(true)`: such a key, allowed (stored with the provider so
/// calls go ahead).
fn check_key_transport(base_url: &str, has_key: bool, allowed: bool) -> Result<bool, ApiError> {
    if !network::key_unencrypted(base_url, has_key) {
        return Ok(false);
    }
    if allowed {
        tracing::warn!(
            "an AI provider outside the home network gets its API key over plain http:// \
             (allowed by an admin)"
        );
        return Ok(true);
    }
    Err(ApiError::bad_request_code(
        "insecure_key",
        "this address is outside your home network and uses plain http://, so the API key \
         would travel unencrypted; use https:// (or allow it explicitly)",
    ))
}

fn default_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Openai => "OpenAI-compatible",
        ProviderKind::Ollama => "Ollama",
        ProviderKind::Anthropic => "Anthropic",
    }
}

/// `POST /api/ai/providers` (admins): 201 with the provider.
pub async fn create_provider(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<ProviderInput>,
) -> Result<(StatusCode, Json<ProviderView>), ApiError> {
    let kind = kind(&input.kind)?;
    let base_url = address(kind, &input.base_url)?;
    check_secret("api_key", input.api_key.as_ref())?;
    let insecure_http_allowed = check_key_transport(
        &base_url,
        input.api_key.as_deref().is_some_and(|k| !k.is_empty()),
        input.allow_insecure_http,
    )?;
    let options = ProviderOptions {
        effort: effort(kind, input.effort)?,
        structured_output: input.structured_output.unwrap_or(true),
        insecure_http_allowed,
    };
    let name = input
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| default_name(kind).to_owned());
    let p = NewProvider {
        name,
        kind,
        base_url,
        api_key: input.api_key,
        options,
    };
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(provider_view(store::create_provider(tx, &p)?))
        })
    })
    .await?;
    tracing::info!(by = %user.user.username, provider = out.provider.id, "AI provider added");
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderUpdateInput {
    pub name: Option<String>,
    pub base_url: Option<String>,
    /// Write-only: absent keeps, `""` removes, a value replaces.
    pub api_key: Option<String>,
    pub effort: Option<String>,
    pub structured_output: Option<bool>,
    /// See [`ProviderInput::allow_insecure_http`].
    pub allow_insecure_http: bool,
}

/// `PUT /api/ai/providers/{id}` (admins). A new address origin while a key
/// is stored needs the key again (400).
pub async fn update_provider(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<ProviderUpdateInput>,
) -> Result<Json<ProviderView>, ApiError> {
    check_secret("api_key", input.api_key.as_ref())?;
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let p = store::provider(tx, id)?;
            let base_url = match input.base_url.as_deref() {
                Some(raw) => Some(address(p.kind, raw)?),
                None => None,
            };
            if let Some(new) = &base_url {
                let moved = super::integrations::origin(Some(new))
                    != super::integrations::origin(Some(&p.base_url));
                if moved && p.key_set && input.api_key.is_none() {
                    return Err(ApiError::bad_request(
                        "enter the API key again when changing the provider's address \
                         (or send an empty key to remove it)",
                    ));
                }
            }
            let mut options = p.options.clone();
            if base_url.is_some() || input.api_key.is_some() || input.allow_insecure_http {
                let has_key = match input.api_key.as_deref() {
                    Some(k) => !k.is_empty(),
                    None => p.key_set,
                };
                options.insecure_http_allowed = check_key_transport(
                    base_url.as_deref().unwrap_or(&p.base_url),
                    has_key,
                    input.allow_insecure_http,
                )?;
            }
            if input.effort.is_some() {
                options.effort = effort(p.kind, input.effort)?;
            }
            if let Some(on) = input.structured_output {
                options.structured_output = on;
            }
            let u = ProviderUpdate {
                name: input.name,
                base_url,
                api_key: input.api_key.map(Some),
                options: Some(options),
            };
            Ok(provider_view(store::update_provider(tx, id, &u)?))
        })
    })
    .await?;
    // Search-time pauses and cached state belong to the old settings.
    state.ai.sync().await;
    tracing::info!(by = %user.user.username, provider = id, "AI provider changed");
    Ok(Json(out))
}

/// `DELETE /api/ai/providers/{id}` (admins): the roles using it are
/// cleared.
pub async fn delete_provider(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(store::delete_provider(tx, id)?))
    })
    .await?;
    state.ai.sync().await;
    tracing::info!(by = %user.user.username, provider = id, "AI provider removed");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestInput {
    /// The model to try (default: the chat, vision or embedding model
    /// chosen with this provider).
    pub model: Option<String>,
}

/// One tried call.
#[derive(Debug, Serialize)]
pub struct Tried {
    pub ok: bool,
    pub model: String,
    /// The first words of the answer (chat).
    pub reply: Option<String>,
    /// Vector length (embedding).
    pub dimensions: Option<usize>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TestResult {
    /// Everything tried worked.
    pub ok: bool,
    pub models: Vec<String>,
    pub models_error: Option<String>,
    pub chat: Option<Tried>,
    pub embed: Option<Tried>,
    pub leaves_home_network: bool,
}

/// Most model names returned.
const MAX_MODELS: usize = 500;

/// Longest model name accepted (bytes).
const MAX_MODEL_NAME_BYTES: usize = 200;

/// A model name from a request: trimmed, empty means none, too long or
/// with control characters is refused (400).
fn model_input(raw: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(m) = raw.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if m.len() > MAX_MODEL_NAME_BYTES {
        return Err(ApiError::bad_request(format!(
            "the model name is longer than {MAX_MODEL_NAME_BYTES} bytes"
        )));
    }
    if m.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "the model name contains control characters",
        ));
    }
    Ok(Some(m))
}

/// `POST /api/ai/providers/{id}/test` `{model?}` (admins; needs AI on).
pub async fn test_provider(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<TestInput>,
) -> Result<Json<TestResult>, ApiError> {
    let (p, s) = db(&state, move |conn| {
        Ok((store::provider(conn, id)?, store::get_settings(conn)?))
    })
    .await?;
    let given = model_input(input.model)?;
    let mine = |role: Role| {
        s.roles
            .get(role)
            .filter(|r| r.provider_id == id)
            .map(|r| r.model.clone())
    };
    let chat_model = given
        .clone()
        .or_else(|| mine(Role::Chat))
        .or_else(|| mine(Role::Vision));
    let embed_model = if given.is_none() && p.kind != ProviderKind::Anthropic {
        mine(Role::Embedding)
    } else {
        None
    };
    let scope = Scope {
        user_id: Some(user.user.id),
        ..Scope::new(TEST_FEATURE)
    };
    let lister = state
        .ai
        .provider_client(id, chat_model.clone().unwrap_or_default(), scope.clone())
        .await?;
    let (models, models_error) = match lister.models().await {
        Ok(mut m) => {
            m.truncate(MAX_MODELS);
            (m, None)
        }
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let mut chat = None;
    if let Some(model) = chat_model {
        let c = state
            .ai
            .provider_client(id, model.clone(), scope.clone())
            .await?;
        let started = std::time::Instant::now();
        let req = ChatRequest::user("Reply with the single word OK.", 1024);
        let res = c.chat(&req).await;
        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        chat = Some(match res {
            Ok(r) => Tried {
                ok: true,
                model,
                reply: Some(r.text.trim().chars().take(200).collect()),
                dimensions: None,
                tokens_in: r.usage.input,
                tokens_out: r.usage.output,
                duration_ms: ms,
                error: None,
            },
            Err(e) => Tried {
                ok: false,
                model,
                reply: None,
                dimensions: None,
                tokens_in: 0,
                tokens_out: 0,
                duration_ms: ms,
                error: Some(e.to_string()),
            },
        });
    }
    let mut embed = None;
    if let Some(model) = embed_model {
        let c = state
            .ai
            .provider_client(id, model.clone(), scope.clone())
            .await?;
        let started = std::time::Instant::now();
        let res = c.embed(&["Manual Hive connection test".to_owned()]).await;
        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        embed = Some(match res {
            Ok(e) => Tried {
                ok: true,
                model,
                reply: None,
                dimensions: e.vectors.first().map(Vec::len),
                tokens_in: e.usage.input,
                tokens_out: 0,
                duration_ms: ms,
                error: None,
            },
            Err(e) => Tried {
                ok: false,
                model,
                reply: None,
                dimensions: None,
                tokens_in: 0,
                tokens_out: 0,
                duration_ms: ms,
                error: Some(e.to_string()),
            },
        });
    }
    let ok = models_error.is_none()
        && chat.as_ref().is_none_or(|t| t.ok)
        && embed.as_ref().is_none_or(|t| t.ok);
    Ok(Json(TestResult {
        ok,
        models,
        models_error,
        chat,
        embed,
        leaves_home_network: network::leaves_home_str(&p.base_url),
    }))
}

// ------------------------------------------------------------ setup --

#[derive(Debug, Serialize)]
pub struct HardwareView {
    pub hardware: Hardware,
    /// The tier this machine is in.
    pub tier: Tier,
    pub reason: Reason,
    /// What to switch on, per tier (the detected one first).
    pub recommendations: Vec<Recommendation>,
    /// The probe's thresholds.
    pub thresholds: Thresholds,
}

/// `GET /api/ai/hardware` (admins): reads this machine (no network; works
/// with AI off).
pub async fn hardware(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<HardwareView>, ApiError> {
    let t = state.ai.tuning();
    let hw =
        tokio::task::spawn_blocking(move || hardware::detect(&t.hardware_root, &t.hardware_arch))
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("hardware detection failed: {e}");
                Hardware {
                    arch: std::env::consts::ARCH.to_owned(),
                    ..Hardware::default()
                }
            });
    let (tier, reason) = hardware::classify(&hw);
    let mut recommendations = vec![hardware::recommend(tier)];
    recommendations.extend(
        Tier::ALL
            .into_iter()
            .filter(|t| *t != tier)
            .map(hardware::recommend),
    );
    Ok(Json(HardwareView {
        hardware: hw,
        tier,
        reason,
        recommendations,
        thresholds: probe::thresholds(),
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProbeInput {
    /// The chat model to measure (default: the chat model chosen with this
    /// provider).
    pub model: Option<String>,
    /// Measure the speed (default true; false only lists the models).
    pub measure: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ProbeResult {
    pub models: Vec<crate::ai::ModelInfo>,
    pub models_error: Option<String>,
    /// The model measured or assessed.
    pub model: Option<String>,
    /// Its parameters in billions, if known.
    pub params_b: Option<f64>,
    pub speed: Option<Speed>,
    /// Why the speed could not be measured.
    pub error: Option<String>,
    pub warnings: Vec<Warning>,
    /// What "Ask" should do with this model.
    pub answers: Answers,
    pub thresholds: Thresholds,
    pub leaves_home_network: bool,
}

/// `POST /api/ai/providers/{id}/probe` `{model?, measure?}` (admins; needs
/// AI on): lists the models with their sizes and measures the model's
/// speed through the AI client (ledger, caps, no redirects).
pub async fn probe_provider(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<ProbeInput>,
) -> Result<Json<ProbeResult>, ApiError> {
    let (p, s) = db(&state, move |conn| {
        Ok((store::provider(conn, id)?, store::get_settings(conn)?))
    })
    .await?;
    let model = model_input(input.model)?.or_else(|| {
        s.roles
            .get(Role::Chat)
            .filter(|r| r.provider_id == id)
            .map(|r| r.model.clone())
    });
    let scope = Scope {
        user_id: Some(user.user.id),
        ..Scope::new(PROBE_FEATURE)
    };
    let lister = state
        .ai
        .provider_client(id, model.clone().unwrap_or_default(), scope.clone())
        .await?;
    let (models, models_error) = match lister.model_list().await {
        Ok(mut m) => {
            m.truncate(MAX_MODELS);
            (m, None)
        }
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let params_b = model.as_deref().and_then(|name| {
        models
            .iter()
            .find(|m| m.name == name)
            .and_then(|m| m.params_b)
            .or_else(|| probe::params_from_name(name))
    });
    let mut speed = None;
    let mut error = None;
    if let Some(name) = &model
        && input.measure.unwrap_or(true)
    {
        let c = state
            .ai
            .provider_client(id, name.clone(), scope.clone())
            .await?;
        match probe::measure(c, state.ai.tuning().probe_cap).await {
            Ok(sp) => speed = Some(sp),
            Err(e) => error = Some(e.to_string()),
        }
    }
    let assessment = probe::assess(params_b, speed.as_ref());
    tracing::info!(
        by = %user.user.username,
        provider = id,
        answers = ?assessment.answers,
        "AI provider probed"
    );
    Ok(Json(ProbeResult {
        models,
        models_error,
        model,
        params_b,
        speed,
        error,
        warnings: assessment.warnings,
        answers: assessment.answers,
        thresholds: probe::thresholds(),
        leaves_home_network: network::leaves_home_str(&p.base_url),
    }))
}

// ------------------------------------------------------------- queue --

/// A job as listed (without payload and result).
#[derive(Debug, Serialize)]
pub struct JobView {
    pub id: i64,
    pub kind: String,
    pub feature: String,
    pub state: JobState,
    pub priority: i64,
    pub attempts: i64,
    pub max_attempts: i64,
    pub error: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

impl From<AiJob> for JobView {
    fn from(j: AiJob) -> Self {
        JobView {
            id: j.id,
            kind: j.kind,
            feature: j.feature,
            state: j.state,
            priority: j.priority,
            attempts: j.attempts,
            max_attempts: j.max_attempts,
            error: j.error,
            created_at: j.created_at,
            finished_at: j.finished_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct QueueView {
    pub enabled: bool,
    pub paused: bool,
    pub worker_running: bool,
    pub counts: Counts,
    pub per_feature: BTreeMap<String, Counts>,
    pub budget: BudgetStatus,
    pub recent: Vec<JobView>,
    /// How far the embedding for hybrid search has come.
    pub embeddings: crate::ai::embed::EmbeddingStatus,
    /// How far AI ingest has come, with the skipped pages.
    pub ingest: crate::ai::ingest::IngestStatus,
}

/// Jobs listed.
const RECENT_JOBS: usize = 20;

async fn queue_view(state: &AppState) -> Result<QueueView, ApiError> {
    let st = state.ai.status().await?;
    let (recent, embeddings, ingest) = db(state, |conn| {
        Ok((
            store::recent_jobs(conn, RECENT_JOBS)?,
            crate::ai::embed::status(conn)?,
            crate::ai::ingest::status(conn)?,
        ))
    })
    .await?;
    Ok(QueueView {
        enabled: st.enabled,
        paused: st.paused,
        worker_running: st.worker_running,
        counts: st.counts,
        per_feature: st.per_feature,
        budget: st.budget,
        recent: recent.into_iter().map(JobView::from).collect(),
        embeddings,
        ingest,
    })
}

/// `GET /api/ai/queue` (admins).
pub async fn queue(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<QueueView>, ApiError> {
    Ok(Json(queue_view(&state).await?))
}

/// `POST /api/ai/queue/pause` (admins).
pub async fn pause(
    user: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<QueueView>, ApiError> {
    state.ai.set_paused(true).await?;
    tracing::info!(by = %user.user.username, "AI queue paused");
    Ok(Json(queue_view(&state).await?))
}

/// `POST /api/ai/queue/resume` (admins).
pub async fn resume(
    user: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<QueueView>, ApiError> {
    state.ai.set_paused(false).await?;
    tracing::info!(by = %user.user.username, "AI queue resumed");
    Ok(Json(queue_view(&state).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestJobInput {
    /// The feature whose switch it waits for (default `ingest`).
    pub feature: Option<String>,
    pub prompt: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Queued {
    pub id: i64,
}

/// `POST /api/ai/queue/test` `{feature?, prompt?}` (admins): queues a test
/// job (a tiny chat call with the chat model); it runs once AI and its
/// feature are on.
pub async fn test_job(
    _: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<TestJobInput>,
) -> Result<(StatusCode, Json<Queued>), ApiError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let feature = input.feature.unwrap_or_else(|| "ingest".into());
    if !store::FEATURES.contains(&feature.as_str()) {
        return Err(ApiError::bad_request(format!(
            "unknown AI feature {feature:?}"
        )));
    }
    let prompt = input.prompt.unwrap_or_default();
    if prompt.chars().count() > 2000 {
        return Err(ApiError::bad_request(
            "the prompt is longer than 2000 characters",
        ));
    }
    let key = format!(
        "test:{}:{}",
        manualhive_db::now_ms(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let id = state
        .ai
        .enqueue(NewJob {
            kind: TEST_KIND.into(),
            feature,
            dedupe_key: key,
            payload: serde_json::json!({"prompt": prompt}),
            priority: 0,
            max_attempts: 3,
        })
        .await?
        .ok_or_else(|| ApiError::conflict("the test job is already queued"))?;
    Ok((StatusCode::CREATED, Json(Queued { id })))
}

// ------------------------------------------------------------- usage --

#[derive(Debug, Serialize)]
pub struct UsageView {
    /// Every AI call today (UTC).
    pub today: Totals,
    /// Calls made by queued jobs today (what the budget counts).
    pub today_jobs: Totals,
    pub recent: Vec<Usage>,
}

/// Calls listed.
const RECENT_CALLS: usize = 50;

/// `GET /api/ai/usage` (admins).
pub async fn usage(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<UsageView>, ApiError> {
    Ok(Json(
        db(&state, |conn| {
            Ok(UsageView {
                today: store::today(conn, false)?,
                today_jobs: store::today(conn, true)?,
                recent: store::recent_usage(conn, RECENT_CALLS)?,
            })
        })
        .await?,
    ))
}

// ------------------------------------------------- delete all AI data --

/// What an admin types to confirm "Delete all AI data".
pub const DELETE_PHRASE: &str = "DELETE AI DATA";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteAllInput {
    /// Must be [`DELETE_PHRASE`] exactly.
    pub confirm: String,
}

#[derive(Debug, Serialize)]
pub struct DeleteAllView {
    #[serde(flatten)]
    pub deleted: store::Deleted,
    /// AI is still switched on: it starts over in the background.
    pub ai_enabled: bool,
}

/// `POST /api/ai/delete-all` (admins): deletes every piece of AI data
/// ([`crate::ai::Ai::delete_all_data`]): AI text, figures (also figure
/// text an editor reviewed or edited), suggestions, the Ask log, chunks and
/// vectors, the queue, cheat sheet edits of AI-derived lines and the usage
/// ledger (this month's totals are kept per day). `409
/// still_stopping` when AI work did not stop in time: nothing is deleted.
/// Documents, pages, OCR, confirmed cards/tasks/parts (also those accepted
/// from AI), settings and providers stay. The search index drops the AI
/// text at once.
pub async fn delete_all(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<DeleteAllInput>,
) -> Result<Json<DeleteAllView>, ApiError> {
    if input.confirm != DELETE_PHRASE {
        return Err(ApiError::bad_request_code(
            "confirm",
            format!("type {DELETE_PHRASE} to confirm"),
        ));
    }
    let deleted = state
        .ai
        .delete_all_data(state.ai.tuning().wipe_wait)
        .await
        .map_err(|e| match e {
            // A job or answer did not stop in time: nothing was deleted.
            WipeError::StillStopping => {
                ApiError::new(StatusCode::CONFLICT, "still_stopping", e.to_string())
            }
            WipeError::Running => ApiError::conflict(e.to_string()),
            WipeError::Db(db) => ApiError::from(db),
        })?;
    // The delete triggers queued the pages whose AI text went: take it out
    // of the search index now.
    let search = state.search.clone();
    tokio::task::spawn_blocking(move || search.sync())
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let ai_enabled = db(&state, |conn| {
        Ok(outbound::feature_enabled(conn, outbound::AI)?)
    })
    .await?;
    tracing::warn!(
        by = %user.user.username,
        rows = deleted.tables.values().sum::<usize>(),
        "all AI data deleted"
    );
    Ok(Json(DeleteAllView {
        deleted,
        ai_enabled,
    }))
}
