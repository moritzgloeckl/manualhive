//! AI providers, settings, the AI job queue and the AI usage ledger.
//!
//! - [`AiSettings`] (JSON under [`SETTINGS_KEY`]): the model per role
//!   (chat, vision, embedding), the per-feature switches (all off by
//!   default), the daily budget and concurrency of the queue, and whether
//!   the queue is paused. Whether AI may contact anything at all is the
//!   outbound switch `ai` ([`crate::outbound`]), off by default.
//! - `ai_providers`: the servers an admin configured. The API key is
//!   write-only: [`Provider`] only says whether one is set; [`api_key`] is
//!   for the client that sends it.
//! - `ai_jobs`: the persistent queue. A job is unique per `(kind,
//!   dedupe_key)` for good, so finished work is never queued again by the
//!   same key; [`claim`] switches the best runnable job to `running` and
//!   counts its attempt in one immediate transaction, so two workers never
//!   get the same job; [`recover`] puts jobs that were `running` when the
//!   process stopped back in the queue.
//! - `ai_usage`: one row per AI call (feature, model, tokens in/out,
//!   duration, outcome).

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{DbError, NOW_MS, Result, affected, now_ms, settings};

/// Settings key of [`AiSettings`].
pub const SETTINGS_KEY: &str = "ai";

/// The AI features, each with its own switch (all off by default): ingest
/// (summaries, figures), embeddings (hybrid search), Ask, smart import,
/// structured extraction, cheat sheets.
pub const FEATURES: &[&str] = &[
    "ingest",
    "embeddings",
    "ask",
    "smart_import",
    "extraction",
    "cheat_sheets",
];

/// Most providers configured at once.
pub const MAX_PROVIDERS: usize = 20;
/// Longest error text kept on a job or usage row.
const MAX_ERROR: usize = 500;
/// A day in ms (budgets count from midnight UTC).
pub const DAY_MS: i64 = 86_400_000;

/// What a model is used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Chat,
    Vision,
    Embedding,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Chat, Role::Vision, Role::Embedding];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Chat => "chat",
            Role::Vision => "vision",
            Role::Embedding => "embedding",
        }
    }
}

/// The provider and model of one role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleModel {
    pub provider_id: i64,
    pub model: String,
}

/// The models per role (`None`: not configured).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Roles {
    pub chat: Option<RoleModel>,
    pub vision: Option<RoleModel>,
    pub embedding: Option<RoleModel>,
}

impl Roles {
    pub fn get(&self, role: Role) -> Option<&RoleModel> {
        match role {
            Role::Chat => self.chat.as_ref(),
            Role::Vision => self.vision.as_ref(),
            Role::Embedding => self.embedding.as_ref(),
        }
    }

    pub fn set(&mut self, role: Role, v: Option<RoleModel>) {
        match role {
            Role::Chat => self.chat = v,
            Role::Vision => self.vision = v,
            Role::Embedding => self.embedding = v,
        }
    }
}

/// The queue's limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Budget {
    /// Most AI calls per day made by queued jobs (0: no limit).
    pub daily_requests: u64,
    /// Most tokens (in + out) per day used by queued jobs (0: no limit).
    pub daily_tokens: u64,
    /// Jobs running at once (1–4).
    pub concurrency: u32,
    /// Hard cap: most AI calls per calendar month (UTC) for every feature
    /// together, queued or not (Ask, search, tests included; 0: no cap).
    /// Past it every AI call is refused until the month ends.
    pub monthly_requests: u64,
    /// Hard cap: most tokens (in + out) per calendar month (UTC), every
    /// feature together (0: no cap).
    pub monthly_tokens: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            daily_requests: 500,
            daily_tokens: 0,
            concurrency: 1,
            monthly_requests: 0,
            monthly_tokens: 0,
        }
    }
}

/// The hardware tiers of the setup wizard.
pub const TIERS: &[&str] = &["pi", "mini_pc", "gpu"];

/// Most queue jobs at once.
pub const MAX_CONCURRENCY: u32 = 4;

/// Everything about AI an admin sets, except the providers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub roles: Roles,
    /// Per-feature switches ([`FEATURES`]; missing: off).
    pub features: BTreeMap<String, bool>,
    pub budget: Budget,
    /// The queue runs nothing while paused.
    pub paused: bool,
    /// The hardware tier the setup wizard was finished for (`pi`,
    /// `mini_pc` or `gpu`), if any.
    pub tier: Option<String>,
    /// "Ask" shows the best pages without a generated answer (the model is
    /// too slow for interactive answers).
    pub ask_pages_only: bool,
    /// An optional reranker (an OpenAI-compatible `/v1/rerank` model, as
    /// llama.cpp and vLLM serve) that reorders the best hybrid search
    /// results.
    pub reranker: Option<RoleModel>,
    /// When the embedding model was last chosen (ms; set by
    /// [`set_settings`]). Part of the embedding jobs' dedupe keys, so a
    /// model chosen again after another one is embedded again.
    pub embedding_epoch: i64,
    /// Longest side, in pixels, of an image sent to the vision model
    /// (0: [`DEFAULT_VISION_MAX_PX`]).
    pub vision_max_px: u32,
    /// Most Ask answers written per day, counted from midnight UTC
    /// (`None`: [`DEFAULT_ASK_DAILY_CAP`]; 0: no cap). Past it, Ask shows
    /// the best pages only.
    pub ask_daily_cap: Option<u64>,
    /// Ask answers written at once, for everyone together (`None`:
    /// [`DEFAULT_ASK_CONCURRENCY`]).
    pub ask_concurrency: Option<u32>,
    /// Most questions one user may ask per minute (`None`:
    /// [`DEFAULT_ASK_PER_MINUTE`]; 0: no limit). Past it Ask answers 429.
    pub ask_per_minute: Option<u32>,
    /// Days the AI ledgers are kept: the usage ledger (`ai_usage`), the
    /// AI rows of the outbound ledger and the Ask log (`None`:
    /// [`DEFAULT_RETENTION_DAYS`]). At least
    /// [`MIN_RETENTION_DAYS`], so this month's calls stay countable for
    /// the monthly cap.
    pub retention_days: Option<u32>,
}

/// Default of [`AiSettings::ask_daily_cap`].
pub const DEFAULT_ASK_DAILY_CAP: u64 = 200;
/// Highest [`AiSettings::ask_daily_cap`] an admin may set.
pub const MAX_ASK_DAILY_CAP: u64 = 100_000;
/// Default of [`AiSettings::ask_concurrency`].
pub const DEFAULT_ASK_CONCURRENCY: u32 = 2;
/// Highest [`AiSettings::ask_concurrency`] an admin may set.
pub const MAX_ASK_CONCURRENCY: u32 = 8;

/// Default of [`AiSettings::ask_per_minute`].
pub const DEFAULT_ASK_PER_MINUTE: u32 = 6;
/// Highest [`AiSettings::ask_per_minute`] an admin may set.
pub const MAX_ASK_PER_MINUTE: u32 = 120;
/// Default of [`AiSettings::retention_days`].
pub const DEFAULT_RETENTION_DAYS: u32 = 90;
/// The range an admin may choose for [`AiSettings::retention_days`]: at
/// least a month (the monthly cap counts this month's calls).
pub const MIN_RETENTION_DAYS: u32 = 32;
pub const MAX_RETENTION_DAYS: u32 = 3650;

/// Default longest side of an image sent to the vision model.
pub const DEFAULT_VISION_MAX_PX: u32 = 1024;
/// The range an admin may choose for [`AiSettings::vision_max_px`].
pub const VISION_MAX_PX_RANGE: std::ops::RangeInclusive<u32> = 256..=4096;

impl AiSettings {
    pub fn feature_on(&self, feature: &str) -> bool {
        self.features.get(feature).copied().unwrap_or(false)
    }

    /// The longest side of an image sent to the vision model.
    pub fn vision_side(&self) -> u32 {
        if self.vision_max_px == 0 {
            DEFAULT_VISION_MAX_PX
        } else {
            self.vision_max_px
        }
    }

    /// Most Ask answers per day (0: no cap).
    pub fn ask_cap(&self) -> u64 {
        self.ask_daily_cap.unwrap_or(DEFAULT_ASK_DAILY_CAP)
    }

    /// Ask answers written at once.
    pub fn ask_parallel(&self) -> u32 {
        self.ask_concurrency
            .unwrap_or(DEFAULT_ASK_CONCURRENCY)
            .clamp(1, MAX_ASK_CONCURRENCY)
    }

    /// Most questions per user and minute (0: no limit).
    pub fn ask_rate(&self) -> u32 {
        self.ask_per_minute.unwrap_or(DEFAULT_ASK_PER_MINUTE)
    }

    /// Days the AI ledgers are kept.
    pub fn retention(&self) -> u32 {
        self.retention_days
            .unwrap_or(DEFAULT_RETENTION_DAYS)
            .clamp(MIN_RETENTION_DAYS, MAX_RETENTION_DAYS)
    }

    /// Every feature with its switch, in [`FEATURES`] order.
    pub fn all_features(&self) -> Vec<(&'static str, bool)> {
        FEATURES.iter().map(|f| (*f, self.feature_on(f))).collect()
    }
}

pub fn get_settings(conn: &Connection) -> Result<AiSettings> {
    Ok(settings::get(conn, SETTINGS_KEY)?.unwrap_or_default())
}

/// Validates and stores the settings. Choosing another embedding model
/// moves [`AiSettings::embedding_epoch`] on.
pub fn set_settings(conn: &Connection, s: &AiSettings) -> Result<()> {
    for f in s.features.keys() {
        if !FEATURES.contains(&f.as_str()) {
            return Err(DbError::Invalid(format!("unknown AI feature {f:?}")));
        }
    }
    if let Some(t) = &s.tier
        && !TIERS.contains(&t.as_str())
    {
        return Err(DbError::Invalid(format!("unknown hardware tier {t:?}")));
    }
    if s.vision_max_px != 0 && !VISION_MAX_PX_RANGE.contains(&s.vision_max_px) {
        return Err(DbError::Invalid(format!(
            "the image size for the vision model must be between {} and {} pixels",
            VISION_MAX_PX_RANGE.start(),
            VISION_MAX_PX_RANGE.end()
        )));
    }
    if s.ask_daily_cap.is_some_and(|c| c > MAX_ASK_DAILY_CAP) {
        return Err(DbError::Invalid(format!(
            "the daily answer cap must be between 0 and {MAX_ASK_DAILY_CAP}"
        )));
    }
    if s.ask_concurrency
        .is_some_and(|c| !(1..=MAX_ASK_CONCURRENCY).contains(&c))
    {
        return Err(DbError::Invalid(format!(
            "answers at once must be between 1 and {MAX_ASK_CONCURRENCY}"
        )));
    }
    if s.ask_per_minute.is_some_and(|n| n > MAX_ASK_PER_MINUTE) {
        return Err(DbError::Invalid(format!(
            "questions per minute must be between 0 and {MAX_ASK_PER_MINUTE}"
        )));
    }
    if s.retention_days
        .is_some_and(|d| !(MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&d))
    {
        return Err(DbError::Invalid(format!(
            "the AI ledgers must be kept between {MIN_RETENTION_DAYS} and {MAX_RETENTION_DAYS} \
             days"
        )));
    }
    if !(1..=MAX_CONCURRENCY).contains(&s.budget.concurrency) {
        return Err(DbError::Invalid(format!(
            "concurrency must be between 1 and {MAX_CONCURRENCY}"
        )));
    }
    for role in Role::ALL {
        if let Some(r) = s.roles.get(role) {
            if r.model.trim().is_empty() || r.model.len() > 200 {
                return Err(DbError::Invalid(format!(
                    "the {} model name is not valid",
                    role.as_str()
                )));
            }
            if !provider_exists(conn, r.provider_id)? {
                return Err(DbError::Invalid(format!(
                    "the {} provider does not exist",
                    role.as_str()
                )));
            }
        }
    }
    if let Some(r) = &s.reranker
        && (r.model.trim().is_empty()
            || r.model.len() > 200
            || !provider_exists(conn, r.provider_id)?)
    {
        return Err(DbError::Invalid("the reranker is not valid".into()));
    }
    let old = get_settings(conn)?;
    let mut s = s.clone();
    s.embedding_epoch = if old.roles.embedding == s.roles.embedding {
        old.embedding_epoch
    } else {
        crate::now_ms().max(old.embedding_epoch + 1)
    };
    settings::set(conn, SETTINGS_KEY, &s)
}

// ---------------------------------------------------------- providers --

/// The wire protocol of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// `/v1/chat/completions`, `/v1/embeddings`, `/v1/models` (Ollama's
    /// `/v1`, llama.cpp server, LM Studio, vLLM, cloud services).
    Openai,
    /// Ollama's own `/api/chat`, `/api/embed`, `/api/tags`.
    Ollama,
    /// The Anthropic Messages API (no embeddings).
    Anthropic,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Openai => "openai",
            ProviderKind::Ollama => "ollama",
            ProviderKind::Anthropic => "anthropic",
        }
    }

    pub fn parse(s: &str) -> Option<ProviderKind> {
        match s {
            "openai" => Some(ProviderKind::Openai),
            "ollama" => Some(ProviderKind::Ollama),
            "anthropic" => Some(ProviderKind::Anthropic),
            _ => None,
        }
    }
}

/// Per-provider options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderOptions {
    /// Anthropic: `low`, `medium` (default) or `high` (thinking depth).
    pub effort: Option<String>,
    /// Ask the provider to constrain output to a JSON schema (default on);
    /// off: the schema goes into the prompt and the answer is validated.
    pub structured_output: bool,
    /// An admin explicitly allowed sending the API key over plain
    /// `http://` to a host outside the home network. Without it
    /// such a provider is refused when a call is about to be made.
    pub insecure_http_allowed: bool,
}

impl Default for ProviderOptions {
    fn default() -> Self {
        ProviderOptions {
            effort: None,
            structured_output: true,
            insecure_http_allowed: false,
        }
    }
}

/// A configured provider as shown (never with its key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provider {
    pub id: i64,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub options: ProviderOptions,
    /// Whether an API key is stored (it is never shown).
    pub key_set: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

const PROVIDER_COLS: &str =
    "id, name, kind, base_url, options, api_key IS NOT NULL, created_at, updated_at";

fn provider_row(r: &Row<'_>) -> rusqlite::Result<Provider> {
    let kind: String = r.get(2)?;
    let options: String = r.get(4)?;
    Ok(Provider {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: ProviderKind::parse(&kind).unwrap_or(ProviderKind::Openai),
        base_url: r.get(3)?,
        options: serde_json::from_str(&options).unwrap_or_default(),
        key_set: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

/// A new provider (the base URL already checked by the caller).
#[derive(Debug, Clone)]
pub struct NewProvider {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub options: ProviderOptions,
}

fn clean_key(k: Option<&str>) -> Option<String> {
    k.map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(DbError::Invalid("the provider name is not valid".into()));
    }
    Ok(name.to_owned())
}

pub fn create_provider(conn: &Connection, p: &NewProvider) -> Result<Provider> {
    let n: i64 = conn.query_row("SELECT count(*) FROM ai_providers", [], |r| r.get(0))?;
    if n >= MAX_PROVIDERS as i64 {
        return Err(DbError::Invalid(format!(
            "at most {MAX_PROVIDERS} providers can be set up"
        )));
    }
    conn.execute(
        "INSERT INTO ai_providers (name, kind, base_url, api_key, options)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            check_name(&p.name)?,
            p.kind.as_str(),
            p.base_url,
            clean_key(p.api_key.as_deref()),
            serde_json::to_string(&p.options)?,
        ],
    )?;
    provider(conn, conn.last_insert_rowid())
}

/// Changes to a provider (`None` keeps a field).
#[derive(Debug, Clone, Default)]
pub struct ProviderUpdate {
    pub name: Option<String>,
    pub base_url: Option<String>,
    /// `Some(None)` or `Some(Some(""))` removes the key.
    pub api_key: Option<Option<String>>,
    pub options: Option<ProviderOptions>,
}

pub fn update_provider(conn: &Connection, id: i64, u: &ProviderUpdate) -> Result<Provider> {
    let mut p = provider(conn, id)?;
    if let Some(n) = &u.name {
        p.name = check_name(n)?;
    }
    if let Some(b) = &u.base_url {
        p.base_url.clone_from(b);
    }
    if let Some(o) = &u.options {
        p.options = o.clone();
    }
    conn.execute(
        &format!(
            "UPDATE ai_providers SET name = ?2, base_url = ?3, options = ?4, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![id, p.name, p.base_url, serde_json::to_string(&p.options)?],
    )?;
    if let Some(k) = &u.api_key {
        conn.execute(
            "UPDATE ai_providers SET api_key = ?2 WHERE id = ?1",
            params![id, clean_key(k.as_deref())],
        )?;
    }
    provider(conn, id)
}

/// Deletes a provider and the roles that used it.
pub fn delete_provider(conn: &Connection, id: i64) -> Result<()> {
    let mut s = get_settings(conn)?;
    for role in Role::ALL {
        if s.roles.get(role).is_some_and(|r| r.provider_id == id) {
            s.roles.set(role, None);
        }
    }
    if s.reranker.as_ref().is_some_and(|r| r.provider_id == id) {
        s.reranker = None;
    }
    settings::set(conn, SETTINGS_KEY, &s)?;
    affected(
        conn.execute("DELETE FROM ai_providers WHERE id = ?1", [id])?,
        "provider",
    )
}

pub fn provider(conn: &Connection, id: i64) -> Result<Provider> {
    conn.query_row(
        &format!("SELECT {PROVIDER_COLS} FROM ai_providers WHERE id = ?1"),
        [id],
        provider_row,
    )
    .optional()?
    .ok_or(DbError::NotFound("provider"))
}

fn provider_exists(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM ai_providers WHERE id = ?1", [id], |_| Ok(()))
        .optional()?
        .is_some())
}

pub fn providers(conn: &Connection) -> Result<Vec<Provider>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PROVIDER_COLS} FROM ai_providers ORDER BY name COLLATE NOCASE, id"
    ))?;
    let rows = stmt.query_map([], provider_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The provider's API key (for sending it only; never for the API).
pub fn api_key(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT api_key FROM ai_providers WHERE id = ?1",
            [id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .filter(|k| !k.is_empty()))
}

// --------------------------------------------------------------- jobs --

/// A job's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub const ALL: [JobState; 5] = [
        JobState::Queued,
        JobState::Running,
        JobState::Done,
        JobState::Failed,
        JobState::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }

    fn parse(s: &str) -> JobState {
        match s {
            "running" => JobState::Running,
            "done" => JobState::Done,
            "failed" => JobState::Failed,
            "cancelled" => JobState::Cancelled,
            _ => JobState::Queued,
        }
    }
}

/// A queued AI job.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AiJob {
    pub id: i64,
    pub kind: String,
    pub feature: String,
    pub dedupe_key: String,
    pub payload: Value,
    pub priority: i64,
    pub state: JobState,
    /// Attempts so far (counted when a job is claimed).
    pub attempts: i64,
    pub max_attempts: i64,
    pub run_after: i64,
    pub error: Option<String>,
    pub result: Option<Value>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

const JOB_COLS: &str = "id, kind, feature, dedupe_key, payload, priority, state, attempts, \
                        max_attempts, run_after, error, result, created_at, started_at, \
                        finished_at";

fn job_row(r: &Row<'_>) -> rusqlite::Result<AiJob> {
    let payload: String = r.get(4)?;
    let state: String = r.get(6)?;
    let result: Option<String> = r.get(11)?;
    Ok(AiJob {
        id: r.get(0)?,
        kind: r.get(1)?,
        feature: r.get(2)?,
        dedupe_key: r.get(3)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
        priority: r.get(5)?,
        state: JobState::parse(&state),
        attempts: r.get(7)?,
        max_attempts: r.get(8)?,
        run_after: r.get(9)?,
        error: r.get(10)?,
        result: result.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(12)?,
        started_at: r.get(13)?,
        finished_at: r.get(14)?,
    })
}

/// A job to queue.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub kind: String,
    /// One of [`FEATURES`]: the job only runs while that switch is on and is
    /// cancelled when it is switched off.
    pub feature: String,
    /// Identifies the work (e.g. `doc:12:page:3:v1`): a job with the same
    /// kind and key is never queued twice once it is done.
    pub dedupe_key: String,
    pub payload: Value,
    /// Higher runs first.
    pub priority: i64,
    pub max_attempts: i64,
}

/// Queues a job. A job with the same kind and key that is queued, running
/// or done stays as it is (`None`); a failed or cancelled one is queued
/// again with fresh attempts. Returns the id of the queued job.
pub fn enqueue(conn: &Connection, j: &NewJob) -> Result<Option<i64>> {
    if !FEATURES.contains(&j.feature.as_str()) {
        return Err(DbError::Invalid(format!(
            "unknown AI feature {:?}",
            j.feature
        )));
    }
    let id: Option<i64> = conn
        .query_row(
            &format!(
                "INSERT INTO ai_jobs (kind, feature, dedupe_key, payload, priority, max_attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (kind, dedupe_key) DO UPDATE SET
                     feature = excluded.feature, payload = excluded.payload,
                     priority = excluded.priority, max_attempts = excluded.max_attempts,
                     state = 'queued', attempts = 0, run_after = 0, error = NULL,
                     result = NULL, created_at = {NOW_MS}, started_at = NULL,
                     finished_at = NULL
                 WHERE ai_jobs.state IN ('failed', 'cancelled')
                 RETURNING id"
            ),
            params![
                j.kind,
                j.feature,
                j.dedupe_key,
                serde_json::to_string(&j.payload)?,
                j.priority,
                j.max_attempts.clamp(1, 20),
            ],
            |r| r.get(0),
        )
        .optional()?;
    Ok(id)
}

/// [`enqueue`], except that a job that failed for good under the same key
/// stays failed (background planners re-check their work regularly; work
/// that keeps failing must not be retried forever). Cancelled jobs are
/// queued again.
pub fn enqueue_unless_failed(conn: &Connection, j: &NewJob) -> Result<Option<i64>> {
    let failed = conn
        .query_row(
            "SELECT 1 FROM ai_jobs WHERE kind = ?1 AND dedupe_key = ?2 AND state = 'failed'",
            params![j.kind, j.dedupe_key],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if failed {
        return Ok(None);
    }
    enqueue(conn, j)
}

/// The ids under `id_key` in the payloads of the `kind` jobs that are
/// queued or running and whose payload's `model` is `model` (a planner
/// leaves that work to them).
pub fn active_job_ids(
    conn: &Connection,
    kind: &str,
    id_key: &str,
    model: &str,
) -> Result<std::collections::HashSet<i64>> {
    let path = format!("$.{id_key}");
    let mut stmt = conn.prepare(
        "SELECT DISTINCT json_extract(payload, ?2) FROM ai_jobs
         WHERE kind = ?1 AND state IN ('queued', 'running')
           AND json_extract(payload, '$.model') = ?3
           AND json_extract(payload, ?2) IS NOT NULL",
    )?;
    let ids = stmt
        .query_map(params![kind, path, model], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

pub fn job(conn: &Connection, id: i64) -> Result<AiJob> {
    conn.query_row(
        &format!("SELECT {JOB_COLS} FROM ai_jobs WHERE id = ?1"),
        [id],
        job_row,
    )
    .optional()?
    .ok_or(DbError::NotFound("AI job"))
}

/// Claims the best runnable job (highest priority, then oldest) of one of
/// `features`: switches it to `running` and counts its attempt, in one
/// immediate transaction (two workers never get the same job).
pub fn claim(conn: &mut Connection, features: &[&str], now: i64) -> Result<Option<AiJob>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let job = claim_in(&tx, features, now)?;
    tx.commit()?;
    Ok(job)
}

/// [`claim`] inside the caller's (immediate) transaction, so whatever the
/// caller checked in it (switches, pause, budget) still holds when the job
/// is claimed.
pub fn claim_in(tx: &Connection, features: &[&str], now: i64) -> Result<Option<AiJob>> {
    if features.is_empty() {
        return Ok(None);
    }
    let list = serde_json::to_string(features)?;
    Ok(tx
        .query_row(
            &format!(
                "UPDATE ai_jobs SET state = 'running', attempts = attempts + 1, started_at = ?2,
                     error = NULL
                 WHERE id = (SELECT id FROM ai_jobs
                             WHERE state = 'queued' AND run_after <= ?2
                               AND feature IN (SELECT value FROM json_each(?1))
                             ORDER BY priority DESC, id LIMIT 1)
                 RETURNING {JOB_COLS}"
            ),
            params![list, now],
            job_row,
        )
        .optional()?)
}

/// Finishes a running job with its result. `false`: it was not running
/// any more (cancelled meanwhile); nothing changed.
pub fn complete(conn: &Connection, id: i64, result: &Value) -> Result<bool> {
    Ok(conn.execute(
        &format!(
            "UPDATE ai_jobs SET state = 'done', result = ?2, error = NULL, finished_at = {NOW_MS}
             WHERE id = ?1 AND state = 'running'"
        ),
        params![id, serde_json::to_string(result)?],
    )? == 1)
}

/// What became of a job after a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailOutcome {
    /// Queued again, runs no earlier than this time (ms).
    Retry(i64),
    /// Failed for good.
    Failed,
    /// It was not running any more (cancelled meanwhile).
    Gone,
}

/// Records a failed attempt: queued again at `retry_at` while attempts are
/// left (and `retry_at` is given), else `failed`.
pub fn fail(conn: &Connection, id: i64, error: &str, retry_at: Option<i64>) -> Result<FailOutcome> {
    let error: String = error.chars().take(MAX_ERROR).collect();
    let Some((attempts, max)) = conn
        .query_row(
            "SELECT attempts, max_attempts FROM ai_jobs WHERE id = ?1 AND state = 'running'",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
    else {
        return Ok(FailOutcome::Gone);
    };
    match retry_at.filter(|_| attempts < max) {
        Some(at) => {
            conn.execute(
                "UPDATE ai_jobs SET state = 'queued', run_after = ?2, error = ?3
                 WHERE id = ?1 AND state = 'running'",
                params![id, at, error],
            )?;
            Ok(FailOutcome::Retry(at))
        }
        None => {
            conn.execute(
                &format!(
                    "UPDATE ai_jobs SET state = 'failed', error = ?2, finished_at = {NOW_MS}
                     WHERE id = ?1 AND state = 'running'"
                ),
                params![id, error],
            )?;
            Ok(FailOutcome::Failed)
        }
    }
}

/// Puts a running job back in the queue without charging the attempt (it
/// was stopped from outside: AI switched off, server shutting down).
pub fn release(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE ai_jobs SET state = 'queued', attempts = max(attempts - 1, 0)
         WHERE id = ?1 AND state = 'running'",
        [id],
    )? == 1)
}

/// Cancels the queued and running jobs of `features` (their switch went
/// off). Returns how many.
pub fn cancel_features(conn: &Connection, features: &[&str]) -> Result<usize> {
    if features.is_empty() {
        return Ok(0);
    }
    Ok(conn.execute(
        &format!(
            "UPDATE ai_jobs SET state = 'cancelled', finished_at = {NOW_MS},
                 error = 'the feature was switched off'
             WHERE state IN ('queued', 'running')
               AND feature IN (SELECT value FROM json_each(?1))"
        ),
        [serde_json::to_string(features)?],
    )?)
}

/// After a restart: jobs still `running` were interrupted. They go back to
/// the queue (the attempt stays counted) or, with no attempts left, fail.
pub fn recover(conn: &Connection) -> Result<usize> {
    let failed = conn.execute(
        &format!(
            "UPDATE ai_jobs SET state = 'failed', finished_at = {NOW_MS},
                 error = 'interrupted by a restart too often'
             WHERE state = 'running' AND attempts >= max_attempts"
        ),
        [],
    )?;
    let queued = conn.execute(
        "UPDATE ai_jobs SET state = 'queued', error = 'interrupted by a restart'
         WHERE state = 'running'",
        [],
    )?;
    Ok(failed + queued)
}

/// Job counts by state, overall and per feature.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub queued: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
    pub cancelled: i64,
}

impl Counts {
    fn add(&mut self, state: JobState, n: i64) {
        match state {
            JobState::Queued => self.queued += n,
            JobState::Running => self.running += n,
            JobState::Done => self.done += n,
            JobState::Failed => self.failed += n,
            JobState::Cancelled => self.cancelled += n,
        }
    }
}

/// `(total, per feature)`.
pub fn counts(conn: &Connection) -> Result<(Counts, BTreeMap<String, Counts>)> {
    let mut stmt =
        conn.prepare("SELECT feature, state, count(*) FROM ai_jobs GROUP BY feature, state")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut total = Counts::default();
    let mut per: BTreeMap<String, Counts> = BTreeMap::new();
    for row in rows {
        let (feature, state, n) = row?;
        let state = JobState::parse(&state);
        total.add(state, n);
        per.entry(feature).or_default().add(state, n);
    }
    Ok((total, per))
}

/// The newest jobs (by id).
pub fn recent_jobs(conn: &Connection, limit: usize) -> Result<Vec<AiJob>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {JOB_COLS} FROM ai_jobs ORDER BY id DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], job_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// When the next queued job of `features` may run (ms), if any.
pub fn next_run_after(conn: &Connection, features: &[&str]) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT min(run_after) FROM ai_jobs
         WHERE state = 'queued' AND feature IN (SELECT value FROM json_each(?1))",
        [serde_json::to_string(features)?],
        |r| r.get(0),
    )?)
}

// -------------------------------------------------------------- usage --

/// How an AI call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Error,
    Refused,
    Truncated,
    InvalidOutput,
    Cancelled,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Error => "error",
            Outcome::Refused => "refused",
            Outcome::Truncated => "truncated",
            Outcome::InvalidOutput => "invalid_output",
            Outcome::Cancelled => "cancelled",
        }
    }

    fn parse(s: &str) -> Outcome {
        match s {
            "ok" => Outcome::Ok,
            "refused" => Outcome::Refused,
            "truncated" => Outcome::Truncated,
            "invalid_output" => Outcome::InvalidOutput,
            "cancelled" => Outcome::Cancelled,
            _ => Outcome::Error,
        }
    }
}

/// One AI call to record.
#[derive(Debug, Clone)]
pub struct NewUsage {
    pub feature: String,
    /// `chat`, `vision`, `embed` or `models`.
    pub operation: &'static str,
    pub provider_id: Option<i64>,
    pub provider_kind: ProviderKind,
    pub host: String,
    pub model: String,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub duration_ms: i64,
    pub outcome: Outcome,
    /// Already scrubbed of secrets.
    pub error: Option<String>,
    pub job_id: Option<i64>,
    pub user_id: Option<i64>,
}

/// A recorded AI call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub id: i64,
    pub at: i64,
    pub feature: String,
    pub operation: String,
    pub provider_id: Option<i64>,
    pub provider_kind: String,
    pub host: String,
    pub model: String,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub duration_ms: i64,
    pub outcome: Outcome,
    pub error: Option<String>,
    pub job_id: Option<i64>,
}

pub fn record_usage(conn: &Connection, u: &NewUsage) -> Result<i64> {
    let error = u
        .error
        .as_deref()
        .map(|e| e.chars().take(MAX_ERROR).collect::<String>());
    conn.execute(
        "INSERT INTO ai_usage (feature, operation, provider_id, provider_kind, host, model,
             tokens_in, tokens_out, duration_ms, outcome, error, job_id, user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            u.feature,
            u.operation,
            u.provider_id,
            u.provider_kind.as_str(),
            u.host,
            u.model,
            u.tokens_in.max(0),
            u.tokens_out.max(0),
            u.duration_ms.max(0),
            u.outcome.as_str(),
            error,
            u.job_id,
            u.user_id,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The newest calls.
pub fn recent_usage(conn: &Connection, limit: usize) -> Result<Vec<Usage>> {
    let mut stmt = conn.prepare(
        "SELECT id, at, feature, operation, provider_id, provider_kind, host, model, tokens_in,
                tokens_out, duration_ms, outcome, error, job_id
         FROM ai_usage ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
        let outcome: String = r.get(11)?;
        Ok(Usage {
            id: r.get(0)?,
            at: r.get(1)?,
            feature: r.get(2)?,
            operation: r.get(3)?,
            provider_id: r.get(4)?,
            provider_kind: r.get(5)?,
            host: r.get(6)?,
            model: r.get(7)?,
            tokens_in: r.get(8)?,
            tokens_out: r.get(9)?,
            duration_ms: r.get(10)?,
            outcome: Outcome::parse(&outcome),
            error: r.get(12)?,
            job_id: r.get(13)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Calls and tokens over a period.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// Calls (model listings not counted).
    pub requests: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
}

impl Totals {
    pub fn tokens(&self) -> i64 {
        self.tokens_in + self.tokens_out
    }
}

/// Midnight UTC of the day `now` (ms) falls in.
pub fn day_start(now: i64) -> i64 {
    now - now.rem_euclid(DAY_MS)
}

/// Totals since `since` (ms); `jobs_only`: only calls made by queued jobs
/// (what the daily budget counts).
///
/// Includes the totals "Delete all AI data" kept (`ai_usage_carry`, one row
/// per UTC day counted from its midnight, so `since` should be a midnight).
pub fn totals_since(conn: &Connection, since: i64, jobs_only: bool) -> Result<Totals> {
    Ok(conn.query_row(
        "SELECT coalesce(sum(n), 0), coalesce(sum(i), 0), coalesce(sum(o), 0) FROM (
             SELECT count(*) AS n, sum(tokens_in) AS i, sum(tokens_out) AS o
             FROM ai_usage
             WHERE at >= ?1 AND operation <> 'models' AND (?2 = 0 OR job_id IS NOT NULL)
             UNION ALL
             SELECT sum(requests), sum(tokens_in), sum(tokens_out)
             FROM ai_usage_carry
             WHERE day >= ?1 AND (?2 = 0 OR queued = 1)
         )",
        params![since, jobs_only],
        |r| {
            Ok(Totals {
                requests: r.get(0)?,
                tokens_in: r.get(1)?,
                tokens_out: r.get(2)?,
            })
        },
    )?)
}

/// Today's (UTC) totals.
pub fn today(conn: &Connection, jobs_only: bool) -> Result<Totals> {
    totals_since(conn, day_start(now_ms()), jobs_only)
}

/// Midnight UTC of the first day of the month `now` (ms) falls in.
pub fn month_start(now: i64) -> i64 {
    let days = now.div_euclid(DAY_MS);
    let (y, m, _) = manualhive_core::intervals::civil_from_days(days);
    manualhive_core::intervals::days_from_civil(y, m, 1) * DAY_MS
}

/// This calendar month's (UTC) totals of every AI call (what the monthly
/// hard cap counts).
pub fn this_month(conn: &Connection) -> Result<Totals> {
    totals_since(conn, month_start(now_ms()), false)
}

/// Whether the monthly hard cap of `b` is reached by `month`.
pub fn monthly_cap_reached(b: &Budget, month: &Totals) -> bool {
    let over = |cap: u64, used: i64| cap > 0 && used >= i64::try_from(cap).unwrap_or(i64::MAX);
    over(b.monthly_requests, month.requests) || over(b.monthly_tokens, month.tokens())
}

// ---------------------------------------------------------- retention --

/// Rows removed by [`prune_ledgers`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Pruned {
    pub usage: usize,
    pub outbound: usize,
    pub answers: usize,
}

/// Deletes AI ledger rows older than `days` days before `now` (ms): AI
/// calls (`ai_usage`), the AI rows of the outbound ledger and logged Ask
/// questions (retention).
pub fn prune_ledgers(conn: &Connection, days: u32, now: i64) -> Result<Pruned> {
    let cutoff = now - i64::from(days) * DAY_MS;
    Ok(Pruned {
        usage: conn.execute("DELETE FROM ai_usage WHERE at < ?1", [cutoff])?
            + conn.execute("DELETE FROM ai_usage_carry WHERE day < ?1", [cutoff])?,
        outbound: conn.execute(
            "DELETE FROM outbound_requests WHERE feature = ?1 AND started_at < ?2",
            params![crate::outbound::AI, cutoff],
        )?,
        answers: conn.execute("DELETE FROM ai_answers WHERE at < ?1", [cutoff])?,
    })
}

// ------------------------------------------------- delete all AI data --

/// Every table that holds AI data, in the order [`delete_all_data`]
/// empties them (children first). A test checks this list against the
/// schema: every table whose name starts with `ai_` must be here or in
/// [`AI_CONFIG_TABLES`].
pub const AI_DATA_TABLES: &[&str] = &[
    // Hybrid search: vectors and the chunks they embed.
    "ai_vectors",
    "ai_chunks",
    // AI ingest: page summaries/keywords/questions, outlines,
    // skipped pages.
    "ai_page_texts",
    "ai_document_texts",
    "ai_page_skips",
    // Figures.
    "ai_figures",
    "ai_figure_scans",
    // Ask's log.
    "ai_answers",
    // Smart import and extraction suggestions.
    "ai_import_suggestions",
    "ai_extractions",
    // Cheat sheet key functions.
    "ai_cheat_functions",
    // The queue and the usage ledger.
    "ai_jobs",
    "ai_usage",
];

/// AI tables that [`delete_all_data`] keeps: configuration (providers) and
/// this month's usage totals (numbers per day only, so the monthly cap,
/// today's budget and today's Ask answer cap do not start over).
pub const AI_CONFIG_TABLES: &[&str] = &["ai_providers", "ai_usage_carry"];

/// What [`delete_all_data`] removed: rows per table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Deleted {
    pub tables: BTreeMap<String, usize>,
    /// AI rows of the outbound ledger.
    pub outbound: usize,
    /// Cheat sheet edits and approvals of AI-derived lines (figure
    /// legends and AI key functions).
    pub cheat_sheet_edits: usize,
    /// This month's AI calls folded into per-day totals (`ai_usage_carry`)
    /// before the usage ledger was emptied.
    pub usage_kept: usize,
    /// Days of this month whose count of answers written (the Ask daily
    /// cap) was kept in `ai_usage_carry` before the Ask log was emptied.
    pub answers_kept: usize,
}

/// Deletes every piece of AI data ("Delete all AI data"): AI text,
/// figures, suggestions, the Ask log, chunks and vectors, the queue, the
/// usage ledger, the AI rows of the outbound ledger and cheat sheet edits
/// of AI-derived lines. Documents, pages, OCR, settings, providers and
/// everything a user confirmed (cards, tasks and parts, also those
/// accepted from AI suggestions) stay. The search index is brought up to
/// date by the delete triggers of the AI text tables (`search_queue`).
/// Run it in a transaction.
pub fn delete_all_data(conn: &Connection) -> Result<Deleted> {
    delete_all_data_at(conn, now_ms())
}

/// [`delete_all_data`] at `now` (ms): this month's calls (from
/// [`month_start`] of `now`) are first folded into `ai_usage_carry`, so
/// the monthly hard cap and today's budget count them still.
pub fn delete_all_data_at(conn: &Connection, now: i64) -> Result<Deleted> {
    let usage_kept = conn.execute(
        "INSERT INTO ai_usage_carry (day, queued, requests, tokens_in, tokens_out)
         SELECT at - (at % ?2), job_id IS NOT NULL, count(*), sum(tokens_in), sum(tokens_out)
         FROM ai_usage
         WHERE at >= ?1 AND operation <> 'models'
         GROUP BY 1, 2
         ON CONFLICT (day, queued) DO UPDATE SET
             requests = requests + excluded.requests,
             tokens_in = tokens_in + excluded.tokens_in,
             tokens_out = tokens_out + excluded.tokens_out",
        params![month_start(now), DAY_MS],
    )?;
    // Today's Ask answer cap counts the answers a model was asked to
    // write: keep this month's per day.
    let answers_kept = conn.execute(
        &format!(
            "INSERT INTO ai_usage_carry (day, queued, answers)
             SELECT at - (at % ?2), 0, count(*)
             FROM ai_answers
             WHERE at >= ?1 AND ({})
             GROUP BY 1
             ON CONFLICT (day, queued) DO UPDATE SET
                 answers = answers + excluded.answers",
            crate::ai_answers::WRITTEN_SQL
        ),
        params![month_start(now), DAY_MS],
    )?;
    let mut out = Deleted {
        usage_kept,
        answers_kept,
        ..Default::default()
    };
    for t in AI_DATA_TABLES {
        let n = conn.execute(&format!("DELETE FROM {t}"), [])?;
        out.tables.insert((*t).to_owned(), n);
    }
    out.outbound = conn.execute(
        "DELETE FROM outbound_requests WHERE feature = ?1",
        [crate::outbound::AI],
    )?;
    out.cheat_sheet_edits = conn.execute(
        "DELETE FROM cheat_sheet_edits WHERE line_key LIKE 'fig:%' OR line_key LIKE 'fn:%'",
        [],
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job(kind: &str, key: &str, feature: &str, priority: i64) -> NewJob {
        NewJob {
            kind: kind.into(),
            feature: feature.into(),
            dedupe_key: key.into(),
            payload: json!({"k": key}),
            priority,
            max_attempts: 2,
        }
    }

    #[test]
    fn providers_and_settings() {
        let conn = crate::open_in_memory().unwrap();
        let p = create_provider(
            &conn,
            &NewProvider {
                name: "Local".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://ollama.lan:11434".into(),
                api_key: Some("  ".into()),
                options: ProviderOptions::default(),
            },
        )
        .unwrap();
        assert!(!p.key_set);
        let p = update_provider(
            &conn,
            p.id,
            &ProviderUpdate {
                api_key: Some(Some("sk-1".into())),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(p.key_set);
        assert_eq!(api_key(&conn, p.id).unwrap().as_deref(), Some("sk-1"));
        assert!(!serde_json::to_string(&p).unwrap().contains("sk-1"));

        let mut s = get_settings(&conn).unwrap();
        assert!(!s.feature_on("ingest"));
        s.roles.chat = Some(RoleModel {
            provider_id: p.id,
            model: "llama3".into(),
        });
        s.features.insert("ingest".into(), true);
        set_settings(&conn, &s).unwrap();
        assert!(get_settings(&conn).unwrap().feature_on("ingest"));
        s.features.insert("nope".into(), true);
        assert!(set_settings(&conn, &s).is_err());
        s.features.remove("nope");
        s.roles.vision = Some(RoleModel {
            provider_id: 999,
            model: "x".into(),
        });
        assert!(set_settings(&conn, &s).is_err());

        delete_provider(&conn, p.id).unwrap();
        assert_eq!(get_settings(&conn).unwrap().roles.chat, None);
        assert!(provider(&conn, p.id).is_err());
    }

    #[test]
    fn queue_claims_once_in_priority_order() {
        let mut conn = crate::open_in_memory().unwrap();
        let a = enqueue(&conn, &job("t", "a", "ingest", 0))
            .unwrap()
            .unwrap();
        let b = enqueue(&conn, &job("t", "b", "ingest", 5))
            .unwrap()
            .unwrap();
        let c = enqueue(&conn, &job("t", "c", "ask", 9)).unwrap().unwrap();
        assert_eq!(enqueue(&conn, &job("t", "a", "ingest", 0)).unwrap(), None);
        assert!(enqueue(&conn, &job("t", "z", "bogus", 0)).is_err());

        let now = now_ms();
        // Only enabled features are claimed.
        let first = claim(&mut conn, &["ingest"], now).unwrap().unwrap();
        assert_eq!((first.id, first.attempts), (b, 1));
        let second = claim(&mut conn, &["ingest"], now).unwrap().unwrap();
        assert_eq!(second.id, a);
        assert!(claim(&mut conn, &["ingest"], now).unwrap().is_none());
        assert!(complete(&conn, a, &json!({"ok": 1})).unwrap());
        assert!(!complete(&conn, a, &json!({})).unwrap());
        // Done work is never queued again by its key.
        assert_eq!(enqueue(&conn, &job("t", "a", "ingest", 0)).unwrap(), None);

        // Retry, then failure once attempts are used up.
        assert_eq!(
            fail(&conn, b, "boom", Some(now + 10)).unwrap(),
            FailOutcome::Retry(now + 10)
        );
        assert!(claim(&mut conn, &["ingest"], now).unwrap().is_none());
        let again = claim(&mut conn, &["ingest"], now + 10).unwrap().unwrap();
        assert_eq!((again.id, again.attempts), (b, 2));
        assert_eq!(
            fail(&conn, b, "boom", Some(now + 20)).unwrap(),
            FailOutcome::Failed
        );
        // A failed job can be queued again explicitly.
        assert_eq!(
            enqueue(&conn, &job("t", "b", "ingest", 0)).unwrap(),
            Some(b)
        );

        // Cancel by feature; recover running jobs.
        let run = claim(&mut conn, &["ask"], now).unwrap().unwrap();
        assert_eq!(run.id, c);
        assert_eq!(cancel_features(&conn, &["ingest"]).unwrap(), 1);
        assert_eq!(recover(&conn).unwrap(), 1);
        assert_eq!(super::job(&conn, c).unwrap().state, JobState::Queued);
        let (total, per) = counts(&conn).unwrap();
        assert_eq!(
            (total.queued, total.done, total.cancelled),
            (1, 1, 1),
            "{total:?}"
        );
        assert_eq!(per["ask"].queued, 1);
    }

    #[test]
    fn usage_totals() {
        let conn = crate::open_in_memory().unwrap();
        for (job, tin) in [(None, 10), (Some(1), 5)] {
            if job.is_some() {
                enqueue(&conn, &super::tests::job("t", "x", "ingest", 0)).unwrap();
            }
            record_usage(
                &conn,
                &NewUsage {
                    feature: "ingest".into(),
                    operation: "chat",
                    provider_id: None,
                    provider_kind: ProviderKind::Openai,
                    host: "h".into(),
                    model: "m".into(),
                    tokens_in: tin,
                    tokens_out: 1,
                    duration_ms: 3,
                    outcome: Outcome::Ok,
                    error: None,
                    job_id: job,
                    user_id: None,
                },
            )
            .unwrap();
        }
        assert_eq!(today(&conn, false).unwrap().requests, 2);
        let jobs = today(&conn, true).unwrap();
        assert_eq!((jobs.requests, jobs.tokens()), (1, 6));
        assert_eq!(recent_usage(&conn, 10).unwrap().len(), 2);
        assert_eq!(day_start(DAY_MS + 5), DAY_MS);
    }

    #[test]
    fn months_start_at_midnight_utc_on_the_first() {
        // 2026-12-13T10:00:00Z → 2026-12-01T00:00:00Z.
        assert_eq!(month_start(1_797_156_000_000), 1_796_083_200_000);
        assert_eq!(month_start(1_796_083_200_000), 1_796_083_200_000);
        // 2024-02-29T23:59:59.999Z → 2024-02-01.
        assert_eq!(month_start(1_709_251_199_999), 1_706_745_600_000);
        let b = Budget {
            monthly_requests: 2,
            monthly_tokens: 0,
            ..Budget::default()
        };
        let t = |requests| Totals {
            requests,
            tokens_in: 1_000_000,
            tokens_out: 0,
        };
        assert!(!monthly_cap_reached(&b, &t(1)));
        assert!(monthly_cap_reached(&b, &t(2)));
        assert!(!monthly_cap_reached(&Budget::default(), &t(1_000)));
    }

    /// Every `ai_` table is either AI data (emptied by "Delete all AI
    /// data") or configuration: a new AI table must be added to one list.
    #[test]
    fn every_ai_table_is_listed() {
        let conn = crate::open_in_memory().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'ai\\_%' \
                 ESCAPE '\\' ORDER BY name",
            )
            .unwrap();
        let tables: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(tables.len() >= 14, "{tables:?}");
        for t in &tables {
            assert!(
                AI_DATA_TABLES.contains(&t.as_str()) || AI_CONFIG_TABLES.contains(&t.as_str()),
                "the AI table {t} is in neither AI_DATA_TABLES nor AI_CONFIG_TABLES"
            );
        }
        for t in AI_DATA_TABLES.iter().chain(AI_CONFIG_TABLES) {
            assert!(
                tables.contains(&(*t).to_owned()),
                "{t} is not in the schema"
            );
        }
        // Nothing to delete is not an error.
        let d = delete_all_data(&conn).unwrap();
        assert_eq!(d.tables.len(), AI_DATA_TABLES.len());
    }

    /// "Delete all AI data" keeps this month's totals (per day, numbers
    /// only), so neither the monthly cap nor today's budget starts over;
    /// last month's calls are not carried.
    #[test]
    fn delete_all_keeps_this_months_usage_totals() {
        let conn = crate::open_in_memory().unwrap();
        // 1 Feb 2027 is day 20_850 since the epoch.
        let month = 20_850 * DAY_MS;
        let now = month + 9 * DAY_MS + 3_600_000;
        let job = enqueue(&conn, &job("k", "a", "ingest", 0))
            .unwrap()
            .unwrap();
        let usage = |at: i64, job: Option<i64>, op: &str, tin: i64, tout: i64| {
            conn.execute(
                "INSERT INTO ai_usage (at, feature, operation, provider_kind, host, model,
                     tokens_in, tokens_out, outcome, job_id, error)
                 VALUES (?1, 'ask', ?2, 'openai', 'h', 'm', ?3, ?4, 'ok', ?5, 'secret detail')",
                params![at, op, tin, tout, job],
            )
            .unwrap();
        };
        usage(month - 1, None, "chat", 1000, 1000); // last month
        usage(month + 2 * DAY_MS, None, "chat", 10, 5);
        usage(now - 1000, Some(job), "chat", 7, 3);
        usage(now - 500, Some(job), "embed", 4, 0);
        usage(now - 100, None, "chat", 2, 1);
        usage(now - 50, None, "models", 0, 0);
        let today = day_start(now);
        let before_month = totals_since(&conn, month, false).unwrap();
        let before_today = totals_since(&conn, today, true).unwrap();
        assert_eq!(before_month.requests, 4);
        assert_eq!(before_today.requests, 2);

        let d = delete_all_data_at(&conn, now).unwrap();
        assert_eq!(d.usage_kept, 3, "{d:?}"); // two days, two kinds today
        let n: i64 = conn
            .query_row("SELECT count(*) FROM ai_usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(totals_since(&conn, month, false).unwrap(), before_month);
        assert_eq!(totals_since(&conn, today, true).unwrap(), before_today);
        assert_eq!(totals_since(&conn, today, false).unwrap().tokens(), 17);
        // A second delete adds nothing twice; new calls add to the totals.
        delete_all_data_at(&conn, now).unwrap();
        assert_eq!(totals_since(&conn, month, false).unwrap(), before_month);
        usage(now - 10, None, "chat", 1, 1);
        delete_all_data_at(&conn, now).unwrap();
        assert_eq!(
            totals_since(&conn, month, false).unwrap().requests,
            before_month.requests + 1
        );
        // Retention prunes the kept totals like the ledger.
        let p = prune_ledgers(&conn, 32, now + 40 * DAY_MS).unwrap();
        assert_eq!(p.usage, 3);
        assert_eq!(totals_since(&conn, 0, false).unwrap(), Totals::default());
    }

    #[test]
    fn ledgers_are_pruned_by_age() {
        let conn = crate::open_in_memory().unwrap();
        let now = 100 * DAY_MS;
        for at in [now - 40 * DAY_MS, now - 10 * DAY_MS] {
            conn.execute(
                "INSERT INTO ai_usage (at, feature, operation, provider_kind, host, model, outcome)
                 VALUES (?1, 'ask', 'chat', 'openai', 'h', 'm', 'ok')",
                [at],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO outbound_requests (feature, host, started_at) VALUES ('ai', 'h', ?1)",
                [at],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ai_answers (at, question, scope_kind) VALUES (?1, 'q', 'everything')",
                [at],
            )
            .unwrap();
        }
        // Other features' ledger rows are not the AI's to prune.
        conn.execute(
            "INSERT INTO outbound_requests (feature, host, started_at) VALUES ('finder', 'h', 0)",
            [],
        )
        .unwrap();
        let p = prune_ledgers(&conn, 32, now).unwrap();
        assert_eq!(
            p,
            Pruned {
                usage: 1,
                outbound: 1,
                answers: 1
            }
        );
        let left: i64 = conn
            .query_row("SELECT count(*) FROM outbound_requests", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 2);
    }
}
