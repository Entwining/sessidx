use super::{Adapter, CommandField, Records};
use crate::{
    model::{Compaction, Event, EventKind, Request, Route, SessionKind, State, Usage},
    normalize::{arguments, label, native_id, text, timestamp},
    redaction::{Label, Redacted},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: i64 = 2;

pub const CODEX: Adapter = Adapter {
    name: "codex",
    version: VERSION,
    roots: &[".codex/sessions", ".codex/archived_sessions"],
    not_session: |_| false,
    record: |line| serde_json::from_slice(line),
    reader: super::reader::<Memory>,
    shells: &[
        ("exec_command", CommandField::Line("cmd")),
        ("shell_command", CommandField::Line("command")),
        ("shell", CommandField::Words("command")),
    ],
    links: &["codex://threads/"],
};

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    /// Whether this rollout has written a `token_usage_record`, and the
    /// running total of its last `token_count`. Rule: docs/formats.md
    /// `codex_token_count_request`.
    usage_records: bool,
    total_tokens: Option<i64>,
    /// The provider this rollout's own header names. Rule: docs/formats.md
    /// `request_route`.
    provider: Option<Label>,
    /// Whether this rollout's own header makes it the automatic reviewer's
    /// thread. Rule: docs/formats.md `codex_review_quote`.
    review: bool,
    /// Whether that thread's last request left a quoted transcript open.
    quoting: bool,
}

impl Memory {
    /// Of a review thread's user message that holds quoted conversation, what
    /// is stored: the framing part of one that opens a transcript, and nothing
    /// of one that only continues it. Rule: docs/formats.md
    /// `codex_review_quote`.
    fn quotation<'a>(&mut self, content: &'a Value) -> Option<Option<&'a Value>> {
        let continued = self.quoting;
        let mut opens = false;
        for part in content.as_array().into_iter().flatten() {
            let marker = part["text"]
                .as_str()
                .and_then(|t| t.strip_prefix(">>> TRANSCRIPT "));
            match marker.map(str::trim_end) {
                Some("START" | "DELTA START") => (opens, self.quoting) = (true, true),
                Some("END" | "DELTA END") => self.quoting = false,
                _ => {}
            }
        }
        if opens {
            Some(Some(&content[0]))
        } else {
            continued.then_some(None)
        }
    }
}

impl Records for Memory {
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Event> {
        let p = &v["payload"];
        match v["type"].as_str().unwrap_or("") {
            "session_meta" => {
                session_meta(p, s, self);
                Vec::new()
            }
            "turn_context" => {
                // Codex models are turn-scoped: tests/fixtures/codex.jsonl.
                if let Some(model) = label(p, "model") {
                    s.model = Some(model);
                    s.model_source = "turn_context.model".into();
                }
                Vec::new()
            }
            "response_item" => response_item(v, p, self),
            // Codex request usage: tests/fixtures/usage-codex.jsonl.
            "token_usage_record" => {
                self.usage_records = true;
                vec![usage_record(v, p, self)]
            }
            // A running total that moved is a request, until the rollout writes a
            // record per request. Rule: docs/formats.md `codex_token_count_request`.
            "event_msg" if p["type"] == "token_count" && !self.usage_records => {
                let mut e = Event::context(v);
                let info = &p["info"];
                let total = info
                    .pointer("/total_token_usage/total_tokens")
                    .and_then(Value::as_i64);
                if total.is_some() && total != self.total_tokens {
                    self.total_tokens = total;
                    e.request = request(&info["last_token_usage"], self);
                }
                vec![e]
            }
            // A window ID that repeats in another rollout is a copy. The usage
            // record it embeds is one more record of its response. Rule:
            // docs/formats.md `codex_compaction_request`.
            "compacted" => {
                let mut e = Event::context(v);
                e.native_id = native_id(p, "window_id");
                e.compaction = Some(Compaction {
                    trigger: "unknown",
                    pre_tokens: None,
                    post_tokens: None,
                    summary: None,
                    request_id: native_id(p, "compaction_response_id"),
                });
                let mut events = vec![e];
                if let Some(record) = p.get("latest_token_usage_record").filter(|r| r.is_object()) {
                    events.push(usage_record(v, record, self));
                }
                events
            }
            _ => Vec::new(),
        }
    }
}

fn session_meta(p: &Value, s: &mut State, m: &mut Memory) {
    if !s.identified {
        if let Some(id) = label(p, "id") {
            s.session_id = id;
        }
        if let Some(cwd) = label(p, "cwd") {
            s.cwd = cwd;
        }
        m.provider = label(p, "model_provider");
        m.review = p.pointer("/source/subagent/other").and_then(Value::as_str) == Some("guardian");
        // Rule: docs/formats.md `codex_parent`.
        s.parent_id = label(p, "parent_thread_id")
            .or_else(|| label(p, "forked_from_id"))
            .or_else(|| {
                p.pointer("/source/subagent/thread_spawn/parent_thread_id")
                    .and_then(Value::as_str)
                    .map(Label::new)
            });
        // A client name (cli, exec, vscode) starts a thread; a
        // subagent object spawns one from another thread.
        s.session_kind = match p.get("source") {
            Some(Value::String(_)) => SessionKind::Main,
            Some(source) if source.get("subagent").is_some() => SessionKind::Subagent,
            _ => SessionKind::Unknown,
        };
        s.session_kind_source = "session_meta.source".into();
        s.identified = true;
    }
}

fn response_item(v: &Value, p: &Value, m: &mut Memory) -> Vec<Event> {
    let typ = p["type"].as_str().unwrap_or("");
    let mut e = match typ {
        "message" => {
            let role = p["role"].as_str().unwrap_or("unknown");
            let mut e = Event::new(role, EventKind::Message, "payload.role");
            e.kind_source = "payload.type";
            let content = &p["content"];
            let quotation = (m.review && role == "user")
                .then(|| m.quotation(content))
                .flatten();
            e.text_truncated = quotation.is_some();
            e.text = quotation
                .unwrap_or(Some(content))
                .map(|stored| Redacted::new(&text(stored)));
            e
        }
        "function_call" | "custom_tool_call" | "tool_search_call" => {
            let mut e = Event::new("assistant", EventKind::ToolCall, "payload.type");
            e.tool = label(p, "name")
                .or_else(|| (typ == "tool_search_call").then(|| Label::new("tool_search")));
            e.call_id = native_id(p, "call_id");
            let args = arguments(
                p.get("arguments")
                    .or_else(|| p.get("input"))
                    .unwrap_or(&Value::Null),
            );
            e.command = e.tool.as_deref().and_then(|t| CODEX.command(t, &args));
            if matches!(e.tool.as_deref(), Some("exec")) {
                e.sites = args
                    .as_str()
                    .map(crate::code_mode::sites)
                    .unwrap_or_else(|| {
                        vec![crate::shell::Site {
                            program: None,
                            argv: Vec::new(),
                            parsed: false,
                        }]
                    });
            }
            e.text = Some(Redacted::new(&args.to_string()));
            e
        }
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => {
            let mut e = Event::new("tool", EventKind::ToolResult, "payload.type");
            e.call_id = native_id(p, "call_id");
            // Codex text and structured outcomes: tests/fixtures/outcomes.jsonl.
            crate::outcomes::script_result(&mut e, &p["output"]);
            crate::normalize::output_prefix(&mut e, &p["output"]);
            e
        }
        "agent_message" => {
            let mut e = Event::new(
                p["role"].as_str().unwrap_or("unknown"),
                EventKind::Communication,
                "payload.type",
            );
            e.text = Some(Redacted::new(&text(&p["content"])));
            e
        }
        _ => return Vec::new(),
    };
    e.ts = timestamp(v);
    e.native_id = native_id(p, "id").or_else(|| e.call_id.clone());
    vec![e]
}

/// The event of a `token_usage_record` payload, wherever it is written.
fn usage_record(v: &Value, record: &Value, m: &Memory) -> Event {
    let mut e = Event::context(v);
    e.native_id = native_id(record, "response_id");
    e.request = request(&record["usage"], m);
    e
}

/// A request with the tokens a Codex usage object states, sent to the
/// provider of the rollout's header.
fn request(u: &Value, m: &Memory) -> Option<Request> {
    Some(Request {
        finished: true,
        stop_reason: None,
        route: m.provider.clone().map(|value| Route {
            value,
            source: "session_meta.model_provider",
        }),
        usage: usage(u)?,
        passes: Vec::new(),
    })
}

/// The tokens a Codex `usage` or `last_token_usage` object states, whose
/// `input_tokens` include the cached and cache-written ones. Rule:
/// docs/formats.md `usage_columns`.
fn usage(u: &Value) -> Option<Usage> {
    let n = |key: &str| u.get(key).and_then(Value::as_i64);
    let cache_read = n("cached_input_tokens");
    let cache_write = n("cache_write_input_tokens");
    Some(Usage {
        input: n("input_tokens")? - cache_read.unwrap_or(0) - cache_write.unwrap_or(0),
        output: n("output_tokens")?,
        cache_read,
        cache_write,
        cache_write_5m: None,
        cache_write_1h: None,
        reasoning: n("reasoning_output_tokens"),
    })
}
