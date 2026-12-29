//! The provider trait: what differs between the wire protocols (request
//! bodies, answer fields, stream events, authentication). Sending,
//! retries, timeouts, cancellation, the ledger and output validation are
//! shared ([`super::client`]).
//!
//! Answers are read field by field: unknown fields are ignored, missing
//! optional ones default.

use manualhive_db::ai::{ProviderKind, ProviderOptions};
use serde_json::Value;

use super::types::{
    AiError, ChatRequest, ChatResponse, Embeddings, JsonSchema, Speaker, Stop, Usage,
};

/// One HTTP request to build: a path below the provider's base URL and a
/// JSON body (`None`: a `GET`).
#[derive(Debug, Clone)]
pub struct HttpReq {
    pub path: &'static str,
    pub body: Option<Value>,
}

/// How a streamed answer is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFormat {
    /// Server-sent events (`event:` / `data:` lines, blank line ends one).
    Sse,
    /// One JSON object per line.
    Ndjson,
}

/// What a stream has delivered so far.
#[derive(Debug, Clone, Default)]
pub struct StreamState {
    pub text: String,
    pub usage: Usage,
    pub stop: Option<Stop>,
    pub model: Option<String>,
    /// The provider said the answer is complete.
    pub done: bool,
}

impl StreamState {
    pub fn into_response(self, fallback_model: &str) -> ChatResponse {
        ChatResponse {
            text: self.text,
            model: self.model.unwrap_or_else(|| fallback_model.to_owned()),
            usage: self.usage,
            stop: self.stop.unwrap_or(Stop::End),
            json: None,
        }
    }
}

/// A provider's wire protocol.
pub trait Protocol: Send + Sync {
    /// Headers carrying the key (and any fixed headers the API needs).
    fn headers(&self, key: Option<&str>) -> Vec<(&'static str, String)>;

    /// The chat request (`schema`: ask the provider to constrain output).
    fn chat(
        &self,
        model: &str,
        req: &ChatRequest,
        schema: Option<&JsonSchema>,
        stream: bool,
        options: &ProviderOptions,
    ) -> Result<HttpReq, AiError>;

    /// A complete (non-streamed) chat answer.
    fn parse_chat(&self, body: &Value) -> Result<ChatResponse, AiError>;

    fn stream_format(&self) -> StreamFormat;

    /// One stream event (`event` is the SSE event name, if any); returns
    /// text to pass on.
    fn stream_event(
        &self,
        state: &mut StreamState,
        event: Option<&str>,
        data: &str,
    ) -> Result<Option<String>, AiError>;

    /// The embeddings request.
    fn embed(&self, model: &str, inputs: &[String]) -> Result<HttpReq, AiError>;

    fn parse_embed(&self, body: &Value) -> Result<Embeddings, AiError>;

    /// The model list request.
    fn models(&self) -> HttpReq;

    fn parse_models(&self, body: &Value) -> Result<Vec<String>, AiError>;

    /// Parameter counts (billions) the model list states, by model name
    /// (only Ollama's lists say).
    fn parse_model_sizes(&self, _body: &Value) -> Vec<(String, f64)> {
        Vec::new()
    }

    /// The message of an error answer, if the body has one.
    fn error_message(&self, body: &Value) -> Option<String> {
        let e = body.get("error");
        e.and_then(Value::as_str)
            .or_else(|| e.and_then(|e| e.get("message")).and_then(Value::as_str))
            .or_else(|| body.get("message").and_then(Value::as_str))
            .or_else(|| body.get("detail").and_then(Value::as_str))
            .map(|s| s.chars().take(300).collect())
    }
}

/// The protocol of a provider kind.
pub fn protocol(kind: ProviderKind) -> &'static dyn Protocol {
    match kind {
        ProviderKind::Openai => &super::openai::OpenAi,
        ProviderKind::Ollama => &super::ollama::Ollama,
        ProviderKind::Anthropic => &super::anthropic::Anthropic,
    }
}

/// A string field.
pub fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    at(v, path).and_then(Value::as_str)
}

/// A non-negative integer field (0 when missing).
pub fn u64_at(v: &Value, path: &[&str]) -> u64 {
    at(v, path).and_then(Value::as_u64).unwrap_or(0)
}

/// The value at `path` (object keys).
pub fn at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.get(*k))
}

/// An answer that does not have the expected shape.
pub fn shape(what: &str) -> AiError {
    AiError::InvalidOutput(format!("unexpected answer from the provider ({what})"))
}

/// Embedding vectors from a JSON array of number arrays.
pub fn vectors(list: &[Value]) -> Result<Vec<Vec<f32>>, AiError> {
    list.iter()
        .map(|v| {
            v.as_array()
                .ok_or_else(|| shape("embedding is not an array"))?
                .iter()
                .map(|x| {
                    x.as_f64()
                        .map(|f| f as f32)
                        .ok_or_else(|| shape("embedding value is not a number"))
                })
                .collect()
        })
        .collect()
}

/// The role name of a message for the OpenAI-style and Ollama APIs.
pub fn role(s: Speaker) -> &'static str {
    s.as_str()
}
