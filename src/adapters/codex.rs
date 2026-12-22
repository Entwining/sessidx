use super::{Adapter, CommandField, Records};
use crate::{
    model::{Compaction, Denial, Event, EventKind, Request, Route, SessionKind, State, Usage},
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
            if let Some(source) = own_message(&p["output"]).and_then(rejection) {
                reject(&mut e, source);
            }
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

/// The message of a result that Codex wrote in place of what a call would
/// have returned: the whole output, what follows a tool's timing header when
/// nothing else does, or the error that stopped a script, which Codex appends
/// as the last item. What a command or a script printed is not.
/// Rule: docs/formats.md `codex_rejection_position`.
fn own_message(output: &Value) -> Option<&str> {
    let (first, rest) = match output {
        Value::String(s) => (s.as_str(), &[][..]),
        Value::Array(items) => (items.first()?["text"].as_str()?, items.get(1..)?),
        _ => return None,
    };
    let mut lines = first.splitn(3, '\n');
    let header = lines.next()?;
    let timed = header.starts_with("Wall time") && lines.next() == Some("Output:");
    if timed {
        match (lines.next().filter(|message| !message.is_empty()), rest) {
            (Some(message), []) => Some(message),
            (None, [item]) => item["text"].as_str(),
            _ => None,
        }
    } else if header == "Script failed" {
        rest.last()?["text"].as_str()?.strip_prefix("Script error:")
    } else {
        matches!(output, Value::String(_)).then_some(first)
    }
}

/// Replies in which Codex says that it did not run a call, as Codex 0.178.0
/// words them: these are the whole reply.
const REPLIES: &[(&str, &[&str])] = &[
    (
        "classifier",
        &["automatic approval review denied the action"],
    ),
    (
        "classifier_unavailable",
        &[
            "automatic approval review did not complete",
            "automatic approval review could not prepare the action",
            "automatic approval review could not complete",
            "automatic approval review cannot access the terminal's environment; select it before retrying",
            "automatic approval review cannot access the request's environment",
            "automatic approval review returned an unsupported decision",
            "terminal input and permission details are too large to review safely; use a smaller input or start a new terminal with fewer grants",
        ],
    ),
    (
        "permission_rule",
        &[
            "patch rejected: writing outside of the project; rejected by user approval settings",
            "patch rejected: writing is blocked by read-only sandbox; rejected by user approval settings",
            "approval required by policy, but AskForApproval is set to Never",
            "approval required by policy, but AskForApproval::Granular.sandbox_approval is false",
            "approval required by policy rule, but AskForApproval::Granular.rules is false",
            "approval policy disallowed sandbox approval prompt",
            "Managed command policy requires human approval, but this session requires automatic review.",
            "Managed command policy requires a one-time human approval.",
            "rm -f style commands are not permitted. Use a safer approach",
            "MCP tool call requires approval, but approval policy is never",
            "MCP tool call blocked by app configuration",
            "MCP tool approval via request_user_input requires the root thread. Ask the parent agent to handle this request. Do not retry the blocked action until the parent confirms the blocker is resolved.",
        ],
    ),
    (
        "user_rejected",
        &[
            "rejected by user",
            "exec command rejected by user",
            "patch rejected by user",
            "user rejected MCP tool call",
            "user cancelled MCP tool call",
            "MCP tool call cancelled: interactive approval is unavailable in exec mode",
        ],
    ),
];

/// Replies whose end varies, by how they begin.
const OPENINGS: &[(&str, &str)] = &[
    (
        "classifier",
        "This action was rejected due to unacceptable risk.",
    ),
    (
        "classifier_unavailable",
        "The automatic permission approval review did not finish",
    ),
    (
        "classifier_unavailable",
        "Automatic approval review failed: ",
    ),
    (
        "classifier_unavailable",
        "Guardian V3 could not prepare the evidence for this action: ",
    ),
    (
        "classifier_unavailable",
        "could not prepare approval action: ",
    ),
];

/// The channel of a message in which Codex says that it did not run a call.
/// Rules: docs/formats.md `codex_reviewer_rejection`,
/// `codex_review_undecided`, `codex_user_rejection` and
/// `codex_policy_rejection`.
pub(crate) fn rejection(message: &str) -> Option<&'static str> {
    const FRAME: &str = "CreateProcess { message: \"Rejected(\\\"";
    let message = message.trim();
    // The shell tool returns the rejection inside the error that stopped it,
    // after naming the command in older releases.
    let framed = message
        .strip_prefix("exec_command failed")
        .and_then(|rest| match rest.strip_prefix(" for `") {
            Some(named) => named.split_once(&format!("`: {FRAME}")).map(|(_, r)| r),
            None => rest.strip_prefix(": ")?.strip_prefix(FRAME),
        });
    let reason = match framed {
        Some(framed) => framed.strip_suffix("\\\")\" }").unwrap_or(framed),
        None => message
            .strip_prefix("write_stdin rejected: ")
            .unwrap_or(message),
    };
    let reply = REPLIES
        .iter()
        .find(|(_, replies)| replies.contains(&reason))
        .map(|(source, _)| *source);
    let opening = || {
        OPENINGS
            .iter()
            .find(|(_, head)| reason.starts_with(head))
            .map(|(source, _)| *source)
    };
    // These two name what they refuse in the middle: the approval policy, and
    // the command that a policy rule forbids.
    let policy = || {
        (reason.starts_with("approval policy is ") && reason.contains("; reject command "))
            || (framed.is_some() && reason.starts_with('`') && reason.contains("` rejected: "))
    };
    reply
        .or_else(opening)
        .or_else(|| policy().then_some("permission_rule"))
}

/// Records one rejection of a result, once for each channel.
pub(crate) fn reject(e: &mut Event, source: &'static str) {
    let denial = Denial::channel(source);
    if !e.denials.contains(&denial) {
        e.denials.push(denial);
    }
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
