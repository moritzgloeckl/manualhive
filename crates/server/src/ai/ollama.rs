//! Ollama's native API:
//!
//! - `POST /api/chat` (`stream` is explicit: Ollama streams by default;
//!   streamed answers are one JSON object per line); images as base64 in
//!   the message's `images`; JSON output through `format: <schema>`;
//!   `options.num_predict` caps the tokens; `prompt_eval_count` and
//!   `eval_count` are the tokens in and out;
//! - `POST /api/embed` (`embeddings`, one per input);
//! - `GET /api/tags` (`models[].name`).
//!
//! Ollama has no keys of its own; a key, when set (a proxy in front of
//! it), goes in `Authorization: Bearer`.

use manualhive_db::ai::ProviderOptions;
use serde_json::{Value, json};

use super::protocol::{
    HttpReq, Protocol, StreamFormat, StreamState, at, role, shape, str_at, u64_at, vectors,
};
use super::types::{AiError, ChatRequest, ChatResponse, Embeddings, JsonSchema, Stop, Usage};

pub struct Ollama;

fn stop(reason: Option<&str>) -> Stop {
    match reason {
        None | Some("stop" | "") => Stop::End,
        Some("length") => Stop::MaxTokens,
        Some(other) => Stop::Other(other.to_owned()),
    }
}

fn usage(v: &Value) -> Usage {
    Usage {
        input: u64_at(v, &["prompt_eval_count"]),
        output: u64_at(v, &["eval_count"]),
    }
}

impl Protocol for Ollama {
    fn headers(&self, key: Option<&str>) -> Vec<(&'static str, String)> {
        key.map(|k| vec![("Authorization", format!("Bearer {k}"))])
            .unwrap_or_default()
    }

    fn chat(
        &self,
        model: &str,
        req: &ChatRequest,
        schema: Option<&JsonSchema>,
        stream: bool,
        _options: &ProviderOptions,
    ) -> Result<HttpReq, AiError> {
        let mut messages = Vec::with_capacity(req.messages.len() + 1);
        if let Some(s) = &req.system {
            messages.push(json!({"role": "system", "content": s}));
        }
        for m in &req.messages {
            let mut msg = json!({"role": role(m.role), "content": m.text});
            if !m.images.is_empty() {
                msg["images"] = m.images.iter().map(|i| Value::from(i.base64())).collect();
            }
            messages.push(msg);
        }
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": stream,
            "options": {"num_predict": req.max_tokens},
        });
        if let Some(s) = schema {
            body["format"] = s.schema.clone();
        }
        Ok(HttpReq {
            path: "/api/chat",
            body: Some(body),
        })
    }

    fn parse_chat(&self, body: &Value) -> Result<ChatResponse, AiError> {
        let text = str_at(body, &["message", "content"]).ok_or_else(|| shape("no message"))?;
        Ok(ChatResponse {
            text: text.to_owned(),
            model: str_at(body, &["model"]).unwrap_or_default().to_owned(),
            usage: usage(body),
            stop: stop(str_at(body, &["done_reason"])),
            json: None,
        })
    }

    fn stream_format(&self) -> StreamFormat {
        StreamFormat::Ndjson
    }

    fn stream_event(
        &self,
        st: &mut StreamState,
        _event: Option<&str>,
        data: &str,
    ) -> Result<Option<String>, AiError> {
        let v: Value = serde_json::from_str(data).map_err(|_| shape("stream line"))?;
        if let Some(e) = str_at(&v, &["error"]) {
            return Err(AiError::Provider {
                status: 500,
                message: e.chars().take(300).collect(),
                retry_after: None,
            });
        }
        if let Some(m) = str_at(&v, &["model"]) {
            st.model = Some(m.to_owned());
        }
        let text = str_at(&v, &["message", "content"]).filter(|t| !t.is_empty());
        if let Some(t) = text {
            st.text.push_str(t);
        }
        if at(&v, &["done"]).and_then(Value::as_bool) == Some(true) {
            st.done = true;
            st.usage = usage(&v);
            st.stop = Some(stop(str_at(&v, &["done_reason"])));
        }
        Ok(text.map(str::to_owned))
    }

    fn embed(&self, model: &str, inputs: &[String]) -> Result<HttpReq, AiError> {
        Ok(HttpReq {
            path: "/api/embed",
            body: Some(json!({"model": model, "input": inputs})),
        })
    }

    fn parse_embed(&self, body: &Value) -> Result<Embeddings, AiError> {
        let list = at(body, &["embeddings"])
            .and_then(Value::as_array)
            .ok_or_else(|| shape("no embeddings"))?;
        Ok(Embeddings {
            vectors: vectors(list)?,
            model: str_at(body, &["model"]).unwrap_or_default().to_owned(),
            usage: Usage {
                input: u64_at(body, &["prompt_eval_count"]),
                output: 0,
            },
        })
    }

    fn models(&self) -> HttpReq {
        HttpReq {
            path: "/api/tags",
            body: None,
        }
    }

    fn parse_models(&self, body: &Value) -> Result<Vec<String>, AiError> {
        Ok(at(body, &["models"])
            .and_then(Value::as_array)
            .ok_or_else(|| shape("no model list"))?
            .iter()
            .filter_map(|m| str_at(m, &["name"]).or_else(|| str_at(m, &["model"])))
            .map(str::to_owned)
            .collect())
    }

    fn parse_model_sizes(&self, body: &Value) -> Vec<(String, f64)> {
        at(body, &["models"])
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let name = str_at(m, &["name"]).or_else(|| str_at(m, &["model"]))?;
                let size = str_at(m, &["details", "parameter_size"])?;
                Some((name.to_owned(), super::probe::parse_size(size)?))
            })
            .collect()
    }
}
