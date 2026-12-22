use super::{Adapter, CommandField, Find, Records};
use crate::{
    model::{Item, Outcome, Route, SessionKind, State, Trigger, Usage},
    normalize::{
        Digest, arguments, hash, label, message_text, native_id, record_id, sha256, string, text,
    },
    outcomes::{Wording, starts_with_guard_reason},
    query::Role,
    redaction::Redacted,
};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: i64 = 1;

pub const PI: Adapter = Adapter {
    name: "pi",
    product: "Pi",
    level: "full",
    version: VERSION,
    roots: &[".pi/agent/sessions"],
    session: std::path::Path::file_stem,
    find: Find::Walk {
        not_session: |_| false,
    },
    record: crate::normalize::record_without_opaque_blocks,
    reader: super::reader::<Memory>,
    shells: &[("bash", CommandField::Line("command"))],
    links: &[],
    not_recorded: &[
        "events.exit_code",
        "events.synthetic",
        "request_passes.kind",
        "requests.cache_write_5m_tokens",
        "request_errors.http_status",
        "request_errors.code",
        "request_errors.retry_attempt",
        "compactions.trigger",
        "compactions.tokens_after",
        "compactions.request_id",
    ],
    directories: None,
};

pub const WORDING: Wording = Wording {
    // Rule: docs/formats.md `pi_blocked_default`.
    blocked: Some("Tool execution was blocked"),
    line: |line, leading| {
        (leading && starts_with_guard_reason(line) && !line.contains('"')).then_some("guard")
    },
};

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    /// The latest entry that called tools, as the hash of its record ID,
    /// which scopes the call IDs of the results after it. Rule:
    /// docs/formats.md `native_call_identity`.
    tool_record: Option<String>,
}

impl Records for Memory {
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
        match v["type"].as_str().unwrap_or("") {
            "session" => {
                if !s.identified {
                    if let Some(id) = label(v, "id") {
                        s.session_id = id;
                    }
                    if let Some(cwd) = label(v, "cwd") {
                        s.cwd = cwd;
                    }
                    s.parent_id = label(v, "parentSession");
                    // Rule: docs/formats.md `session_kind`.
                    s.session_kind = SessionKind::Main;
                    s.identified = true;
                }
                Vec::new()
            }
            "model_change" => {
                // Pi model changes precede messages: tests/fixtures/pi.jsonl.
                s.model = label(v, "modelId");
                Vec::new()
            }
            "message" => message(v, s, self),
            "compaction" => vec![Item::Compaction {
                id: record_id(v),
                trigger: Trigger::Unknown,
                before: v["tokensBefore"].as_i64(),
                after: None,
                request: None,
            }],
            // A `usage` entry is a cache warm-up's, not a request's: docs/formats.md
            // `pi_request_usage`.
            _ => Vec::new(),
        }
    }
}

fn message(v: &Value, s: &mut State, memory: &mut Memory) -> Vec<Item> {
    let m = &v["message"];
    let role = m["role"].as_str().unwrap_or("unknown");
    let model = label(m, "model");
    if let Some(model) = &model {
        s.model = Some(model.clone());
    }
    if role == "toolResult" {
        return vec![tool_result(v, m, memory)];
    }
    let mut items = Vec::new();
    // Pi empty replies: tests/it/messages.rs::pi_empty_response_and_explicit_message_model_override.
    if role == "assistant" || role == "user" || role == "system" {
        let mut body = message_text(&m["content"]);
        // Pi system sections: tests/fixtures/pi-sections.jsonl.
        if let Some(sections) = m["sections"].as_object() {
            for section in sections.values().map(text).filter(|s| !s.is_empty()) {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&section);
            }
        }
        // Pi request failures: tests/fixtures/usage-pi.jsonl.
        if let Some(error) = string(m, "errorMessage") {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&error);
        }
        let id = native_id(v, "id");
        if !body.is_empty() {
            items.push(Item::Message {
                role: Role::from_str(role, false).unwrap_or(Role::Unknown),
                synthetic: false,
                text: Redacted::new(&body),
                truncated: false,
                id,
                model,
            });
        }
        // Pi request usage: tests/fixtures/usage-pi.jsonl.
        if role == "assistant" {
            let route = label(m, "provider").map(|value| Route {
                value,
                source: "message.provider",
            });
            if m["stopReason"] == "error" {
                items.push(Item::RequestError {
                    id,
                    source: "stop_reason",
                    http_status: None,
                    code: None,
                    retry_attempt: None,
                    route: route.clone(),
                });
            }
            if let Some(usage) = usage(&m["usage"]) {
                items.push(Item::Request {
                    id,
                    finished: true,
                    route,
                    usage,
                    passes: Vec::new(),
                });
            }
        }
    }
    for (i, b) in m["content"].as_array().into_iter().flatten().enumerate() {
        if b["type"] == "toolCall" {
            items.push(tool_call(v, i, b, memory));
        }
    }
    items
}

fn tool_result(v: &Value, m: &Value, memory: &Memory) -> Item {
    let flag = m.get("isError").and_then(Value::as_bool).map(|v| !v);
    Item::Result {
        call: call_id(memory, m, "toolCallId"),
        id: native_id(v, "id"),
        tool: label(m, "toolName"),
        output: m["content"].clone(),
        outcome: Some(Outcome::flag(flag)),
        denials: crate::outcomes::flagged_result(flag, &m["content"], &WORDING),
    }
}

fn tool_call(v: &Value, block: usize, b: &Value, memory: &mut Memory) -> Item {
    memory.tool_record = string(v, "id").map(|id| hex::encode(sha256::<32>(id.as_bytes())));
    Item::Call {
        tool: label(b, "name").unwrap_or_default(),
        input: arguments(&b["arguments"]),
        sites: None,
        call: call_id(memory, b, "id"),
        // Pi call IDs are too short to identify a call across
        // sessions. Rule: docs/formats.md `native_call_identity`.
        id: string(v, "id").map(|id| hash(format!("{id}:{block}").as_bytes())),
        server: false,
    }
}

/// Pi call IDs repeat across the entries of one session, so a call ID is
/// scoped by the record of the entry that made the call. Rule:
/// docs/formats.md `native_call_identity`.
fn call_id(memory: &Memory, v: &Value, key: &str) -> Option<Digest> {
    let record = memory.tool_record.as_ref()?;
    Some(hash(format!("{record}:{}", string(v, key)?).as_bytes()))
}

fn usage(u: &Value) -> Option<Usage> {
    let n = |key: &str| u.get(key).and_then(Value::as_i64);
    Some(Usage {
        input: n("input")?,
        output: n("output")?,
        cache_read: n("cacheRead"),
        cache_write: n("cacheWrite"),
        cache_write_5m: None,
        cache_write_1h: n("cacheWrite1h"),
        reasoning: n("reasoning"),
    })
}
