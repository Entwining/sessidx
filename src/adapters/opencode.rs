//! OpenCode 2, which keeps every session in one SQLite database. [`SESSIONS`]
//! lists the sessions with their headers, [`RECORDS`] yields one session's
//! records as JSON, and the reader below takes both.

use super::{Adapter, CommandField, Database, Find, Records};
use crate::{
    model::{Denial, Item, Outcome, Route, SessionKind, State, Trigger, Usage},
    normalize::{Digest, arguments, hash, label, string},
    query::Role,
    redaction::{Label, Redacted},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const VERSION: i64 = 1;

pub const OPENCODE: Adapter = Adapter {
    name: "opencode",
    product: "OpenCode",
    level: "lookup",
    version: VERSION,
    roots: &[".local/share/opencode"],
    session: |_| None,
    find: Find::Database(&Database {
        file: "opencode.db",
        tables: &[
            (
                "session_v2",
                &[
                    "id",
                    "parent_id",
                    "fork_session_id",
                    "directory",
                    "time_created",
                ],
            ),
            (
                "session_message",
                &["id", "session_id", "type", "seq", "time_created", "data"],
            ),
            ("session_part", &["message_id", "ordinal", "data"]),
            ("event_sequence", &["aggregate_id", "seq"]),
            ("migration", &["id", "time_completed"]),
        ],
        sessions: SESSIONS,
        records: RECORDS,
        older: (
            "session",
            "sessions of OpenCode 1, which Sessidx does not read; starting OpenCode 2 once copies them",
        ),
    }),
    record: |bytes| {
        let mut value: Value = serde_json::from_slice(bytes)?;
        if let Some(ms) = value["created"].as_i64()
            && let Ok(time) = jiff::Timestamp::from_millisecond(ms)
        {
            value["timestamp"] = Value::String(time.to_string());
        }
        Ok(value)
    },
    reader: super::reader::<Memory>,
    // `bash` is the shell tool of the sessions copied from 1.x.
    shells: &[
        ("shell", CommandField::Line("command")),
        ("bash", CommandField::Line("command")),
    ],
    links: &[],
    not_recorded: &[
        "request_passes.kind",
        "denials.class",
        "denials.producer",
        "denials.reason_id",
        "requests.cache_write_5m_tokens",
        "requests.cache_write_1h_tokens",
        "request_errors.retry_attempt",
        "compactions.tokens_*",
        "compactions.request_id",
    ],
    directories: None,
};

/// Each session's ID, change number and header. The change number is NULL
/// without an event counter or a finished upgrade, which leaves nothing to
/// tell an unchanged session by. Rule: docs/formats.md `opencode_statements`.
pub const SESSIONS: &str = "
SELECT s.id, (SELECT id FROM migration ORDER BY time_completed DESC, id DESC LIMIT 1)||':'||q.seq,
  json_object('type','session','parent',s.parent_id,'fork',s.fork_session_id,'cwd',s.directory,'created',s.time_created)
FROM session_v2 s LEFT JOIN event_sequence q ON q.aggregate_id=s.id";

/// The number and JSON text of each record of session `?1` from number `?2`
/// on. The text is put together here, so that damaged `data` is one
/// unreadable record and not a failed query. Rule: docs/formats.md
/// `opencode_statements`.
pub const RECORDS: &str = "
SELECT m.seq, '{\"type\":'||json_quote(m.type)||',\"seq\":'||m.seq||',\"created\":'||m.time_created||',\"data\":'||m.data||',\"parts\":['||
  coalesce((SELECT group_concat(data,',' ORDER BY ordinal) FROM session_part WHERE message_id=m.id),'')||']}'
FROM session_message m WHERE m.session_id=?1 AND m.seq>=?2 ORDER BY m.seq";

/// The message OpenCode gives a call that a person or an ACP client declined.
const DECLINED: &str = "The user declined this tool call";

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    /// The calls that went to the background, by the shell or child session
    /// that the record of their end names. Rule: docs/formats.md
    /// `opencode_background`.
    background: Vec<([u8; 16], [u8; 16])>,
}

impl Records for Memory {
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
        let data = &v["data"];
        match v["type"].as_str().unwrap_or("") {
            "session" => {
                header(v, s);
                Vec::new()
            }
            "user" => message(Role::User, false, &data["text"], identity(v)),
            "skill" => message(Role::User, true, &data["text"], identity(v)),
            "synthetic" => {
                let id = identity(v);
                let mut items = message(Role::User, true, &data["text"], id);
                items.extend(self.background_end(data, id));
                items
            }
            "system" => message(Role::System, false, &data["text"], identity(v)),
            // A command the person ran: docs/formats.md `opencode_user_shell`.
            "shell" => {
                let id = identity(v);
                let mut items = message(Role::User, false, &data["command"], id);
                if let Some(output) = data["output"].get("output") {
                    items.push(Item::Output {
                        output: output.clone(),
                        id: Some(id),
                    });
                }
                items
            }
            "assistant" => self.reply(v, s),
            "compaction" => compaction(v, s),
            _ => Vec::new(),
        }
    }
}

fn header(v: &Value, s: &mut State) {
    if let Some(cwd) = label(v, "cwd") {
        s.cwd = cwd;
    }
    // Rule: docs/formats.md `opencode_header`.
    let parent = label(v, "parent");
    s.session_kind = if parent.is_some() {
        SessionKind::Subagent
    } else {
        SessionKind::Main
    };
    s.parent_id = parent.or_else(|| label(v, "fork"));
    s.identified = true;
}

/// What names a record apart from its ID, which a fork changes: what the record
/// says of itself. Rule: docs/formats.md `opencode_identity`.
fn identity(v: &Value) -> Digest {
    let data = &v["data"];
    let own = json!([
        v["type"],
        v["seq"],
        v["created"],
        data["time"]["completed"],
        data["text"],
        data["command"],
    ]);
    hash(own.to_string().as_bytes())
}

/// The ID of the `at`th of the things one record holds.
fn nth(record: &Digest, at: impl std::fmt::Display) -> Digest {
    hash(&[record.0.as_slice(), at.to_string().as_bytes()].concat())
}

fn message(role: Role, synthetic: bool, text: &Value, id: Digest) -> Vec<Item> {
    match text.as_str() {
        Some(text) if !text.is_empty() => vec![Item::Message {
            role,
            synthetic,
            text: Redacted::new(text),
            truncated: false,
            id: Some(id),
            model: None,
        }],
        _ => Vec::new(),
    }
}

fn set_model(data: &Value, s: &mut State) {
    if let Some(model) = label(&data["model"], "id") {
        s.model = Some(model);
    }
}

/// What a failed reply or compaction says of its failure, which is the
/// program's own message. Rule: docs/formats.md `opencode_error_text`.
fn error_text(data: &Value, record: &Digest) -> Vec<Item> {
    let text = &data["error"]["message"];
    message(Role::System, false, text, nth(record, "error"))
}

/// The request a reply states, where it has its tokens.
/// Rule: docs/formats.md `opencode_usage`.
fn request(data: &Value, id: Digest) -> Option<Item> {
    let tokens = &data["tokens"];
    Some(Item::Request {
        id: Some(id),
        finished: data["time"]["completed"].is_number(),
        route: route(data),
        usage: Usage {
            input: tokens["input"].as_i64()?,
            output: tokens["output"].as_i64()? + tokens["reasoning"].as_i64().unwrap_or(0),
            cache_read: tokens["cache"]["read"].as_i64(),
            cache_write: tokens["cache"]["write"].as_i64(),
            cache_write_5m: None,
            cache_write_1h: None,
            reasoning: tokens["reasoning"].as_i64(),
        },
        passes: Vec::new(),
    })
}

fn route(data: &Value) -> Option<Route> {
    label(&data["model"], "providerID").map(|value| Route {
        value,
        source: "model.providerID",
    })
}

/// The failed request a reply or a compaction states. Rule: docs/formats.md
/// `opencode_request_error`.
fn request_error(data: &Value, id: Digest) -> Option<Item> {
    let code = data["error"]["type"].as_str()?;
    let status = data["error"]["status"].as_i64();
    // Some errors are raised before the model is called.
    let sent = match code {
        "provider.no-route" | "provider.unsupported-operation" => false,
        "provider.auth" => status.is_some(),
        _ => code.starts_with("provider."),
    };
    sent.then(|| Item::RequestError {
        id: Some(id),
        source: "error",
        http_status: status,
        code: Some(Label::new(code)),
        retry_attempt: None,
        route: route(data),
    })
}

fn compaction(v: &Value, s: &mut State) -> Vec<Item> {
    let data = &v["data"];
    set_model(data, s);
    let id = identity(v);
    // Rule: docs/formats.md `opencode_compaction`.
    let mut items: Vec<Item> = request_error(data, id).into_iter().collect();
    items.extend(error_text(data, &id));
    if data["status"] == "completed" {
        items.push(Item::Compaction {
            id: Some(id),
            trigger: match data["reason"].as_str() {
                Some("auto") => Trigger::Auto,
                Some("manual") => Trigger::Manual,
                _ => Trigger::Unknown,
            },
            before: None,
            after: None,
            // Its tokens are the sum over every call it took, which is no
            // request.
            request: None,
        });
    }
    items
}

impl Memory {
    /// One assistant record: its request, then its parts, then what it holds
    /// inline, which is all a session copied from 1.x has. Rule:
    /// docs/formats.md `opencode_reply`.
    fn reply(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
        let data = &v["data"];
        set_model(data, s);
        let record = identity(v);
        let mut items: Vec<Item> = request(data, record).into_iter().collect();
        items.extend(request_error(data, record));
        let parts = [&v["parts"], &data["content"]];
        let parts = parts.iter().filter_map(|p| p.as_array()).flatten();
        for (at, part) in parts.enumerate() {
            match part["type"].as_str() {
                Some("text") => {
                    items.extend(message(
                        Role::Assistant,
                        false,
                        &part["text"],
                        nth(&record, at),
                    ));
                }
                Some("tool") => self.tool(part, &record, at, &mut items),
                _ => {}
            }
        }
        items.extend(error_text(data, &record));
        items
    }

    /// A call, and its result once the record states how it ended.
    fn tool(&mut self, part: &Value, record: &Digest, at: usize, items: &mut Vec<Item>) {
        let state = &part["state"];
        let metadata = &state["metadata"];
        let call = string(part, "id").map(|id| nth(record, id));
        // Whether the model's provider ran the tool.
        let server = part["executed"] == true;
        items.push(Item::Call {
            tool: label(part, "name").unwrap_or_default(),
            input: arguments(&state["input"]),
            sites: None,
            call,
            id: Some(nth(record, at)),
            server,
        });
        let completed = match state["status"].as_str() {
            Some("completed") => true,
            Some("error") => false,
            _ => return,
        };
        // Rule: docs/formats.md `opencode_background`.
        let running = metadata["status"] == "running";
        if running
            && let Some(job) = string(metadata, "shellID").or_else(|| string(metadata, "sessionID"))
            && let Some(call) = &call
        {
            self.background.push((hash(job.as_bytes()).0, call.0));
        }
        let error = &state["error"];
        items.push(Item::Result {
            call,
            id: Some(nth(record, at)),
            tool: None,
            output: json!([state["content"], error["message"]]),
            outcome: (!server).then(|| outcome(metadata, (!running).then_some(completed))),
            denials: denial(error).map(Denial::channel).into_iter().collect(),
        });
    }

    /// The record OpenCode writes when a background command or subagent ends,
    /// which is the result of the call that started it where only one call is
    /// open for that shell or child. Rule: docs/formats.md
    /// `opencode_background`.
    fn background_end(&mut self, data: &Value, id: Digest) -> Option<Item> {
        let metadata = &data["metadata"];
        let job = match metadata["source"].as_str() {
            Some("shell") => string(metadata, "shellID"),
            Some("subagent") => string(metadata, "childID"),
            _ => None,
        }?;
        let job = hash(job.as_bytes()).0;
        let open: Vec<_> = self.background.extract_if(.., |(j, _)| *j == job).collect();
        let [(_, call)] = &open[..] else { return None };
        let ok = match metadata["state"].as_str() {
            Some("completed") => Some(true),
            Some("error" | "cancelled") => Some(false),
            _ => None,
        };
        Some(Item::Result {
            call: Some(Digest(*call)),
            id: Some(id),
            tool: None,
            output: data["text"].clone(),
            outcome: Some(outcome(metadata, ok)),
            denials: Vec::new(),
        })
    }
}

/// The channel that denied a call, where its error states a denial. Rule:
/// docs/formats.md `opencode_denial`.
fn denial(error: &Value) -> Option<&'static str> {
    let message = error["message"].as_str().unwrap_or("");
    match error["type"].as_str()? {
        // What OpenCode says where a rule blocked the call and nobody was asked.
        "permission.rejected"
            if message.starts_with("Permission denied: ")
                // A configured or organization policy's refusal.
                || message.starts_with("Blocked by ") && message.ends_with(" policy") =>
        {
            Some("permission_rule")
        }
        "permission.rejected" => Some("user_rejected"),
        "aborted" if message == DECLINED => Some("user_rejected"),
        _ => None,
    }
}

/// How a call ended. A command that a signal, a timeout or OpenCode stopped
/// did not succeed, whatever code it left with. Otherwise its exit code
/// decides, and without one `ok`, what the record's status says. Rule:
/// docs/formats.md `opencode_outcome`.
fn outcome(metadata: &Value, ok: Option<bool>) -> Outcome {
    let exit_code = metadata["exit"].as_i64();
    let stopped =
        !metadata["signal"].is_null() || metadata["killed"] == true || metadata["timeout"] == true;
    match exit_code {
        Some(code) if !stopped => Outcome::exit(code),
        _ => Outcome {
            exit_code,
            ..Outcome::flag(if stopped { Some(false) } else { ok })
        },
    }
}
