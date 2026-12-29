//! The shared transport of every provider call: the URL from the admin's
//! base address, the key in headers only, [`fetch::call`] (vetted and
//! pinned address, only the configured origin may be on the home network,
//! no redirect ever followed, total timeout, outbound ledger under `ai`),
//! retries with backoff for rate limits, overload, server and network
//! errors (before any answer was read), cancellation at every wait, error
//! messages scrubbed of the key, and one `ai_usage` row per call with its
//! tokens, duration and outcome.
//!
//! Model output is checked before it is handed out: the stop reason first
//! (a refusal or a cut-off answer is an error), then, for JSON calls, the
//! value is extracted and validated against the schema.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use manualhive_db::ai::{self as store, NewUsage, Provider, ProviderKind};
use manualhive_db::{now_ms, outbound};
use reqwest::Url;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::Ai;
use super::protocol::{HttpReq, Protocol, StreamFormat, StreamState, protocol};
use super::schema;
use super::types::{
    AiError, ChatRequest, ChatResponse, Embeddings, Image, JsonSchema, Message, Stop, Usage,
};
use crate::fetch::{self, Answered, Call, FetchError, Ledger, Policy};

/// Largest answer read (bytes).
pub const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// Largest error answer read (bytes).
const MAX_ERROR_BYTES: usize = 64 * 1024;
/// Largest image sent (bytes, before base64).
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Most images in one request.
pub const MAX_IMAGES: usize = 8;
/// Most texts embedded in one request.
pub const MAX_EMBED_INPUTS: usize = 256;
/// Most bytes of prompt text (system prompt and messages, images not
/// counted) in one chat request: a safety net under the features' own,
/// smaller limits.
pub const MAX_PROMPT_BYTES: usize = 512 * 1024;
/// Most bytes of all texts of one embedding request.
pub const MAX_EMBED_BYTES: usize = 2 * 1024 * 1024;
/// Most tokens one chat request may ask for.
pub const MAX_OUTPUT_TOKENS: u32 = 16_384;
/// Image types every provider accepts.
pub const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif"];

/// Who is calling and for what: the feature (ledger, switch), the job or
/// user, and the token that cancels the call.
#[derive(Debug, Clone)]
pub struct Scope {
    /// One of [`manualhive_db::ai::FEATURES`], or `test` (connection test).
    pub feature: String,
    pub job_id: Option<i64>,
    pub user_id: Option<i64>,
    pub cancel: CancellationToken,
}

impl Scope {
    pub fn new(feature: &str) -> Self {
        Scope {
            feature: feature.to_owned(),
            job_id: None,
            user_id: None,
            cancel: CancellationToken::new(),
        }
    }
}

/// A provider and model ready to call (see [`Ai::client`]). Created per
/// use; holds no connection.
pub struct Client {
    pub(super) ai: Ai,
    pub provider: Provider,
    pub(super) key: Option<String>,
    pub(super) base: Url,
    pub model: String,
    pub(super) scope: Scope,
    /// Retries of one call instead of [`super::Tuning::retries`] (the
    /// probe retries itself, so waiting is not timed).
    pub(super) retries: Option<u32>,
    /// A shorter total timeout per call than the tuning's (search-time
    /// calls: search never waits long for AI).
    pub(super) timeout: Option<Duration>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("provider", &self.provider.name)
            .field("base", &self.base.as_str())
            .field("model", &self.model)
            .field("key", &self.key.as_ref().map(|_| "…"))
            .finish()
    }
}

/// The base URL of an admin-entered address: no trailing slash, and for
/// OpenAI-compatible servers without a trailing `/v1` (paths add it).
pub fn base_url(kind: ProviderKind, raw: &str) -> Result<Url, AiError> {
    let mut s = raw.trim().trim_end_matches('/').to_owned();
    if kind == ProviderKind::Openai && s.ends_with("/v1") {
        s.truncate(s.len() - 3);
    }
    let url = Url::parse(&s)
        .map_err(|_| AiError::NotConfigured("the provider address is not valid".into()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(AiError::NotConfigured(
            "the provider address is not valid".into(),
        ));
    }
    Ok(url)
}

fn fetch_error(e: FetchError) -> AiError {
    match e {
        FetchError::Timeout => AiError::Timeout,
        FetchError::Dns(m) | FetchError::Upstream(m) => AiError::Network(m),
        FetchError::Blocked(m) | FetchError::InvalidUrl(m) => AiError::Invalid(m),
        FetchError::TooLarge(_) => AiError::InvalidOutput("the answer is too large".into()),
        other => AiError::Network(other.to_string()),
    }
}

fn stream_error(e: &reqwest::Error) -> AiError {
    if e.is_timeout() {
        AiError::Timeout
    } else {
        AiError::Network(format!("the answer broke off: {}", fetch::describe(e)))
    }
}

/// The value of a `Retry-After` header in whole seconds.
fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

/// A stopped answer becomes an error; a JSON answer is extracted and
/// validated.
fn finish(mut r: ChatResponse, schema: Option<&JsonSchema>) -> Result<ChatResponse, AiError> {
    match &r.stop {
        Stop::Refusal { category } => {
            return Err(AiError::Refused {
                category: category.clone(),
            });
        }
        Stop::MaxTokens => return Err(AiError::Truncated),
        Stop::End | Stop::Other(_) => {}
    }
    if let Some(s) = schema {
        let v = schema::extract(&r.text).map_err(AiError::InvalidOutput)?;
        schema::validate(&s.schema, &v).map_err(AiError::InvalidOutput)?;
        r.json = Some(v);
    }
    Ok(r)
}

/// A provider and model that rejected a JSON schema: provider id, its
/// `updated_at` and the model.
pub(super) type SchemaKey = (i64, i64, String);

/// Words of an error answer that show the provider rejected the schema
/// or the output format parameter (not the model, the key or the prompt).
/// Each is specific enough on its own; bare "json" or "format" are not (a
/// generic "invalid JSON body" says nothing about the schema).
const SCHEMA_ERROR_HINTS: &[&str] = &[
    "schema",
    "response_format",
    "output_config",
    "output_format",
    "structured output",
    "structured_output",
    "grammar",
];

/// Whether `e` says the provider does not take the JSON schema.
fn schema_rejected(e: &AiError) -> bool {
    match e {
        AiError::Provider {
            status: 400 | 404 | 422,
            message,
            ..
        } => {
            let m = message.to_ascii_lowercase();
            SCHEMA_ERROR_HINTS.iter().any(|h| m.contains(h))
        }
        _ => false,
    }
}

fn check_request(req: &ChatRequest) -> Result<(), AiError> {
    if req.messages.last().map(|m| m.role) != Some(super::types::Speaker::User) {
        return Err(AiError::Invalid(
            "the last message must be the user's (no assistant prefill)".into(),
        ));
    }
    if req.max_tokens == 0 || req.max_tokens > MAX_OUTPUT_TOKENS {
        return Err(AiError::Invalid(format!(
            "max_tokens must be between 1 and {MAX_OUTPUT_TOKENS}"
        )));
    }
    if req.text_bytes() > MAX_PROMPT_BYTES {
        return Err(AiError::Invalid(format!(
            "the prompt is too long (at most {} KiB)",
            MAX_PROMPT_BYTES / 1024
        )));
    }
    let images: Vec<&Image> = req.messages.iter().flat_map(|m| &m.images).collect();
    if images.len() > MAX_IMAGES {
        return Err(AiError::Invalid(format!(
            "at most {MAX_IMAGES} images per request"
        )));
    }
    for i in images {
        if !IMAGE_TYPES.contains(&i.media_type.as_str()) {
            return Err(AiError::Invalid(format!(
                "images must be PNG, JPEG, WebP or GIF, not {}",
                i.media_type
            )));
        }
        if i.data.is_empty() || i.data.len() > MAX_IMAGE_BYTES {
            return Err(AiError::Invalid(format!(
                "images must be between 1 byte and {} MiB",
                MAX_IMAGE_BYTES / (1024 * 1024)
            )));
        }
    }
    Ok(())
}

impl Client {
    fn protocol(&self) -> &'static dyn Protocol {
        protocol(self.provider.kind)
    }

    fn ledger(&self) -> Ledger {
        Ledger {
            db: self.ai.db().clone(),
            feature: outbound::AI,
            user_id: self.scope.user_id,
        }
    }

    /// The key travels over plain `http://` and no admin allowed that
    /// outside the home network.
    fn key_over_plain_http(&self) -> bool {
        self.key.as_deref().is_some_and(|k| !k.is_empty())
            && self.base.scheme() == "http"
            && !self.provider.options.insecure_http_allowed
    }

    /// A message without the key.
    fn scrub(&self, msg: &str) -> String {
        crate::notify::send::scrub(msg, self.key.as_deref(), None)
    }

    fn scrub_err(&self, e: AiError) -> AiError {
        match e {
            AiError::Provider {
                status,
                message,
                retry_after,
            } => AiError::Provider {
                status,
                message: self.scrub(&message),
                retry_after,
            },
            AiError::Network(m) => AiError::Network(self.scrub(&m)),
            AiError::Invalid(m) => AiError::Invalid(self.scrub(&m)),
            AiError::InvalidOutput(m) => AiError::InvalidOutput(self.scrub(&m)),
            other => other,
        }
    }

    fn url(&self, path: &str) -> Result<Url, AiError> {
        let s = format!("{}{path}", self.base.as_str().trim_end_matches('/'));
        Url::parse(&s)
            .map_err(|_| AiError::NotConfigured("the provider address is not valid".into()))
    }

    /// Sends `req`, retrying what is worth retrying; hands back a 2xx
    /// answer whose body is not read yet.
    async fn send(
        &self,
        req: &HttpReq,
        timeout: Duration,
        accept: &'static str,
    ) -> Result<(reqwest::Response, Answered), AiError> {
        let url = self.url(req.path)?;
        let headers = self.protocol().headers(self.key.as_deref());
        let body = match &req.body {
            Some(b) => serde_json::to_vec(b).map_err(|e| AiError::Invalid(e.to_string()))?,
            None => Vec::new(),
        };
        let method = if req.body.is_some() { "POST" } else { "GET" };
        let tuning = self.ai.tuning();
        let timeout = self.timeout.map_or(timeout, |t| t.min(timeout));
        let origin = self.base.origin();
        let call = Call {
            accept,
            headers: &headers,
            body: req
                .body
                .as_ref()
                .map(|_| ("application/json", body.as_slice())),
            delete: false,
            trusted: Some(&origin).filter(|o| o.is_tuple()),
            // A key over plain http:// (allowed only inside the home
            // network) must not reach a public address, whatever
            // the host's name suggests: the name is checked
            // without DNS, the resolved address here.
            check: if self.key_over_plain_http() {
                fetch::check_home_only
            } else {
                tuning.check
            },
        };
        let policy = Policy {
            allow_private: false,
            allow_aggregators: true,
            max_bytes: MAX_ANSWER_BYTES as u64,
            total_timeout: timeout,
        };
        let ledger = self.ledger();
        let cancel = &self.scope.cancel;
        let mut attempt = 0;
        loop {
            let started = Instant::now();
            let started_ms = now_ms();
            let res = tokio::select! {
                r = fetch::call(&ledger, &policy, url.clone(), &call) => r,
                () = cancel.cancelled() => {
                    fetch::log_abandoned(&ledger, method, &url, started, started_ms).await;
                    return Err(AiError::Cancelled);
                }
            };
            let err = match res {
                Err(e) => self.scrub_err(fetch_error(e)),
                Ok(ans) => {
                    let (resp, answered) = ans.split();
                    let status = answered.status;
                    if (200..300).contains(&status) {
                        return Ok((resp, answered));
                    }
                    if (300..400).contains(&status) {
                        let msg = "the provider answered with a redirect, which is never \
                                   followed for requests carrying the API key (check the \
                                   address)";
                        answered.log(&ledger, Some(0), Some(msg.into())).await;
                        AiError::Provider {
                            status,
                            message: msg.into(),
                            retry_after: None,
                        }
                    } else {
                        let after = retry_after(&resp);
                        let (bytes, read_err) = read_capped(resp, MAX_ERROR_BYTES, cancel).await;
                        if matches!(read_err, Some(AiError::Cancelled)) {
                            answered
                                .log(&ledger, Some(bytes.len() as u64), Some("cancelled".into()))
                                .await;
                            return Err(AiError::Cancelled);
                        }
                        let message = serde_json::from_slice::<Value>(&bytes)
                            .ok()
                            .and_then(|v| self.protocol().error_message(&v))
                            .unwrap_or_else(|| {
                                String::from_utf8_lossy(&bytes).chars().take(200).collect()
                            });
                        let message = self.scrub(message.trim());
                        answered
                            .log(
                                &ledger,
                                Some(bytes.len() as u64),
                                Some(format!("{status}: {message}")),
                            )
                            .await;
                        AiError::Provider {
                            status,
                            message,
                            retry_after: after,
                        }
                    }
                }
            };
            if err.retryable() && attempt < self.retries.unwrap_or(tuning.retries) {
                let backoff = tuning.retry_base * 2u32.saturating_pow(attempt);
                let wait = match &err {
                    AiError::Provider {
                        retry_after: Some(a),
                        ..
                    } => *a,
                    _ => backoff,
                }
                .min(tuning.max_retry_wait);
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = cancel.cancelled() => return Err(AiError::Cancelled),
                }
                attempt += 1;
                continue;
            }
            return Err(err);
        }
    }

    /// Reads a whole JSON answer (logged with its size).
    async fn read_json(
        &self,
        resp: reqwest::Response,
        answered: Answered,
    ) -> Result<Value, AiError> {
        let ledger = self.ledger();
        let (bytes, err) = read_capped(resp, MAX_ANSWER_BYTES, &self.scope.cancel).await;
        let err = err.map(|e| self.scrub_err(e));
        answered
            .log(
                &ledger,
                Some(bytes.len() as u64),
                err.as_ref().map(ToString::to_string),
            )
            .await;
        if let Some(e) = err {
            return Err(e);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| AiError::InvalidOutput("the provider's answer is not JSON".into()))
    }

    /// Reads a streamed answer, passing text on to `tx` as it arrives.
    async fn read_stream(
        &self,
        resp: reqwest::Response,
        answered: Answered,
        tx: &mpsc::Sender<String>,
    ) -> Result<ChatResponse, AiError> {
        let proto = self.protocol();
        let format = proto.stream_format();
        let mut st = StreamState::default();
        let mut total = 0usize;
        let res: Result<(), AiError> = async {
            let mut stream = resp.bytes_stream();
            let mut buf: Vec<u8> = Vec::new();
            let mut sse = Sse::default();
            loop {
                let chunk = tokio::select! {
                    c = stream.next() => c,
                    () = self.scope.cancel.cancelled() => return Err(AiError::Cancelled),
                };
                let Some(chunk) = chunk else { break };
                let chunk = chunk.map_err(|e| stream_error(&e))?;
                total += chunk.len();
                if total > MAX_ANSWER_BYTES {
                    return Err(AiError::InvalidOutput("the answer is too large".into()));
                }
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    let line = String::from_utf8_lossy(&line);
                    let line = line.trim_end_matches(['\r', '\n']);
                    self.stream_line(format, &mut sse, &mut st, line, tx)
                        .await?;
                }
            }
            if !buf.is_empty() {
                let line = String::from_utf8_lossy(&buf).into_owned();
                self.stream_line(format, &mut sse, &mut st, line.trim_end(), tx)
                    .await?;
            }
            // A last event without its blank line.
            self.stream_line(format, &mut sse, &mut st, "", tx).await?;
            if !st.done {
                return Err(AiError::Network(
                    "the stream ended before the answer was complete".into(),
                ));
            }
            Ok(())
        }
        .await;
        let res = res.map_err(|e| self.scrub_err(e));
        answered
            .log(
                &self.ledger(),
                Some(total as u64),
                res.as_ref().err().map(ToString::to_string),
            )
            .await;
        res.map(|()| st.into_response(&self.model))
    }

    async fn stream_line(
        &self,
        format: StreamFormat,
        sse: &mut Sse,
        st: &mut StreamState,
        line: &str,
        tx: &mpsc::Sender<String>,
    ) -> Result<(), AiError> {
        let proto = self.protocol();
        let delta = match format {
            StreamFormat::Ndjson => {
                if line.trim().is_empty() {
                    return Ok(());
                }
                proto.stream_event(st, None, line)?
            }
            StreamFormat::Sse => {
                if line.is_empty() {
                    if sse.data.is_empty() {
                        sse.event = None;
                        return Ok(());
                    }
                    let data = std::mem::take(&mut sse.data);
                    let event = sse.event.take();
                    proto.stream_event(st, event.as_deref(), &data)?
                } else {
                    if let Some(rest) = line.strip_prefix("event:") {
                        sse.event = Some(rest.trim().to_owned());
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        if !sse.data.is_empty() {
                            sse.data.push('\n');
                        }
                        sse.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
                    }
                    return Ok(());
                }
            }
        };
        if let Some(d) = delta {
            // A slow listener must not hold up cancellation.
            tokio::select! {
                sent = tx.send(d) => {
                    if sent.is_err() {
                        // Nobody is listening any more.
                        return Err(AiError::Cancelled);
                    }
                }
                () = self.scope.cancel.cancelled() => return Err(AiError::Cancelled),
            }
        }
        Ok(())
    }

    /// Writes the `ai_usage` row of one call.
    async fn record(
        &self,
        operation: &'static str,
        usage: Usage,
        started: Instant,
        error: Option<&AiError>,
    ) {
        let row = NewUsage {
            feature: self.scope.feature.clone(),
            operation,
            provider_id: Some(self.provider.id),
            provider_kind: self.provider.kind,
            host: self.base.host_str().unwrap_or_default().to_owned(),
            model: self.model.clone(),
            tokens_in: i64::try_from(usage.input).unwrap_or(i64::MAX),
            tokens_out: i64::try_from(usage.output).unwrap_or(i64::MAX),
            duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
            outcome: error.map_or(store::Outcome::Ok, AiError::outcome),
            error: error.map(|e| self.scrub(&e.to_string())),
            job_id: self.scope.job_id,
            user_id: self.scope.user_id,
        };
        match (&row.error, row.outcome) {
            (None, _) => tracing::debug!(
                feature = %row.feature,
                operation,
                model = %row.model,
                tokens_in = row.tokens_in,
                tokens_out = row.tokens_out,
                ms = row.duration_ms,
                "AI call"
            ),
            (Some(_), store::Outcome::Cancelled) => {}
            (Some(e), _) => tracing::warn!(
                feature = %row.feature,
                operation,
                host = %row.host,
                model = %row.model,
                "AI call failed: {e}"
            ),
        }
        let db = self.ai.db().clone();
        let res = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            store::record_usage(&conn, &row)
        })
        .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::error!("cannot write the AI usage ledger: {e}"),
            Err(e) => tracing::error!("AI usage ledger task failed: {e}"),
        }
        self.ai.prune_ledgers(false).await;
    }

    async fn chat_exchange(
        &self,
        req: &ChatRequest,
        schema: Option<&JsonSchema>,
        tx: Option<&mpsc::Sender<String>>,
    ) -> Result<ChatResponse, AiError> {
        check_request(req)?;
        let tuning = self.ai.tuning();
        let http = self.protocol().chat(
            &self.model,
            req,
            schema,
            tx.is_some(),
            &self.provider.options,
        )?;
        match tx {
            Some(tx) => {
                let (resp, answered) = self
                    .send(
                        &http,
                        tuning.stream_timeout,
                        "text/event-stream, application/x-ndjson",
                    )
                    .await?;
                self.read_stream(resp, answered, tx).await
            }
            None => {
                let (resp, answered) = self
                    .send(&http, tuning.chat_timeout, "application/json")
                    .await?;
                let body = self.read_json(resp, answered).await?;
                self.protocol()
                    .parse_chat(&body)
                    .map_err(|e| self.scrub_err(e))
            }
        }
    }

    async fn chat_inner(
        &self,
        operation: &'static str,
        req: &ChatRequest,
        schema: Option<&JsonSchema>,
        native: bool,
        tx: Option<&mpsc::Sender<String>>,
    ) -> Result<ChatResponse, AiError> {
        self.budget_guard().await?;
        let started = Instant::now();
        let exchanged = self.chat_exchange(req, schema.filter(|_| native), tx).await;
        let usage = exchanged.as_ref().map(|r| r.usage).unwrap_or_default();
        let result = exchanged.and_then(|r| finish(r, schema));
        self.record(operation, usage, started, result.as_ref().err())
            .await;
        result
    }

    /// One chat answer.
    pub async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, AiError> {
        self.chat_inner("chat", req, None, false, None).await
    }

    /// One chat answer, streamed: text pieces go to `tx` as they arrive;
    /// the complete answer is returned at the end. A refusal or cut-off
    /// answer is still an error at the end (pieces may have been sent).
    pub async fn chat_stream(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<String>,
    ) -> Result<ChatResponse, AiError> {
        self.chat_inner("chat", req, None, false, Some(&tx)).await
    }

    /// A JSON answer matching `schema` (in [`ChatResponse::json`]). The
    /// provider is asked to constrain its output when it can (and the
    /// provider option allows it). If it rejects the schema (400/404/422
    /// with an error about the schema or output format; other errors are
    /// returned as they are), that is remembered for this provider and
    /// model, and the schema goes into the prompt instead. Either way the
    /// answer is validated. A request with images is recorded as a
    /// `vision` call.
    pub async fn chat_json(
        &self,
        req: &ChatRequest,
        schema: &JsonSchema,
    ) -> Result<ChatResponse, AiError> {
        let operation = if req.messages.iter().any(|m| !m.images.is_empty()) {
            "vision"
        } else {
            "chat"
        };
        if self.provider.options.structured_output && !self.ai.schema_refused(&self.schema_key()) {
            match self
                .chat_inner(operation, req, Some(schema), true, None)
                .await
            {
                Err(e) if schema_rejected(&e) => {
                    self.ai.remember_schema_refused(self.schema_key());
                }
                other => return other,
            }
        }
        let mut req = req.clone();
        let instruction = format!(
            "Answer with one JSON value only: no prose, no code fences. It must match this \
             JSON schema:\n{}",
            schema.schema
        );
        req.system = Some(match req.system.take() {
            Some(s) => format!("{s}\n\n{instruction}"),
            None => instruction,
        });
        self.chat_inner(operation, &req, Some(schema), false, None)
            .await
    }

    /// Who refused a schema: the provider as configured now (an edit
    /// forgets it) and the model.
    fn schema_key(&self) -> SchemaKey {
        (
            self.provider.id,
            self.provider.updated_at,
            self.model.clone(),
        )
    }

    /// Describes images: `prompt` with the images before it (vision model).
    pub async fn vision(
        &self,
        images: Vec<Image>,
        prompt: &str,
        max_tokens: u32,
    ) -> Result<ChatResponse, AiError> {
        let req = ChatRequest {
            system: None,
            messages: vec![Message {
                images,
                ..Message::user(prompt)
            }],
            max_tokens,
        };
        self.chat_inner("vision", &req, None, false, None).await
    }

    /// Embeds `inputs` in one request (vectors in input order).
    pub async fn embed(&self, inputs: &[String]) -> Result<Embeddings, AiError> {
        self.budget_guard().await?;
        let started = Instant::now();
        let res = async {
            if inputs.is_empty() || inputs.len() > MAX_EMBED_INPUTS {
                return Err(AiError::Invalid(format!(
                    "between 1 and {MAX_EMBED_INPUTS} texts per request"
                )));
            }
            if inputs.iter().map(String::len).sum::<usize>() > MAX_EMBED_BYTES {
                return Err(AiError::Invalid(format!(
                    "the texts to embed are too long (at most {} KiB per request)",
                    MAX_EMBED_BYTES / 1024
                )));
            }
            let http = self.protocol().embed(&self.model, inputs)?;
            let (resp, answered) = self
                .send(&http, self.ai.tuning().embed_timeout, "application/json")
                .await?;
            let body = self.read_json(resp, answered).await?;
            let e = self.protocol().parse_embed(&body)?;
            let dims = e.vectors.first().map_or(0, Vec::len);
            if e.vectors.len() != inputs.len() {
                return Err(AiError::InvalidOutput(format!(
                    "{} vectors for {} texts",
                    e.vectors.len(),
                    inputs.len()
                )));
            }
            if dims == 0 || e.vectors.iter().any(|v| v.len() != dims) {
                return Err(AiError::InvalidOutput(
                    "the vectors have different or no dimensions".into(),
                ));
            }
            if e.vectors.iter().flatten().any(|x| !x.is_finite()) {
                return Err(AiError::InvalidOutput("a vector is not finite".into()));
            }
            Ok(e)
        }
        .await;
        let usage = res.as_ref().map(|e| e.usage).unwrap_or_default();
        self.record("embed", usage, started, res.as_ref().err())
            .await;
        res
    }

    /// A queued job's calls stop once today's budget is used up (checked
    /// before every call, so a job making many calls cannot overrun it).
    /// Every call, queued or not, stops once this month's hard cap is
    /// reached.
    ///
    /// The check and the call are not atomic: jobs running side by side may
    /// each pass the check before any of their calls is recorded, so the
    /// budget can be overshot by at most one call per concurrently running
    /// job (the queue's concurrency), never more.
    async fn budget_guard(&self) -> Result<(), AiError> {
        if self.ai.over_budget(self.scope.job_id.is_some()).await {
            return Err(AiError::BudgetExhausted);
        }
        Ok(())
    }

    /// Reorders `documents` by relevance to `query` with an
    /// OpenAI-compatible `/v1/rerank` endpoint (llama.cpp server, vLLM):
    /// `(index into documents, score)`, best first. Only OpenAI-compatible
    /// providers serve it.
    pub async fn rerank(
        &self,
        query: &str,
        documents: &[String],
    ) -> Result<Vec<(usize, f32)>, AiError> {
        self.budget_guard().await?;
        let started = Instant::now();
        let res = async {
            if self.provider.kind != ProviderKind::Openai {
                return Err(AiError::NotSupported(
                    "only OpenAI-compatible providers (llama.cpp, vLLM) serve /v1/rerank".into(),
                ));
            }
            if documents.is_empty() || documents.len() > MAX_EMBED_INPUTS {
                return Err(AiError::Invalid(format!(
                    "between 1 and {MAX_EMBED_INPUTS} texts per request"
                )));
            }
            let http = HttpReq {
                path: "/v1/rerank",
                body: Some(serde_json::json!({
                    "model": self.model,
                    "query": query,
                    "documents": documents,
                    "top_n": documents.len(),
                })),
            };
            let (resp, answered) = self
                .send(&http, self.ai.tuning().embed_timeout, "application/json")
                .await?;
            let body = self.read_json(resp, answered).await?;
            parse_rerank(&body, documents.len())
        }
        .await;
        let usage = res.as_ref().map(|r| r.1).unwrap_or_default();
        self.record("rerank", usage, started, res.as_ref().err())
            .await;
        res.map(|r| r.0)
    }

    /// The provider's models.
    pub async fn models(&self) -> Result<Vec<String>, AiError> {
        Ok(self
            .model_list()
            .await?
            .into_iter()
            .map(|m| m.name)
            .collect())
    }

    /// The provider's models with their size where the list or the name
    /// says it.
    pub async fn model_list(&self) -> Result<Vec<ModelInfo>, AiError> {
        let started = Instant::now();
        let res = async {
            let http = self.protocol().models();
            let (resp, answered) = self
                .send(&http, self.ai.tuning().models_timeout, "application/json")
                .await?;
            let body = self.read_json(resp, answered).await?;
            let names = self.protocol().parse_models(&body)?;
            let sizes = self.protocol().parse_model_sizes(&body);
            Ok(names
                .into_iter()
                .map(|name| {
                    let params_b = sizes
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, b)| *b)
                        .or_else(|| super::probe::params_from_name(&name));
                    ModelInfo { name, params_b }
                })
                .collect())
        }
        .await;
        self.record("models", Usage::default(), started, res.as_ref().err())
            .await;
        res
    }
}

/// A `/v1/rerank` answer: `results` with `index` and `relevance_score`
/// (or `score`), best first; every index must name one of `n` documents,
/// at most once.
fn parse_rerank(body: &Value, n: usize) -> Result<(Vec<(usize, f32)>, Usage), AiError> {
    let results = body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| AiError::InvalidOutput("the rerank answer has no results".into()))?;
    let mut out: Vec<(usize, f32)> = Vec::with_capacity(results.len());
    for r in results {
        let index = r
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < n)
            .ok_or_else(|| AiError::InvalidOutput("a rerank result names no document".into()))?;
        #[allow(clippy::cast_possible_truncation)]
        let score = r
            .get("relevance_score")
            .or_else(|| r.get("score"))
            .and_then(Value::as_f64)
            .map(|s| s as f32)
            .filter(|s| s.is_finite())
            .ok_or_else(|| AiError::InvalidOutput("a rerank result has no score".into()))?;
        if out.iter().any(|(i, _)| *i == index) {
            return Err(AiError::InvalidOutput(
                "a rerank result names a document twice".into(),
            ));
        }
        out.push((index, score));
    }
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let tokens = body
        .get("usage")
        .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("total_tokens")))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok((
        out,
        Usage {
            input: tokens,
            output: 0,
        },
    ))
}

/// A model a provider offers.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ModelInfo {
    pub name: String,
    /// Parameters in billions, when the provider's list or the model's
    /// name says (`llama3.2:3b`, `gemma-4-e4b`).
    pub params_b: Option<f64>,
}

/// An SSE event being assembled.
#[derive(Default)]
struct Sse {
    event: Option<String>,
    data: String,
}

/// Reads at most `limit` bytes of a body; an error (or cancellation) ends
/// it early.
async fn read_capped(
    resp: reqwest::Response,
    limit: usize,
    cancel: &CancellationToken,
) -> (Vec<u8>, Option<AiError>) {
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    loop {
        let chunk = tokio::select! {
            c = stream.next() => c,
            () = cancel.cancelled() => return (buf, Some(AiError::Cancelled)),
        };
        match chunk {
            None => return (buf, None),
            Some(Err(e)) => return (buf, Some(stream_error(&e))),
            Some(Ok(c)) => {
                if buf.len() + c.len() > limit {
                    let room = limit - buf.len();
                    buf.extend_from_slice(&c[..room]);
                    return (
                        buf,
                        Some(AiError::InvalidOutput("the answer is too large".into())),
                    );
                }
                buf.extend_from_slice(&c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rerank_answers_are_checked() {
        use serde_json::json;
        let bad = |body: Value, n: usize| match parse_rerank(&body, n) {
            Err(AiError::InvalidOutput(m)) => m,
            other => panic!("{body}: {other:?}"),
        };
        // Best first, either score name, usage counted.
        let (order, usage) = parse_rerank(
            &json!({
                "results": [
                    {"index": 0, "relevance_score": 0.1},
                    {"index": 2, "score": 0.9},
                    {"index": 1, "relevance_score": 0.5}
                ],
                "usage": {"total_tokens": 7}
            }),
            3,
        )
        .unwrap();
        assert_eq!(order, [(2, 0.9), (1, 0.5), (0, 0.1)]);
        assert_eq!((usage.input, usage.output), (7, 0));
        // Results may leave documents out.
        assert_eq!(
            parse_rerank(&json!({"results": [{"index": 1, "score": 1}]}), 3)
                .unwrap()
                .0,
            [(1, 1.0)]
        );
        // An index out of range, negative or missing.
        for r in [
            json!({"index": 3, "score": 1}),
            json!({"index": -1, "score": 1}),
            json!({"index": "0", "score": 1}),
            json!({"score": 1}),
        ] {
            assert!(bad(json!({"results": [r]}), 3).contains("names no document"));
        }
        // The same document twice.
        let twice = json!({"results": [
            {"index": 1, "score": 0.5},
            {"index": 1, "score": 0.4}
        ]});
        assert!(bad(twice, 3).contains("twice"));
        // A score that is missing, not a number, or not finite: NaN is no
        // JSON number (`json!` makes it null), a huge one overflows f32.
        for score in [
            None,
            Some(json!("0.5")),
            Some(json!(f64::NAN)),
            Some(json!(null)),
            Some(json!(1e300)),
        ] {
            let mut r = json!({"index": 0});
            if let Some(s) = score {
                r["relevance_score"] = s;
            }
            assert!(bad(json!({"results": [r]}), 3).contains("no score"));
        }
        assert!(serde_json::from_str::<Value>(r#"{"results":[{"index":0,"score":NaN}]}"#).is_err());
        // No results at all, or not a list.
        for body in [
            json!({}),
            json!({"results": null}),
            json!({"results": {"0": 1}}),
        ] {
            assert!(bad(body, 3).contains("no results"));
        }
    }

    #[test]
    fn base_urls() {
        assert_eq!(
            base_url(ProviderKind::Openai, "http://h:1234/v1/")
                .unwrap()
                .as_str(),
            "http://h:1234/"
        );
        assert_eq!(
            base_url(ProviderKind::Openai, "https://h/proxy/v1")
                .unwrap()
                .as_str(),
            "https://h/proxy"
        );
        assert_eq!(
            base_url(ProviderKind::Ollama, "http://ollama:11434")
                .unwrap()
                .as_str(),
            "http://ollama:11434/"
        );
        assert!(base_url(ProviderKind::Anthropic, "ftp://x").is_err());
        assert!(base_url(ProviderKind::Anthropic, "https://u:p@x").is_err());
    }

    #[test]
    fn only_schema_errors_fall_back() {
        let e = |status, message: &str| AiError::Provider {
            status,
            message: message.into(),
            retry_after: None,
        };
        assert!(schema_rejected(&e(400, "response_format is not supported")));
        assert!(schema_rejected(&e(422, "Invalid JSON schema")));
        assert!(schema_rejected(&e(
            400,
            "output_config.format: unknown field"
        )));
        assert!(!schema_rejected(&e(404, "model 'x' not found")));
        assert!(!schema_rejected(&e(400, "context length exceeded")));
        // Bare "json" or "format" say nothing about the schema.
        assert!(!schema_rejected(&e(400, "invalid JSON body")));
        assert!(!schema_rejected(&e(400, "unsupported image format")));
        assert!(!schema_rejected(&e(
            422,
            "messages: wrong format, expected json"
        )));
        assert!(!schema_rejected(&e(401, "invalid schema key")));
        assert!(!schema_rejected(&e(500, "json schema crashed")));
        assert!(!schema_rejected(&AiError::Timeout));
    }

    #[test]
    fn stop_reasons_become_errors() {
        let r = |stop| ChatResponse {
            text: "{\"a\":1}".into(),
            model: "m".into(),
            usage: Usage::default(),
            stop,
            json: None,
        };
        assert!(matches!(
            finish(r(Stop::Refusal { category: Some("cyber".into()) }), None),
            Err(AiError::Refused { category: Some(c) }) if c == "cyber"
        ));
        assert!(matches!(
            finish(r(Stop::MaxTokens), None),
            Err(AiError::Truncated)
        ));
        let s = JsonSchema {
            name: "x".into(),
            schema: serde_json::json!({"type": "object", "required": ["b"]}),
        };
        assert!(matches!(
            finish(r(Stop::End), Some(&s)),
            Err(AiError::InvalidOutput(_))
        ));
    }
}
