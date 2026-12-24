use crate::redaction::{Label, Redacted, is_run_char};
use jiff::Timestamp;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// The first 16 bytes of the SHA-256 of an ID, by which the index tells
/// copies of what the ID names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Digest(pub [u8; 16]);

pub fn hash(bytes: &[u8]) -> Digest {
    Digest(sha256(bytes))
}

/// The first `N` bytes of a SHA-256.
pub fn sha256<const N: usize>(bytes: &[u8]) -> [u8; N] {
    *Sha256::digest(bytes)
        .first_chunk()
        .expect("a SHA-256 has 32 bytes")
}

/// The digest of a native ID, which the index stores instead of the ID.
pub fn native_id(v: &Value, key: &str) -> Option<Digest> {
    v.get(key)
        .and_then(Value::as_str)
        .map(|id| hash(id.as_bytes()))
}

pub fn string(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub fn label(v: &Value, key: &str) -> Option<Label> {
    v.get(key).and_then(Value::as_str).map(Label::new)
}

/// The ID a record gives itself.
pub fn record_id(v: &Value) -> Option<Digest> {
    native_id(v, "uuid").or_else(|| native_id(v, "id"))
}

/// The time a record states.
pub fn timestamp(v: &Value) -> Option<Timestamp> {
    v.get("timestamp")?.as_str()?.parse().ok()
}

/// A time as the index stores it: UTC, cut to whole milliseconds.
pub fn stored_time(time: Timestamp) -> String {
    format!("{time:.3}")
}

pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(m) => m
            .get("text")
            .or_else(|| m.get("content"))
            .map(text)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Claude and Pi message content: a string, or the text blocks of a block array.
pub fn message_text(content: &Value) -> String {
    if content.is_string() {
        return text(content);
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .map(text)
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn arguments(v: &Value) -> Value {
    if let Some(s) = v.as_str() {
        serde_json::from_str(s).unwrap_or_else(|_| v.clone())
    } else {
        v.clone()
    }
}

pub const OUTPUT_PREFIX_BYTES: usize = 2048;

/// The redacted prefix of a tool's output that the index stores, and whether
/// the output was longer.
pub fn output_prefix(output: &Value) -> (Option<Redacted>, bool) {
    let (mut redacted, mut truncated) = output_text(output, OUTPUT_PREFIX_BYTES);
    truncated |= redacted.truncate(OUTPUT_PREFIX_BYTES);
    ((!redacted.is_empty()).then_some(redacted), truncated)
}

/// The redacted text of a tool's output, read up to `limit` bytes, and whether
/// there was more.
pub fn output_text(output: &Value, limit: usize) -> (Redacted, bool) {
    fn append(v: &Value, text: &mut String, truncated: &mut bool, limit: usize) {
        if *truncated {
            return;
        }
        match v {
            Value::String(s) if !s.is_empty() => {
                if !text.is_empty() {
                    if text.len() == limit {
                        *truncated = true;
                        return;
                    }
                    text.push('\n');
                }
                let mut end = s.floor_char_boundary(limit - text.len());
                // Rule: docs/formats.md `prefix_run_boundary`.
                if s[end..].starts_with(is_run_char) {
                    end = s[..end].trim_end_matches(is_run_char).len();
                }
                text.push_str(&s[..end]);
                *truncated = end < s.len();
            }
            Value::Array(a) => {
                for v in a {
                    append(v, text, truncated, limit);
                    if *truncated {
                        break;
                    }
                }
            }
            Value::Object(m) => {
                if let Some(v) = m
                    .get("text")
                    .or_else(|| m.get("content"))
                    .or_else(|| m.get("output"))
                {
                    append(v, text, truncated, limit);
                } else {
                    append(&Value::String(v.to_string()), text, truncated, limit);
                }
            }
            _ => {}
        }
    }
    // Tool output and UTF-8 clipping: tests/it/output_prefix.rs::tool_output_prefix_is_bounded_and_raw_tail_remains_reachable.
    let mut text = String::new();
    let mut truncated = false;
    append(output, &mut text, &mut truncated, limit);
    (Redacted::new(&text), truncated)
}

// Pi thinkingSignature and opaque image/thinking blocks: tests/fixtures/opaque.jsonl.
pub fn record_without_opaque_blocks(bytes: &[u8]) -> serde_json::Result<Value> {
    use serde_json::value::RawValue;
    use std::collections::BTreeMap;
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return serde_json::from_slice(bytes);
    }
    let fields: BTreeMap<String, &RawValue> = serde_json::from_slice(bytes)?;
    let mut record = serde_json::Map::new();
    for (key, raw) in fields {
        let value = if key == "message" && raw.get().starts_with('{') {
            let fields: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
            let mut message = serde_json::Map::new();
            for (key, raw) in fields {
                let value = if key == "content" && raw.get().starts_with('[') {
                    let blocks: Vec<&RawValue> = serde_json::from_str(raw.get())?;
                    let mut content = Vec::with_capacity(blocks.len());
                    for raw in blocks {
                        let mut opaque = None;
                        if raw.get().starts_with('{') {
                            let fields: BTreeMap<String, &RawValue> =
                                serde_json::from_str(raw.get())?;
                            if let Some(raw_type) = fields.get("type")
                                && let Ok(typ) = serde_json::from_str::<String>(raw_type.get())
                                && matches!(typ.as_str(), "thinking" | "image" | "fallback")
                            {
                                opaque = Some(serde_json::json!({"type":typ}));
                            }
                        }
                        content.push(match opaque {
                            Some(v) => v,
                            None => serde_json::from_str(raw.get())?,
                        });
                    }
                    Value::Array(content)
                } else {
                    serde_json::from_str(raw.get())?
                };
                message.insert(key, value);
            }
            Value::Object(message)
        } else {
            serde_json::from_str(raw.get())?
        };
        record.insert(key, value);
    }
    Ok(Value::Object(record))
}
