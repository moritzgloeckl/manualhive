//! OpenAI-compatible servers (Ollama's `/v1`, llama.cpp server, LM Studio,
//! vLLM and cloud services speaking that API):
//!
//! - `POST /v1/chat/completions` (`stream: true` for server-sent events
//!   with `stream_options.include_usage`); images as `image_url` parts with
//!   a `data:` URL; JSON output through `response_format: {type:
//!   "json_schema", json_schema: {name, schema, strict: true}}`;
//! - `POST /v1/embeddings` (`data[].embedding` by `index`);
//! - `GET /v1/models` (`data[].id`).
//!
//! The key, when set, goes in `Authorization: Bearer`.

use manualhive_db::ai::ProviderOptions;
use serde_json::{Value, json};

use super::protocol::{
    HttpReq, Protocol, StreamFormat, StreamState, at, role, shape, str_at, u64_at, vectors,
};
use super::types::{AiError, ChatRequest, ChatResponse, Embeddings, JsonSchema, Stop, Usage};

pub struct OpenAi;

fn messages(req: &ChatRequest) -> Vec<Value> {
    let mut out = Vec::with_capacity(req.messages.len() + 1);
    if let Some(s) = &req.system {
        out.push(json!({"role": "system", "content": s}));
    }
    for m in &req.messages {
        if m.images.is_empty() {
            out.push(json!({"role": role(m.role), "content": m.text}));
        } else {
            let mut parts: Vec<Value> = m
                .images
                .iter()
                .map(|i| json!({"type": "image_url", "image_url": {"url": i.data_url()}}))
                .collect();
            parts.push(json!({"type": "text", "text": m.text}));
            out.push(json!({"role": role(m.role), "content": parts}));
        }
    }
    out
}

fn stop(finish: Option<&str>, refusal: bool) -> Stop {
    if refusal {
        return Stop::Refusal { category: None };
    }
    match finish {
        None | Some("stop" | "tool_calls" | "function_call" | "eos") => Stop::End,
        Some("length") => Stop::MaxTokens,
        Some("content_filter") => Stop::Refusal {
            category: Some("content_filter".into()),
        },
        Some(other) => Stop::Other(other.to_owned()),
    }
}

fn usage(v: &Value) -> Usage {
    Usage {
        input: u64_at(v, &["usage", "prompt_tokens"]),
        output: u64_at(v, &["usage", "completion_tokens"]),
    }
}

impl Protocol for OpenAi {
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
        let mut body = json!({
            "model": model,
            "messages": messages(req),
            "max_tokens": req.max_tokens,
            "stream": stream,
        });
        if stream {
            body["stream_options"] = json!({"include_usage": true});
        }
        if let Some(s) = schema {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {"name": s.name, "schema": s.schema, "strict": true},
            });
        }
        Ok(HttpReq {
            path: "/v1/chat/completions",
            body: Some(body),
        })
    }

    fn parse_chat(&self, body: &Value) -> Result<ChatResponse, AiError> {
        let choice = at(body, &["choices"])
            .and_then(Value::as_array)
            .and_then(|c| c.first())
            .ok_or_else(|| shape("no choices"))?;
        let refusal = str_at(choice, &["message", "refusal"]).is_some_and(|r| !r.is_empty());
        Ok(ChatResponse {
            text: str_at(choice, &["message", "content"])
                .unwrap_or_default()
                .to_owned(),
            model: str_at(body, &["model"]).unwrap_or_default().to_owned(),
            usage: usage(body),
            stop: stop(str_at(choice, &["finish_reason"]), refusal),
            json: None,
        })
    }

    fn stream_format(&self) -> StreamFormat {
        StreamFormat::Sse
    }

    fn stream_event(
        &self,
        st: &mut StreamState,
        _event: Option<&str>,
        data: &str,
    ) -> Result<Option<String>, AiError> {
        if data.trim() == "[DONE]" {
            st.done = true;
            return Ok(None);
        }
        let v: Value = serde_json::from_str(data).map_err(|_| shape("stream event"))?;
        if let Some(msg) = self.error_message(&v).filter(|_| v.get("error").is_some()) {
            return Err(AiError::Provider {
                status: 500,
                message: msg,
                retry_after: None,
            });
        }
        if let Some(m) = str_at(&v, &["model"]) {
            st.model = Some(m.to_owned());
        }
        if v.get("usage").is_some_and(Value::is_object) {
            st.usage = usage(&v);
        }
        let Some(choice) = at(&v, &["choices"])
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return Ok(None);
        };
        let refusal = str_at(choice, &["delta", "refusal"]).is_some_and(|r| !r.is_empty());
        if let Some(f) = str_at(choice, &["finish_reason"]) {
            st.stop = Some(stop(Some(f), refusal));
        } else if refusal {
            st.stop = Some(Stop::Refusal { category: None });
        }
        let text = str_at(choice, &["delta", "content"]).filter(|t| !t.is_empty());
        if let Some(t) = text {
            st.text.push_str(t);
        }
        Ok(text.map(str::to_owned))
    }

    fn embed(&self, model: &str, inputs: &[String]) -> Result<HttpReq, AiError> {
        Ok(HttpReq {
            path: "/v1/embeddings",
            body: Some(json!({"model": model, "input": inputs})),
        })
    }

    fn parse_embed(&self, body: &Value) -> Result<Embeddings, AiError> {
        let data = at(body, &["data"])
            .and_then(Value::as_array)
            .ok_or_else(|| shape("no data"))?;
        let mut items: Vec<(u64, &Value)> = data
            .iter()
            .enumerate()
            .map(|(i, d)| {
                (
                    d.get("index").and_then(Value::as_u64).unwrap_or(i as u64),
                    d,
                )
            })
            .collect();
        items.sort_by_key(|(i, _)| *i);
        let list: Vec<Value> = items
            .iter()
            .map(|(_, d)| d.get("embedding").cloned().unwrap_or(Value::Null))
            .collect();
        Ok(Embeddings {
            vectors: vectors(&list)?,
            model: str_at(body, &["model"]).unwrap_or_default().to_owned(),
            usage: Usage {
                input: u64_at(body, &["usage", "prompt_tokens"]),
                output: 0,
            },
        })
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
