use super::{Adapter, CommandField, Find, Records};
use crate::{
    model::{Denial, Item, Outcome, Pass, Route, SessionKind, State, Trigger, Usage},
    normalize::{arguments, hash, label, message_text, native_id, record_id},
    outcomes::Wording,
    query::Role,
    redaction::{Label, Redacted},
};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

pub const VERSION: i64 = 2;

pub const CLAUDE: Adapter = Adapter {
    name: "claude",
    product: "Claude Code",
    level: "full",
    version: VERSION,
    roots: &[".claude/projects"],
    session: std::path::Path::file_stem,
    find: Find::Walk {
        not_session: workflow_journal,
    },
    record: crate::normalize::record_without_opaque_blocks,
    reader: super::reader::<Memory>,
    shells: &[
        ("Bash", CommandField::Line("command")),
        ("bash", CommandField::Line("command")),
    ],
    links: &[],
    not_recorded: &["events.exit_code", "compactions.request_id"],
    directories: None,
};

pub const WORDING: Wording = Wording {
    blocked: None,
    line: |line, _| {
        (line
            .strip_prefix("Error: ")
            .unwrap_or(line)
            .starts_with("Permission to use ")
            && line.contains("denied"))
        .then_some("native_denial")
    },
};

/// How the two texts start that Claude Code gives a subagent as its task.
const TASK_WRAPPERS: [&str; 2] = ["<teammate-message", "Base directory for this skill:"];

/// How a message from another agent starts in a record that names no origin.
const AGENT_WRAPPERS: [&str; 2] = [
    "<teammate-message",
    "Another Claude session sent a message:",
];

/// How the other texts start that Claude Code writes into the user's role
/// without another sign, and that nobody's words follow.
const WRAPPERS: [&str; 6] = [
    "[Request interrupted by user",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<bash-stdout>",
    "<task-notification>",
    "Base directory for this skill:",
];

/// Claude Code writes a workflow run's journal of agent starts and results
/// beside its agents' transcripts; it is not a session. Rule: docs/formats.md
/// `claude_workflow_journal`.
fn workflow_journal(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "journal.jsonl")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|n| n == "workflows")
}

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    /// Whether a user-role message of this transcript has been read: the
    /// first one of a subagent can be its task. Rule: docs/formats.md
    /// `claude_synthetic`.
    prompted: bool,
}

impl Records for Memory {
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
        identify(v, s);
        let typ = v.get("type").and_then(Value::as_str).unwrap_or("");
        // Claude diagnostic attachments: tests/fixtures/output-prefix.json.
        if typ == "attachment"
            && v.pointer("/attachment/type").and_then(Value::as_str) == Some("diagnostics")
            && let Some(output) = diagnostics(v)
        {
            return vec![output];
        }
        if typ == "attachment"
            && let Some(text) = queued(v)
        {
            return vec![text];
        }
        // Claude compaction boundaries: tests/fixtures/usage-claude.jsonl.
        if typ == "system" && v["subtype"] == "compact_boundary" {
            let metadata = &v["compactMetadata"];
            return vec![Item::Compaction {
                id: record_id(v),
                trigger: match metadata["trigger"].as_str() {
                    Some("auto") => Trigger::Auto,
                    Some("manual") => Trigger::Manual,
                    _ => Trigger::Unknown,
                },
                before: metadata["preTokens"].as_i64(),
                after: metadata["postTokens"].as_i64(),
                request: None,
            }];
        }
        // An attempt Claude Code retries: tests/fixtures/usage-claude.jsonl.
        if typ == "system" && v["subtype"] == "api_error" {
            return vec![Item::RequestError {
                id: record_id(v),
                source: "api_error",
                http_status: v.pointer("/error/status").and_then(Value::as_i64),
                code: v
                    .pointer("/error/cause/code")
                    .and_then(Value::as_str)
                    .map(Label::new),
                retry_attempt: v["retryAttempt"].as_i64(),
                route: id_route(v.pointer("/error/requestId"), "error.requestId"),
            }];
        }
        if !matches!(typ, "user" | "assistant") {
            return Vec::new();
        }
        let m = &v["message"];
        // Claude model fields and synthetic errors: tests/fixtures/claude.jsonl.
        let model = label(m, "model");
        if let Some(model) = model.as_ref().filter(|m| &***m != "<synthetic>") {
            s.model = Some(model.clone());
        }
        let content = &m["content"];
        // Claude fragments, empty replies, and compaction: tests/fixtures/structure.jsonl.
        if v.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
            return Vec::new();
        }
        let mut items = message(v, typ, model.as_ref());
        if let Some(item) = items.first_mut()
            && let Item::Message {
                role: Role::User,
                synthetic,
                text,
                id,
                ..
            } = item
        {
            let first_of_subagent = s.session_kind == SessionKind::Subagent && !self.prompted;
            self.prompted = true;
            match author(v, text, first_of_subagent) {
                Author::Unmarked => {}
                Author::Program => *synthetic = true,
                Author::Agent => {
                    *item = Item::Communication {
                        text: text.clone(),
                        id: *id,
                    }
                }
            }
        }
        for b in content.as_array().into_iter().flatten() {
            let bt = b["type"].as_str().unwrap_or("");
            items.push(match bt {
                "tool_use" | "server_tool_use" => tool_use(b, bt),
                "tool_result" | "advisor_tool_result" => tool_result(v, b, bt),
                _ => continue,
            });
        }
        items
    }
}

fn identify(v: &Value, s: &mut State) {
    // A subagent's records carry its agentId; a main transcript is named after
    // its session ID, which the indexer already holds. Until the first such
    // record, a resumed transcript holds history copied from another session.
    let agent_id = label(v, "agentId");
    let session_id = label(v, "sessionId");
    if !s.identified {
        if let Some(agent_id) = &agent_id {
            s.session_id = agent_id.clone();
            s.session_kind = SessionKind::Subagent;
            s.identified = true;
        } else if session_id.as_ref() == Some(&s.session_id) {
            s.identified = true;
        }
    }
    // A subagent's records carry its parent's session ID, though its first
    // record can omit it.
    if s.session_kind == SessionKind::Subagent && s.parent_id.is_none() {
        s.parent_id = session_id.clone();
    }
    // A main transcript's own records carry its session ID and no agent's ID.
    let own = match s.session_kind {
        SessionKind::Subagent => agent_id,
        SessionKind::Main | SessionKind::Unknown => {
            session_id.filter(|_| v.get("agentId").is_none())
        }
    };
    if own.as_ref() == Some(&s.session_id) {
        if s.session_kind == SessionKind::Unknown
            && let Some(sidechain) = v.get("isSidechain").and_then(Value::as_bool)
        {
            s.session_kind = if sidechain {
                SessionKind::Subagent
            } else {
                SessionKind::Main
            };
        }
        if s.cwd.is_empty()
            && let Some(cwd) = label(v, "cwd")
        {
            s.cwd = cwd;
        }
    }
}

fn diagnostics(v: &Value) -> Option<Item> {
    let messages: Vec<Value> = v
        .pointer("/attachment/files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|f| f["diagnostics"].as_array().into_iter().flatten())
        .filter_map(|d| {
            let message = d
                .get("message")?
                .as_str()
                .filter(|s| !s.trim().is_empty())?;
            let source = d
                .get("source")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            Some(Value::String(
                source
                    .map(|s| format!("{s}: {message}"))
                    .unwrap_or_else(|| message.into()),
            ))
        })
        .collect();
    (!messages.is_empty()).then(|| Item::Output {
        output: Value::Array(messages),
        id: native_id(v, "uuid"),
    })
}

/// A prompt of the user or a message of another agent that arrived while the
/// agent was busy. Rules: docs/formats.md `claude_queued_prompt` and
/// `claude_agent_message`.
fn queued(v: &Value) -> Option<Item> {
    let a = &v["attachment"];
    if a["type"] != "queued_command" {
        return None;
    }
    let text = message_text(&a["prompt"]);
    if text.is_empty() {
        return None;
    }
    let text = Redacted::new(&text);
    let id = native_id(a, "source_uuid").or_else(|| native_id(v, "uuid"));
    match stated_author(&a["origin"]) {
        Some(Author::Agent) => Some(Item::Communication { text, id }),
        None | Some(Author::Unmarked) if a["commandMode"] == "prompt" => Some(Item::Message {
            role: Role::User,
            synthetic: false,
            text,
            truncated: false,
            id,
            model: None,
        }),
        _ => None,
    }
}

/// The text of a `user` or `assistant` record, and the request and error its
/// message states.
fn message(v: &Value, typ: &str, model: Option<&Label>) -> Vec<Item> {
    let m = &v["message"];
    let reply = (typ == "assistant").then(|| m["id"].as_str()).flatten();
    let id = reply
        .map(|id| hash(id.as_bytes()))
        .or_else(|| native_id(v, "uuid"));
    let mut items = Vec::new();
    let text = message_text(&m["content"]);
    if !text.is_empty() {
        items.push(Item::Message {
            role: Role::from_str(m.get("role").and_then(Value::as_str).unwrap_or(typ), false)
                .unwrap_or(Role::Unknown),
            synthetic: false,
            text: Redacted::new(&text),
            truncated: false,
            // Rule: docs/formats.md `claude_fragment_id`.
            id: reply.map_or(id, |id| Some(hash(format!("{id}\0{text}").as_bytes()))),
            model: model.cloned(),
        });
    }
    // Claude request usage and failures: tests/fixtures/usage-claude.jsonl.
    if model.map(|m| &**m) != Some("<synthetic>") {
        if let Some(top) = usage(&m["usage"]) {
            items.push(Item::Request {
                id,
                finished: !m["stop_reason"].is_null(),
                route: id_route(m.get("id"), "message.id"),
                usage: top,
                // One pass is the request itself; a pass list that does not
                // parse whole is not partly counted.
                passes: m
                    .pointer("/usage/iterations")
                    .and_then(Value::as_array)
                    .filter(|passes| passes.len() > 1)
                    .and_then(|passes| {
                        passes
                            .iter()
                            .map(|p| {
                                Some(Pass {
                                    kind: label(p, "type")?,
                                    model: label(p, "model").or_else(|| model.cloned()),
                                    usage: usage(p)?,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
    } else if v["isApiErrorMessage"] == true {
        items.push(Item::RequestError {
            id,
            source: "api_error_message",
            http_status: v["apiErrorStatus"].as_i64(),
            code: label(v, "error"),
            retry_attempt: None,
            route: id_route(v.get("requestId"), "requestId"),
        });
    }
    items
}

/// Whom a record shows to have written a text in the user's role.
enum Author {
    /// Another agent. Rule: docs/formats.md `claude_agent_message`.
    Agent,
    /// Claude Code itself. Rule: docs/formats.md `claude_synthetic`.
    Program,
    /// A person, or a program in a person's place.
    Unmarked,
}

/// What the `origin` of a text says.
fn stated_author(origin: &Value) -> Option<Author> {
    Some(match origin["kind"].as_str()? {
        "peer" | "coordinator" => Author::Agent,
        "human" => Author::Unmarked,
        "plugin" if origin["asUser"] == true => Author::Unmarked,
        _ => Author::Program,
    })
}

/// Who wrote a user-role text; the first evidence that applies decides.
fn author(v: &Value, text: &str, first_of_subagent: bool) -> Author {
    let opens = |heads: &[&str], block: &str| heads.iter().any(|head| block.starts_with(head));
    if first_of_subagent && opens(&TASK_WRAPPERS, text) {
        return Author::Unmarked;
    }
    if let Some(author) = stated_author(&v["origin"]) {
        return author;
    }
    match v["promptSource"].as_str() {
        Some("system") => return Author::Program,
        Some("typed" | "queued" | "sdk") => return Author::Unmarked,
        _ => {}
    }
    let every_block_opens = |heads: &[&str]| match v["message"]["content"].as_array() {
        Some(blocks) => (blocks.iter())
            .filter(|b| b["type"] == "text")
            .all(|b| b["text"].as_str().is_some_and(|block| opens(heads, block))),
        None => opens(heads, text),
    };
    if every_block_opens(&AGENT_WRAPPERS) {
        Author::Agent
    } else if v["isMeta"] == true || text == "Tool loaded." || every_block_opens(&WRAPPERS) {
        Author::Program
    } else {
        Author::Unmarked
    }
}

fn tool_use(b: &Value, bt: &str) -> Item {
    let call = native_id(b, "id");
    Item::Call {
        tool: label(b, "name").unwrap_or_default(),
        input: arguments(&b["input"]),
        sites: None,
        id: call,
        call,
        server: bt == "server_tool_use",
    }
}

fn tool_result(v: &Value, b: &Value, bt: &str) -> Item {
    let flag = b.get("is_error").and_then(Value::as_bool).map(|v| !v);
    let mut denials = crate::outcomes::flagged_result(flag, &b["content"], &WORDING);
    tool_denial(&mut denials, v);
    let mut outcome = Outcome::flag(flag);
    // Rule: docs/formats.md `claude_flag`.
    if bt == "tool_result" && b.get("is_error").is_none() && denials.is_empty() {
        outcome.ok = Some(true);
        outcome.source = "default";
    }
    let call = native_id(b, "tool_use_id");
    Item::Result {
        id: call,
        call,
        tool: None,
        output: b["content"].clone(),
        outcome: (bt != "advisor_tool_result").then_some(outcome),
        denials,
    }
}

/// Rules: docs/formats.md `native_denial_kind` and `permission_decision`.
fn tool_denial(denials: &mut Vec<Denial>, v: &Value) {
    if let Some(kind) = v.get("toolDenialKind").and_then(Value::as_str) {
        // Claude Code itself maps interrupted and cancelled to an error
        // outcome, not a denial; is_error still marks the result failed.
        if !matches!(kind, "interrupted" | "cancelled") {
            denials.retain(|d| d.source != "native_denial");
            let decision = &v["permissionDecision"];
            let answered_by = (decision["decision"] == "reject")
                .then(|| decision["source"].as_str())
                .flatten();
            let source = match (answered_by, kind) {
                (Some("hook"), _) => "hook",
                (Some("user_reject"), "permission-rule") if decision["reasonType"] != "rule" => {
                    "user_rejected"
                }
                (_, "automode-blocked") => "classifier",
                (_, "automode-unavailable" | "automode-parsing-error") => "classifier_unavailable",
                (_, "permission-rule") => "permission_rule",
                (_, "user-rejected") => "user_rejected",
                _ => "native_denial",
            };
            if denials.is_empty() {
                denials.push(Denial::channel(source));
            }
        }
    }
}

/// The route an Anthropic message or request ID states by its prefix, the
/// part before the last `_`, as `msg_vrtx` in `msg_vrtx_01…`. Rule:
/// docs/formats.md `request_route`.
fn id_route(id: Option<&Value>, source: &'static str) -> Option<Route> {
    let (prefix, _) = id?.as_str()?.rsplit_once('_')?;
    Some(Route {
        value: Label::new(prefix),
        source,
    })
}

/// The tokens a Claude `usage` object or one of its iterations states. Rule:
/// docs/formats.md `usage_columns`.
fn usage(u: &Value) -> Option<Usage> {
    let n = |pointer: &str| u.pointer(pointer).and_then(Value::as_i64);
    Some(Usage {
        input: n("/input_tokens")?,
        output: n("/output_tokens")?,
        cache_read: n("/cache_read_input_tokens"),
        cache_write: n("/cache_creation_input_tokens"),
        cache_write_5m: n("/cache_creation/ephemeral_5m_input_tokens"),
        cache_write_1h: n("/cache_creation/ephemeral_1h_input_tokens"),
        reasoning: n("/output_tokens_details/thinking_tokens"),
    })
}
