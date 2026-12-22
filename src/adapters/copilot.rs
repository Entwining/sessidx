use super::{Adapter, CommandField, Find, Records};
use crate::{
    model::{Denial, Item, Outcome, SessionKind, State, Trigger, Usage},
    normalize::{Digest, label, native_id, string},
    query::Role,
    redaction::Redacted,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: i64 = 1;

pub const COPILOT: Adapter = Adapter {
    name: "copilot",
    product: "GitHub Copilot CLI",
    level: "lookup",
    version: VERSION,
    roots: &[".copilot/session-state"],
    // The log is `session-state/<id>/events.jsonl`, and its own first record
    // may be damaged.
    session: |path| path.parent().and_then(std::path::Path::file_name),
    // Rule: docs/formats.md `copilot_session_log`.
    find: Find::Walk {
        not_session: |path| !path.ends_with("events.jsonl"),
    },
    record: |line| serde_json::from_slice(line),
    reader: super::reader::<Memory>,
    shells: &[("bash", CommandField::Line("command"))],
    links: &[],
    not_recorded: &[
        "sessions.parent_session_id",
        "requests.route*",
        "requests.cache_write_5m_tokens",
        "requests.cache_write_1h_tokens",
        "request_passes.kind",
        "request_errors.route*",
        "request_errors.retry_attempt",
        "denials.class",
        "denials.producer",
        "denials.reason_id",
    ],
    directories: None,
};

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    /// The channels of the denials a `permission.completed` stated, by call,
    /// until each call's result arrives. Rule: docs/formats.md
    /// `copilot_denial`.
    denied: Vec<([u8; 16], Channel)>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Channel {
    Hook,
    UserRejected,
    Classifier,
    PermissionRule,
    Unstated,
}

impl Channel {
    fn source(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::UserRejected => "user_rejected",
            Self::Classifier => "classifier",
            Self::PermissionRule => "permission_rule",
            Self::Unstated => "native_denial",
        }
    }
}

/// The channel a `permission.completed` states, or none where it denies
/// nothing. Rule: docs/formats.md `copilot_denial`.
fn decided(d: &Value) -> Option<Channel> {
    Some(match d["result"]["kind"].as_str()? {
        "denied-by-rules" | "denied-by-content-exclusion-policy" => Channel::PermissionRule,
        "denied-by-permission-request-hook" => Channel::Hook,
        // "Interactively" is any answer to a prompt, not only a person's.
        "denied-interactively-by-user" => match d["decisionSource"].as_str() {
            Some("assisted_approval") => Channel::Classifier,
            Some("host_policy") => Channel::PermissionRule,
            _ => Channel::UserRejected,
        },
        "denied-no-approval-rule-and-could-not-request-from-user" => Channel::UserRejected,
        _ => return None,
    })
}

/// The channel a result states by itself, for a call no `permission.completed`
/// answered. Rule: docs/formats.md `copilot_denial`.
fn stated(error: &Value) -> Option<Channel> {
    let message = error["message"].as_str().unwrap_or("");
    Some(match error["code"].as_str()? {
        "denied" if message.starts_with("Denied by preToolUse hook") => Channel::Hook,
        "denied" if message.starts_with(RULE_DENIAL) => Channel::PermissionRule,
        "denied" | "rejected" => Channel::Unstated,
        _ => return None,
    })
}

const RULE_DENIAL: &str = "Permission to run this tool was denied due to the following rules:";

impl Records for Memory {
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
        let d = &v["data"];
        // Rule: docs/formats.md `copilot_record_model`.
        if let Some(model) = label(d, "model")
            .or_else(|| label(&d["usage"], "model"))
            .or_else(|| label(&d["compactionTokensUsed"], "model"))
        {
            s.model = Some(model);
        }
        let id = native_id(v, "id");
        match v["type"].as_str().unwrap_or("") {
            "session.start" => {
                if let Some(session) = label(d, "sessionId") {
                    s.session_id = session;
                }
                if let Some(cwd) = label(&d["context"], "cwd") {
                    s.cwd = cwd;
                }
                // Rule: docs/formats.md `session_kind`.
                s.session_kind = SessionKind::Main;
                s.identified = true;
                Vec::new()
            }
            "user.message" => user_message(d, id),
            "assistant.message" => message(d, "content", Role::Assistant, false, id),
            "session.usage_record" => request(&d["usage"], id).into_iter().collect(),
            "tool.execution_start" => vec![Item::Call {
                tool: label(d, "toolName").unwrap_or_default(),
                input: d["arguments"].clone(),
                sites: None,
                call: native_id(d, "toolCallId"),
                id,
                server: false,
            }],
            "permission.completed" => {
                if let (Some(call), Some(channel)) = (native_id(d, "toolCallId"), decided(d)) {
                    self.denied.push((call.0, channel));
                }
                Vec::new()
            }
            "tool.execution_complete" => {
                let call = native_id(d, "toolCallId");
                let at = self
                    .denied
                    .iter()
                    .position(|(c, _)| Some(*c) == call.map(|call| call.0));
                let channel = at.map(|at| self.denied.swap_remove(at).1);
                vec![result(d, id, channel.or_else(|| stated(&d["error"])))]
            }
            "session.compaction_complete" => compaction(d, id),
            // Rules: docs/formats.md `copilot_session_error` and
            // `copilot_error_text`.
            "session.error" => {
                let mut items = message(d, "message", Role::System, false, id);
                // A turn names the model call that failed, and `errorCode`
                // the program's own refusals, for which none was sent.
                let status = d["statusCode"].as_i64();
                if status.is_some() || d["turnId"].is_string() && d["errorCode"].is_null() {
                    items.push(request_error(id, "session.error", status, d, "errorType"));
                }
                items
            }
            _ => Vec::new(),
        }
    }
}

/// A record without text gives no message. Rule: docs/formats.md
/// `copilot_empty_message`.
fn message(d: &Value, field: &str, role: Role, synthetic: bool, id: Option<Digest>) -> Vec<Item> {
    string(d, field)
        .filter(|text| !text.is_empty())
        .map(|text| Item::Message {
            role,
            synthetic,
            text: Redacted::new(&text),
            truncated: false,
            id,
            model: None,
        })
        .into_iter()
        .collect()
}

fn user_message(d: &Value, id: Option<Digest>) -> Vec<Item> {
    let source = d["source"].as_str();
    // The task one agent gives another. Rule: docs/formats.md
    // `copilot_agent_prompt`.
    if source.is_some_and(|source| source.starts_with("agent-")) {
        return string(d, "content")
            .map(|text| Item::Communication {
                text: Redacted::new(&text),
                id,
            })
            .into_iter()
            .collect();
    }
    // Rule: docs/formats.md `copilot_synthetic`.
    let synthetic =
        source.is_some() || d["agentAuthored"] == true || d["isAutopilotContinuation"] == true;
    message(d, "content", Role::User, synthetic, id)
}

/// Rule: docs/formats.md `copilot_request_usage`.
fn usage(u: &Value) -> Option<Usage> {
    let n = |key: &str| u.get(key).and_then(Value::as_i64);
    let cache_read = n("cacheReadTokens");
    let cache_write = n("cacheWriteTokens");
    Some(Usage {
        input: n("inputTokens")? - cache_read.unwrap_or(0) - cache_write.unwrap_or(0),
        output: n("outputTokens")?,
        cache_read,
        cache_write,
        cache_write_5m: None,
        cache_write_1h: None,
        reasoning: n("reasoningTokens"),
    })
}

fn request(u: &Value, id: Option<Digest>) -> Option<Item> {
    Some(Item::Request {
        id,
        finished: true,
        route: None,
        usage: usage(u)?,
        passes: Vec::new(),
    })
}

/// Rule: docs/formats.md `copilot_result_outcome`.
fn result(d: &Value, id: Option<Digest>, denied: Option<Channel>) -> Item {
    let exit_code = d["shellExecution"]["exitCode"].as_i64();
    let success = d["success"].as_bool();
    // A shell that has not ended: a result that names it and no exit code.
    // Rule: docs/formats.md `copilot_running_shell`.
    let running = success == Some(true) && d["result"]["structuredContent"]["shellId"].is_string();
    let outcome = match exit_code {
        Some(code) => Outcome::exit(code),
        None => Outcome::flag(success.filter(|_| !running)),
    };
    let denials = denied
        .map(|channel| Denial::channel(channel.source()))
        .into_iter()
        .collect();
    let output = d["result"]
        .get("content")
        .unwrap_or(&d["error"]["message"])
        .clone();
    Item::Result {
        call: native_id(d, "toolCallId"),
        id,
        output,
        outcome: Some(outcome),
        denials,
        tool: None,
    }
}

fn request_error(
    id: Option<Digest>,
    source: &'static str,
    status: Option<i64>,
    d: &Value,
    code: &str,
) -> Item {
    Item::RequestError {
        id,
        source,
        http_status: status,
        code: label(d, code),
        retry_attempt: None,
        route: None,
    }
}

/// A compaction, the request that wrote its summary and the failure of that
/// request. A failed compaction changed no context, so it is none itself. Rule:
/// docs/formats.md `copilot_compaction`, `copilot_error_text`.
fn compaction(d: &Value, id: Option<Digest>) -> Vec<Item> {
    let mut items = Vec::new();
    let mut summary = None;
    let used = &d["compactionTokensUsed"];
    // A total over several requests is none of them.
    if used["requestCount"] == 1
        && let Some(request) = request(used, id)
    {
        summary = id;
        items.push(request);
    }
    if d["success"] != true {
        items.extend(message(d, "error", Role::System, false, id));
        let status = d["statusCode"].as_i64();
        let failed = d["attemptMetrics"]["failedRequestCount"].as_u64();
        if status.is_some() || failed.is_some_and(|count| count > 0) {
            let source = "session.compaction_complete";
            items.push(request_error(id, source, status, d, "failureReason"));
        }
        return items;
    }
    items.push(Item::Compaction {
        id,
        trigger: match d["trigger"].as_str() {
            Some("manual") => Trigger::Manual,
            Some("threshold" | "context_limit_retry" | "memory_pressure" | "model_switch") => {
                Trigger::Auto
            }
            _ => Trigger::Unknown,
        },
        before: d["preCompactionTokens"].as_i64(),
        after: d["postCompactionTokens"].as_i64(),
        request: summary,
    });
    items
}
