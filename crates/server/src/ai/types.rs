//! Requests, answers and errors of the provider layer.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

/// An image sent to a vision model.
#[derive(Clone)]
pub struct Image {
    /// `image/png`, `image/jpeg`, `image/webp` or `image/gif`.
    pub media_type: String,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("media_type", &self.media_type)
            .field("bytes", &self.data.len())
            .finish()
    }
}

impl Image {
    pub fn base64(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    /// `data:<type>;base64,<data>` (OpenAI-compatible `image_url`).
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64())
    }
}

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    Assistant,
}

impl Speaker {
    pub fn as_str(self) -> &'static str {
        match self {
            Speaker::User => "user",
            Speaker::Assistant => "assistant",
        }
    }
}

/// One message of a conversation. Images go before the text.
#[derive(Debug, Clone)]
pub struct Message {
    pub role: Speaker,
    pub text: String,
    pub images: Vec<Image>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message {
            role: Speaker::User,
            text: text.into(),
            images: Vec::new(),
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Message {
            role: Speaker::Assistant,
            text: text.into(),
            images: Vec::new(),
        }
    }
}

/// A chat request. The last message must be the user's (no assistant
/// prefill: current Anthropic models refuse it).
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub system: Option<String>,
    pub messages: Vec<Message>,
    /// Most tokens generated (thinking included, for models that think).
    pub max_tokens: u32,
}

impl ChatRequest {
    /// Bytes of text sent (system prompt and messages; images not
    /// counted).
    pub fn text_bytes(&self) -> usize {
        self.system.as_ref().map_or(0, String::len)
            + self.messages.iter().map(|m| m.text.len()).sum::<usize>()
    }

    /// One user message.
    pub fn user(text: impl Into<String>, max_tokens: u32) -> Self {
        ChatRequest {
            system: None,
            messages: vec![Message::user(text)],
            max_tokens,
        }
    }
}

/// A JSON schema the answer must match.
#[derive(Debug, Clone)]
pub struct JsonSchema {
    /// A short identifier (`[a-zA-Z0-9_-]`, OpenAI wants one).
    pub name: String,
    pub schema: Value,
}

/// Tokens of one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

/// Why the model stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// Finished normally.
    End,
    /// Hit `max_tokens`: the answer is cut off.
    MaxTokens,
    /// The model (or the provider's safety system) declined.
    Refusal { category: Option<String> },
    /// Anything else the provider reported.
    Other(String),
}

/// A chat answer.
#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub text: String,
    /// The model that answered (as the provider names it).
    pub model: String,
    pub usage: Usage,
    pub stop: Stop,
    /// The validated JSON value ([`super::Client::chat_json`] only).
    pub json: Option<Value>,
}

/// Embedding vectors, one per input, in input order.
#[derive(Debug, Clone)]
pub struct Embeddings {
    pub vectors: Vec<Vec<f32>>,
    pub model: String,
    pub usage: Usage,
}

/// Why an AI call failed. Messages never contain an API key or a URL's
/// query.
#[derive(Debug, Clone)]
pub enum AiError {
    /// AI (outbound switch `ai`) or the feature is switched off.
    Disabled(String),
    /// No provider or model for the role.
    NotConfigured(String),
    /// The provider cannot do this (Anthropic has no embeddings).
    NotSupported(String),
    /// The model or the provider's safety system declined to answer.
    Refused { category: Option<String> },
    /// The answer hit the token limit and is cut off.
    Truncated,
    /// The answer is not what was asked for (not JSON, wrong shape, missing
    /// fields).
    InvalidOutput(String),
    /// The provider answered with an error status (or refused a redirect).
    Provider {
        status: u16,
        message: String,
        retry_after: Option<Duration>,
    },
    /// The provider could not be reached (DNS, connection, refused address,
    /// broken stream).
    Network(String),
    /// The call took too long.
    Timeout,
    /// The caller cancelled the call (feature switched off, AI off,
    /// shutdown).
    Cancelled,
    /// The request itself is not valid.
    Invalid(String),
    /// The provider's API key would travel unencrypted (plain `http://`)
    /// to a host outside the home network, and no admin allowed that.
    InsecureKey(String),
    /// Today's AI budget of the queue is used up: a job's call was not
    /// made (the job goes back to the queue without charging the attempt).
    BudgetExhausted,
}

impl AiError {
    /// Worth trying again later: rate limits, overload, server errors,
    /// network trouble, timeouts.
    pub fn retryable(&self) -> bool {
        match self {
            AiError::Provider { status, .. } => {
                matches!(status, 408 | 409 | 425 | 429 | 500 | 502 | 503 | 504 | 529)
            }
            AiError::Network(_) | AiError::Timeout => true,
            _ => false,
        }
    }

    /// The usage ledger's outcome for this error.
    pub fn outcome(&self) -> manualhive_db::ai::Outcome {
        use manualhive_db::ai::Outcome;
        match self {
            AiError::Refused { .. } => Outcome::Refused,
            AiError::Truncated => Outcome::Truncated,
            AiError::InvalidOutput(_) => Outcome::InvalidOutput,
            AiError::Cancelled => Outcome::Cancelled,
            _ => Outcome::Error,
        }
    }
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AiError::Disabled(m)
            | AiError::NotConfigured(m)
            | AiError::NotSupported(m)
            | AiError::Invalid(m)
            | AiError::InsecureKey(m) => f.write_str(m),
            AiError::Refused { category } => match category {
                Some(c) => write!(f, "the model declined to answer (refusal, category: {c})"),
                None => f.write_str("the model declined to answer (refusal)"),
            },
            AiError::Truncated => f.write_str(
                "the answer was cut off at the token limit (max_tokens); nothing was kept",
            ),
            AiError::InvalidOutput(m) => write!(f, "the model's answer is not usable: {m}"),
            AiError::Provider {
                status, message, ..
            } => write!(f, "the AI provider answered {status}: {message}"),
            AiError::Network(m) => write!(f, "the AI provider could not be reached: {m}"),
            AiError::Timeout => f.write_str("the AI provider took too long to answer"),
            AiError::Cancelled => f.write_str("the AI call was cancelled"),
            AiError::BudgetExhausted => {
                f.write_str("the AI budget (today's or this month's cap) is used up (Manage › AI); the work waits")
            }
        }
    }
}

impl std::error::Error for AiError {}
