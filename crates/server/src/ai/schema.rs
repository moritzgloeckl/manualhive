//! Model output is untrusted: every JSON answer is extracted and checked
//! here against the schema it was asked for, whether or not the provider
//! constrained it.
//!
//! The validator covers the JSON-schema subset our prompts use: `type`
//! (one or a list), `properties`, `required`, `additionalProperties:
//! false`, `items`, `enum`, `const`, `minLength`/`maxLength`,
//! `minItems`/`maxItems`, `minimum`/`maximum`. Unknown keywords are
//! ignored.

use serde_json::Value;

/// Most nesting the validator follows (schemas are ours; answers are not).
const MAX_DEPTH: usize = 32;

/// The JSON value in a model's answer: the whole text, or the text inside
/// a Markdown code fence, or the first `{…}` / `[…]` span.
pub fn extract(text: &str) -> Result<Value, String> {
    let t = text.trim();
    if let Ok(v) = serde_json::from_str(t) {
        return Ok(v);
    }
    if let Some(start) = t.find("```") {
        let rest = &t[start + 3..];
        let rest = rest.strip_prefix("json").unwrap_or(rest);
        if let Some(end) = rest.find("```")
            && let Ok(v) = serde_json::from_str(rest[..end].trim())
        {
            return Ok(v);
        }
    }
    for (open, close) in [('{', '}'), ('[', ']')] {
        if let (Some(a), Some(b)) = (t.find(open), t.rfind(close))
            && a < b
            && let Ok(v) = serde_json::from_str(&t[a..=b])
        {
            return Ok(v);
        }
    }
    Err("the answer is not JSON".into())
}

/// Checks `value` against `schema`; the error names the first problem with
/// its path (`$.items[2].code`).
pub fn validate(schema: &Value, value: &Value) -> Result<(), String> {
    check(schema, value, "$", 0)
}

fn type_ok(t: &str, v: &Value) -> bool {
    match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => true,
    }
}

fn check(schema: &Value, v: &Value, path: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("{path}: nested too deeply"));
    }
    let Some(s) = schema.as_object() else {
        return Ok(());
    };
    match s.get("type") {
        Some(Value::String(t)) if !type_ok(t, v) => {
            return Err(format!("{path}: expected {t}"));
        }
        Some(Value::Array(ts)) if !ts.iter().filter_map(Value::as_str).any(|t| type_ok(t, v)) => {
            return Err(format!("{path}: unexpected type"));
        }
        _ => {}
    }
    if let Some(allowed) = s.get("enum").and_then(Value::as_array)
        && !allowed.contains(v)
    {
        return Err(format!("{path}: not one of the allowed values"));
    }
    if let Some(c) = s.get("const")
        && c != v
    {
        return Err(format!("{path}: not the expected value"));
    }
    if let Some(text) = v.as_str() {
        let n = text.chars().count() as u64;
        if s.get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| n < m)
        {
            return Err(format!("{path}: too short"));
        }
        if s.get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| n > m)
        {
            return Err(format!("{path}: too long"));
        }
    }
    if let Some(x) = v.as_f64() {
        if s.get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|m| x < m)
        {
            return Err(format!("{path}: below the minimum"));
        }
        if s.get("maximum")
            .and_then(Value::as_f64)
            .is_some_and(|m| x > m)
        {
            return Err(format!("{path}: above the maximum"));
        }
    }
    if let Some(items) = v.as_array() {
        let n = items.len() as u64;
        if s.get("minItems")
            .and_then(Value::as_u64)
            .is_some_and(|m| n < m)
        {
            return Err(format!("{path}: too few items"));
        }
        if s.get("maxItems")
            .and_then(Value::as_u64)
            .is_some_and(|m| n > m)
        {
            return Err(format!("{path}: too many items"));
        }
        if let Some(item) = s.get("items") {
            for (i, x) in items.iter().enumerate() {
                check(item, x, &format!("{path}[{i}]"), depth + 1)?;
            }
        }
    }
    if let Some(obj) = v.as_object() {
        let props = s.get("properties").and_then(Value::as_object);
        if let Some(req) = s.get("required").and_then(Value::as_array) {
            for k in req.iter().filter_map(Value::as_str) {
                if !obj.contains_key(k) {
                    return Err(format!("{path}: missing \"{k}\""));
                }
            }
        }
        for (k, x) in obj {
            match props.and_then(|p| p.get(k)) {
                Some(sub) => check(sub, x, &format!("{path}.{k}"), depth + 1)?,
                None => match s.get("additionalProperties") {
                    Some(Value::Bool(false)) => {
                        return Err(format!("{path}: unexpected \"{k}\""));
                    }
                    Some(extra @ Value::Object(_)) => {
                        check(extra, x, &format!("{path}.{k}"), depth + 1)?;
                    }
                    _ => {}
                },
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "summary": {"type": "string", "minLength": 1, "maxLength": 50},
                "codes": {"type": "array", "items": {"type": "string"}, "maxItems": 3},
                "lang": {"enum": ["de", "en"]},
                "pages": {"type": "integer", "minimum": 1}
            },
            "required": ["summary", "codes"],
            "additionalProperties": false
        })
    }

    #[test]
    fn validates_the_subset() {
        let s = schema();
        assert!(
            validate(
                &s,
                &json!({"summary": "ok", "codes": ["E24"], "lang": "de"})
            )
            .is_ok()
        );
        for (bad, why) in [
            (json!({"codes": []}), "missing \"summary\""),
            (json!({"summary": "", "codes": []}), "too short"),
            (
                json!({"summary": "x", "codes": [1]}),
                "$.codes[0]: expected string",
            ),
            (
                json!({"summary": "x", "codes": [], "x": 1}),
                "unexpected \"x\"",
            ),
            (
                json!({"summary": "x", "codes": ["a", "b", "c", "d"]}),
                "too many",
            ),
            (
                json!({"summary": "x", "codes": [], "lang": "fr"}),
                "allowed",
            ),
            (json!({"summary": "x", "codes": [], "pages": 0}), "minimum"),
            (
                json!({"summary": "x", "codes": [], "pages": 1.5}),
                "expected integer",
            ),
            (json!(["x"]), "expected object"),
        ] {
            let err = validate(&s, &bad).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn extracts_json_from_chatty_answers() {
        assert_eq!(extract(" {\"a\":1} ").unwrap(), json!({"a": 1}));
        assert_eq!(
            extract("Sure!\n```json\n{\"a\": [1]}\n```\nDone.").unwrap(),
            json!({"a": [1]})
        );
        assert_eq!(
            extract("Here you go: {\"a\": 2} hope it helps").unwrap(),
            json!({"a": 2})
        );
        assert!(extract("no json here").is_err());
        assert!(extract("{broken").is_err());
    }
}
