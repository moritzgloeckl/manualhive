//! The Anthropic Messages API over raw HTTP (there is no official Rust SDK):
//!
//! - `POST /v1/messages` with `x-api-key`, `anthropic-version: 2026-10-21`
//!   and `content-type: application/json`;
//! - no `temperature`/`top_p`/`top_k` (this API version refuses them), no
//!   assistant prefill, no `thinking` parameter (thinking cannot be turned
//!   off on current models): depth is `output_config.effort` (`low`,
//!   `medium` (default), `high`); JSON output through
//!   `output_config.format: {type: "json_schema", schema}`;
//! - images as base64 `image` blocks before the text block;
//! - streaming is server-sent events (`message_start`,
//!   `content_block_delta` with `text_delta`, `message_delta` with the
//!   stop reason and output tokens, `message_stop`, `error`);
//! - `stop_reason` is checked before the content is used: `refusal` (with
//!   `stop_details.category`) and `max_tokens` become errors;
//! - `GET /v1/models` (`data[].id`). There are no embeddings.

use manualhive_db::ai::ProviderOptions;
use serde_json::{Value, json};

use super::protocol::{HttpReq, Protocol, StreamFormat, StreamState, at, shape, str_at, u64_at};
use super::types::{
    AiError, ChatRequest, ChatResponse, Embeddings, JsonSchema, Speaker, Stop, Usage,
};

/// The API version sent with every request.
pub const VERSION: &str = "2026-10-21";
/// The default model (admins can choose another).
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
/// The default base URL.
pub const DEFAULT_URL: &str = "https://api.anthropic.com";
/// Effort levels offered.
pub const EFFORTS: &[&str] = &["low", "medium", "high"];

pub struct Anthropic;

fn stop(reason: Option<&str>, details: Option<&Value>) -> Stop {
    match reason {
        None | Some("end_turn" | "stop_sequence" | "tool_use" | "pause_turn") => Stop::End,
        Some("max_tokens") => Stop::MaxTokens,
        Some("refusal") => Stop::Refusal {
            category: details
                .and_then(|d| d.get("category"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        Some(other) => Stop::Other(other.to_owned()),
    }
}

/// Input tokens, cache reads and writes included.
fn input_tokens(usage: &Value) -> u64 {
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .iter()
    .map(|k| u64_at(usage, &[k]))
    .sum()
}

impl Protocol for Anthropic {
    fn headers(&self, key: Option<&str>) -> Vec<(&'static str, String)> {
        let mut h = vec![("anthropic-version", VERSION.to_owned())];
        if let Some(k) = key {
            h.push(("x-api-key", k.to_owned()));
        }
        h
    }

    fn chat(
        &self,
        model: &str,
        req: &ChatRequest,
        schema: Option<&JsonSchema>,
        stream: bool,
        options: &ProviderOptions,
    ) -> Result<HttpReq, AiError> {
        if req.messages.last().map(|m| m.role) != Some(Speaker::User) {
            return Err(AiError::Invalid(
                "the last message must be the user's (no assistant prefill)".into(),
            ));
        }
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| {
                let mut content: Vec<Value> = m
                    .images
                    .iter()
                    .map(|i| {
                        json!({"type": "image", "source": {
                            "type": "base64", "media_type": i.media_type, "data": i.base64()
                        }})
                    })
                    .collect();
                content.push(json!({"type": "text", "text": m.text}));
                json!({"role": m.role.as_str(), "content": content})
            })
            .collect();
        let effort = options
            .effort
            .as_deref()
            .filter(|e| EFFORTS.contains(e))
            .unwrap_or("medium");
        let mut output = json!({"effort": effort});
        if let Some(s) = schema {
            output["format"] = json!({"type": "json_schema", "schema": s.schema});
        }
        let mut body = json!({
            "model": model,
            "max_tokens": req.max_tokens,
            "messages": messages,
            "output_config": output,
        });
        if let Some(s) = &req.system {
            body["system"] = json!(s);
        }
        if stream {
            body["stream"] = json!(true);
        }
        Ok(HttpReq {
            path: "/v1/messages",
            body: Some(body),
        })
    }

    fn parse_chat(&self, body: &Value) -> Result<ChatResponse, AiError> {
        if str_at(body, &["type"]) == Some("error") {
            return Err(AiError::Provider {
                status: 500,
                message: self.error_message(body).unwrap_or_default(),
                retry_after: None,
            });
        }
        let stop = stop(str_at(body, &["stop_reason"]), body.get("stop_details"));
        // Only text blocks are the answer (thinking blocks are skipped).
        let text = at(body, &["content"])
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| str_at(b, &["type"]) == Some("text"))
                    .filter_map(|b| str_at(b, &["text"]))
                    .collect::<String>()
            })
            .unwrap_or_default();
        let usage = body.get("usage").cloned().unwrap_or(Value::Null);
        Ok(ChatResponse {
            text,
            model: str_at(body, &["model"]).unwrap_or_default().to_owned(),
            usage: Usage {
                input: input_tokens(&usage),
                output: u64_at(&usage, &["output_tokens"]),
            },
            stop,
            json: None,
        })
    }

    fn stream_format(&self) -> StreamFormat {
        StreamFormat::Sse
    }

    fn stream_event(
        &self,
        st: &mut StreamState,
        event: Option<&str>,
        data: &str,
    ) -> Result<Option<String>, AiError> {
        let v: Value = serde_json::from_str(data).map_err(|_| shape("stream event"))?;
        let kind = event.or_else(|| str_at(&v, &["type"])).unwrap_or_default();
        match kind {
            "message_start" => {
                if let Some(m) = str_at(&v, &["message", "model"]) {
                    st.model = Some(m.to_owned());
                }
                if let Some(u) = at(&v, &["message", "usage"]) {
                    st.usage.input = input_tokens(u);
                    st.usage.output = u64_at(u, &["output_tokens"]);
                }
            }
            "content_block_delta" => {
                if str_at(&v, &["delta", "type"]) == Some("text_delta")
                    && let Some(t) = str_at(&v, &["delta", "text"])
                {
                    st.text.push_str(t);
                    return Ok(Some(t.to_owned()));
                }
            }
            "message_delta" => {
                if let Some(r) = str_at(&v, &["delta", "stop_reason"]) {
                    let details =
                        at(&v, &["delta", "stop_details"]).or_else(|| v.get("stop_details"));
                    st.stop = Some(stop(Some(r), details));
                }
                if let Some(u) = v.get("usage") {
                    let out = u64_at(u, &["output_tokens"]);
                    if out > 0 {
                        st.usage.output = out;
                    }
                    let input = input_tokens(u);
                    if input > 0 {
                        st.usage.input = input;
                    }
                }
            }
            "message_stop" => st.done = true,
            "error" => {
                let kind = str_at(&v, &["error", "type"]).unwrap_or_default();
                return Err(AiError::Provider {
                    status: match kind {
                        "overloaded_error" => 529,
                        "rate_limit_error" => 429,
                        "invalid_request_error" => 400,
                        _ => 500,
                    },
                    message: self.error_message(&v).unwrap_or_else(|| kind.to_owned()),
                    retry_after: None,
                });
            }
            // ping, content_block_start/stop and anything new.
            _ => {}
        }
        Ok(None)
    }

    fn embed(&self, _model: &str, _inputs: &[String]) -> Result<HttpReq, AiError> {
        Err(AiError::NotSupported(
            "Anthropic offers no embeddings; choose an OpenAI-compatible or Ollama embedding \
             model for search"
                .into(),
        ))
    }

    fn parse_embed(&self, _body: &Value) -> Result<Embeddings, AiError> {
        Err(AiError::NotSupported(
            "Anthropic offers no embeddings".into(),
        ))
    }

    fn models(&self) -> HttpReq {
        HttpReq {
            path: "/v1/models",
            body: None,
        }
    }

    fn parse_models(&self, body: &Value) -> Result<Vec<String>, AiError> {
        Ok(at(body, &["data"])
            .and_then(Value::as_array)
            .ok_or_else(|| shape("no model list"))?
            .iter()
            .filter_map(|m| str_at(m, &["id"]).map(str::to_owned))
            .collect())
    }
}
