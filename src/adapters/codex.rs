use super::{Adapter, CommandField, Find, Records};
use crate::{
    model::{Denial, Item, Route, SessionKind, State, Trigger, Usage},
    normalize::{Digest, arguments, label, native_id, record_id, text},
    query::Role,
    redaction::{Label, Redacted},
    shell::Site,
};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: i64 = 2;

pub const CODEX: Adapter = Adapter {
    name: "codex",
    product: "Codex",
    level: "full",
    version: VERSION,
    roots: &[".codex/sessions", ".codex/archived_sessions"],
    session: std::path::Path::file_stem,
    find: Find::Walk {
        not_session: |_| false,
    },
    record: |line| serde_json::from_slice(line),
    reader: super::reader::<Memory>,
    shells: &[
        ("exec_command", CommandField::Line("cmd")),
        ("shell_command", CommandField::Line("command")),
        ("shell", CommandField::Words("command")),
    ],
    links: &["codex://threads/"],
    not_recorded: &[
        "request_errors",
        "request_passes.kind",
        "requests.cache_write_5m_tokens",
        "requests.cache_write_1h_tokens",
        "compactions.trigger",
        "compactions.tokens_*",
    ],
    directories: None,
};

/// How the content items start that Codex writes into the user's role
/// without naming their kind.
const WRAPPERS: [&str; 8] = [
    "# AGENTS.md instructions",
    "<environment_context>",
    "<skill>",
    "<recommended_plugins>",
    "<subagent_notification>",
    "<codex_internal_context",
    "<turn_aborted>",
    "<goal_context>",
];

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
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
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
                }
                Vec::new()
            }
            "response_item" => response_item(p, self).into_iter().collect(),
            // Codex request usage: tests/fixtures/usage-codex.jsonl.
            "token_usage_record" => {
                self.usage_records = true;
                usage_record(p, self).into_iter().collect()
            }
            // A running total that moved is a request, until the rollout writes a
            // record per request. Rule: docs/formats.md `codex_token_count_request`.
            "event_msg" if p["type"] == "token_count" && !self.usage_records => {
                let info = &p["info"];
                let total = info
                    .pointer("/total_token_usage/total_tokens")
                    .and_then(Value::as_i64);
                if total.is_none() || total == self.total_tokens {
                    return Vec::new();
                }
                self.total_tokens = total;
                request(record_id(v), &info["last_token_usage"], self)
                    .into_iter()
                    .collect()
            }
            // A window ID that repeats in another rollout is a copy. The usage
            // record it embeds is one more record of its response. Rule:
            // docs/formats.md `codex_compaction_request`.
            "compacted" => {
                let mut items = vec![Item::Compaction {
                    id: native_id(p, "window_id"),
                    trigger: Trigger::Unknown,
                    before: None,
                    after: None,
                    request: native_id(p, "compaction_response_id"),
                }];
                if let Some(record) = p.get("latest_token_usage_record").filter(|r| r.is_object()) {
                    items.extend(usage_record(record, self));
                }
                items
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
        s.identified = true;
    }
}

fn response_item(p: &Value, m: &mut Memory) -> Option<Item> {
    let typ = p["type"].as_str().unwrap_or("");
    let call = || native_id(p, "call_id");
    let own = || native_id(p, "id");
    Some(match typ {
        "message" => {
            let role = p["role"].as_str().unwrap_or("unknown");
            let content = &p["content"];
            let quotation = (m.review && role == "user")
                .then(|| m.quotation(content))
                .flatten();
            let truncated = quotation.is_some();
            let stored = quotation
                .unwrap_or(Some(content))
                .map(text)
                .unwrap_or_default();
            if stored.is_empty() && !truncated {
                return None;
            }
            Item::Message {
                role: Role::from_str(role, false).unwrap_or(Role::Unknown),
                // Rule: docs/formats.md `codex_synthetic`.
                synthetic: role == "user" && (m.review || from_program(p)),
                text: Redacted::new(&stored),
                truncated,
                id: own(),
                model: None,
            }
        }
        "function_call" | "custom_tool_call" | "tool_search_call" => {
            let tool = label(p, "name")
                .or_else(|| (typ == "tool_search_call").then(|| Label::new("tool_search")))
                .unwrap_or_default();
            let input = arguments(
                p.get("arguments")
                    .or_else(|| p.get("input"))
                    .unwrap_or(&Value::Null),
            );
            let sites = (&*tool == "exec").then(|| {
                input
                    .as_str()
                    .map(crate::code_mode::sites)
                    .unwrap_or_else(|| vec![Site::opaque()])
            });
            Item::Call {
                tool,
                input,
                sites,
                id: own().or_else(call),
                call: call(),
                server: false,
            }
        }
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => {
            // Codex text and structured outcomes: tests/fixtures/outcomes.jsonl.
            let rejected = own_message(&p["output"]).and_then(rejection);
            let (outcome, denials) = crate::outcomes::script_result(&p["output"], rejected);
            Item::Result {
                id: own().or_else(call),
                call: call(),
                tool: None,
                output: p["output"].clone(),
                outcome: Some(outcome),
                denials,
            }
        }
        "agent_message" => Item::Communication {
            text: Redacted::new(&text(&p["content"])),
            id: own(),
        },
        _ => return None,
    })
}

/// Whether a user-role message shows that Codex wrote it: by the kinds Codex
/// names for its content items, and where it names none, by how every item
/// starts. Rule: docs/formats.md `codex_synthetic`.
fn from_program(p: &Value) -> bool {
    let kinds = p["internal_chat_message_metadata_passthrough"]["content_item_kinds"].as_array();
    let mut known = (kinds.into_iter().flatten())
        .filter_map(Value::as_str)
        .filter(|kind| *kind != "unknown")
        .peekable();
    if known.peek().is_some() {
        return !known.any(|kind| kind.starts_with("user."));
    }
    p["content"].as_array().is_some_and(|items| {
        items.iter().all(|item| {
            (item["text"].as_str())
                .is_some_and(|text| WRAPPERS.iter().any(|head| text.starts_with(head)))
        })
    })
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
pub(crate) fn reject(denials: &mut Vec<Denial>, source: &'static str) {
    let denial = Denial::channel(source);
    if !denials.contains(&denial) {
        denials.push(denial);
    }
}

/// The request of a `token_usage_record` payload, wherever it is written.
fn usage_record(record: &Value, m: &Memory) -> Option<Item> {
    request(native_id(record, "response_id"), &record["usage"], m)
}

/// A request with the tokens a Codex usage object states, sent to the
/// provider of the rollout's header.
fn request(id: Option<Digest>, u: &Value, m: &Memory) -> Option<Item> {
    Some(Item::Request {
        id,
        finished: true,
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
