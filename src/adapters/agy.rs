//! Antigravity CLI. One conversation is one `transcript_full.jsonl`, a line per
//! step. The log states no directory; a database of the root does.

use super::{Adapter, CommandField, Directories, Find, Listing, Records};
use crate::{
    model::{Denial, Item, Outcome, SessionKind, State, Trigger, Usage},
    normalize::{Digest, hash, label},
    query::Role,
    redaction::{Label, Redacted},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

pub const VERSION: i64 = 1;

pub const AGY: Adapter = Adapter {
    name: "agy",
    product: "Antigravity CLI",
    level: "lookup",
    version: VERSION,
    roots: &[".gemini/antigravity-cli"],
    session: conversation,
    find: Find::List(list),
    record,
    reader: super::reader::<Memory>,
    shells: &[("run_command", CommandField::Line("CommandLine"))],
    links: &[],
    not_recorded: &[
        "events.synthetic",
        "denials.class",
        "denials.producer",
        "denials.reason_id",
        "requests.route*",
        "requests.cache_write_*",
        "requests.reasoning_tokens",
        "request_passes.kind",
        "request_errors.code",
        "request_errors.route*",
        "compactions.trigger",
        "compactions.tokens_*",
    ],
    directories: Some(&Directories {
        file: "conversation_summaries.db",
        tables: &[(
            "conversation_summaries",
            &["conversation_id", "workspace_uris"],
        )],
        statement: "SELECT conversation_id, workspace_uris FROM conversation_summaries",
        directory,
    }),
};

/// Rule: docs/formats.md `agy_conversation`.
fn conversation(log: &Path) -> Option<&OsStr> {
    log.ancestors().nth(3)?.file_name()
}

/// The conversations are those with a `conversations/<id>.db`, of which only
/// the name is read: deleting one removes that file and leaves its log. One
/// that has no turn yet, as a new fork, has no log. Rule: docs/formats.md
/// `agy_conversation`.
fn list(root: &Path) -> io::Result<Listing> {
    let databases = root.join("conversations");
    let logs = root.join("brain");
    let entries = match fs::read_dir(&databases) {
        Ok(entries) => entries,
        // Without the list, a deleted conversation cannot be told from a kept
        // one, unless nothing was ever written.
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && present(&logs, fs::read_dir(&logs))?
                    .is_none_or(|mut written| written.next().is_none()) =>
        {
            return Ok(Listing::default());
        }
        Err(e) => return Err(at(&databases, e)),
    };
    let mut listing = Listing::default();
    // When each conversation was last written, and whether it has a log.
    let mut conversations = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| at(&databases, e))?;
        let database = entry.path();
        let (Some(id), Some("db")) = (
            database.file_stem(),
            database.extension().and_then(OsStr::to_str),
        ) else {
            continue;
        };
        let log: PathBuf = [
            logs.as_os_str(),
            id,
            OsStr::new(".system_generated/logs/transcript_full.jsonl"),
        ]
        .iter()
        .collect();
        if let Some(meta) = present(&log, fs::metadata(&log))? {
            conversations.push((meta.modified()?, true));
            listing.logs.push((log, meta));
        } else if let Some(meta) = present(&database, entry.metadata())? {
            conversations.push((meta.modified()?, false));
        }
    }
    // Rule: docs/formats.md `agy_no_log`.
    conversations.sort_unstable_by(|a, b| b.cmp(a));
    if conversations.len() >= 5 && conversations.iter().take(5).all(|(_, log)| !log) {
        listing.sign = Some("no log that Sessidx reads");
    }
    Ok(listing)
}

/// What a lookup of `path` found, `None` when nothing is there.
fn present<T>(path: &Path, looked: io::Result<T>) -> io::Result<Option<T>> {
    match looked {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(at(path, e)),
    }
}

fn at(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// The path of the first `file://` URI of a list, percent-decoded. Rule:
/// docs/formats.md `agy_directory`.
fn directory(uris: &str) -> Option<String> {
    let uris: Vec<String> = serde_json::from_str(uris).ok()?;
    let path = uris.iter().find_map(|uri| uri.strip_prefix("file://"))?;
    let mut bytes = path.as_bytes();
    let mut decoded = Vec::new();
    while let Some((&byte, rest)) = bytes.split_first() {
        let escaped = (byte == b'%')
            .then(|| rest.get(..2).and_then(|two| hex::decode(two).ok()))
            .flatten();
        match escaped {
            Some(escaped) => {
                decoded.extend(escaped);
                bytes = &rest[2..];
            }
            None => {
                decoded.push(byte);
                bytes = rest;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

/// A record states its time as `created_at`. Rule: docs/formats.md
/// `agy_record_time`.
fn record(line: &[u8]) -> serde_json::Result<Value> {
    let mut record: Value = serde_json::from_slice(line)?;
    if let Some(fields) = record.as_object_mut()
        && let Some(time) = fields.remove("created_at")
    {
        fields.insert("timestamp".into(), time);
    }
    Ok(record)
}

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    /// How often a rewind has started the step numbers again. Rule:
    /// docs/formats.md `agy_rewind_round`.
    round: u32,
    /// The highest step of this round.
    last_step: Option<i64>,
}

impl Memory {
    /// The identity of a step, and so of the call whose result it is.
    fn id(&self, state: &State, step: i64) -> Digest {
        hash(format!("{}:{}:{step}", &*state.session_id, self.round).as_bytes())
    }
}

impl Records for Memory {
    fn parse(&mut self, v: &Value, s: &mut State) -> Vec<Item> {
        let kind = v["type"].as_str().unwrap_or("");
        let Some(step) = v["step_index"].as_i64() else {
            return Vec::new();
        };
        // Every step the model's side writes, other than its reply, is the
        // result of a call: named after the tool before 1.2, `GENERIC` since.
        let result = v["source"] == "MODEL" && kind != "PLANNER_RESPONSE";
        // Results may be written out of order; anything else that does not go
        // forward follows a rewind.
        if !result && self.last_step.is_some_and(|last| step <= last) {
            self.round += 1;
            self.last_step = None;
        }
        self.last_step = self.last_step.max(Some(step));
        if result {
            return vec![self.result(v, s, step)];
        }
        match kind {
            "USER_INPUT" => {
                // Nobody types to a subagent. A fork's log starts past step
                // 0. Rule: docs/formats.md `agy_session_kind`.
                s.session_kind = SessionKind::Main;
                user_input(v)
            }
            "PLANNER_RESPONSE" => self.reply(v, s, step),
            "SYSTEM_MESSAGE" => self.system(v, s, step),
            "ERROR_MESSAGE" => self.error(v, s, step),
            "CHECKPOINT" => self.checkpoint(v, s, step),
            _ => Vec::new(),
        }
    }
}

impl Memory {
    fn result(&self, v: &Value, s: &State, step: i64) -> Item {
        let id = self.id(s, step);
        // Rule: docs/formats.md `agy_outcome`.
        let outcome = match (v["exit_code"].as_i64(), v["status"].as_str()) {
            (Some(code), _) => Outcome::exit(code),
            (None, Some("DONE")) => Outcome::flag(Some(true)),
            (None, Some("ERROR" | "CANCELED")) => Outcome::flag(Some(false)),
            _ => Outcome::flag(None),
        };
        let denials = (v["error"].as_str())
            .and_then(denial)
            .map(Denial::channel)
            .into_iter()
            .collect();
        Item::Result {
            call: Some(id),
            id: Some(id),
            tool: None,
            output: v["content"].clone(),
            outcome: Some(outcome),
            denials,
        }
    }

    fn reply(&self, v: &Value, s: &mut State, step: i64) -> Vec<Item> {
        if let Some(model) = label(v, "model") {
            s.model = Some(model);
        }
        let mut items: Vec<Item> = self.request(v, s, step).into_iter().collect();
        if let Some(text) = v["content"].as_str().filter(|t| !t.is_empty()) {
            items.push(message(Role::Assistant, text));
        }
        // A call has no ID. The result of call `i` of the reply at step `s` is
        // step `s + 1 + i`. Rule: docs/formats.md `agy_call_identity`.
        for (i, call) in (1..).zip(v["tool_calls"].as_array().into_iter().flatten()) {
            let Some(tool) = label(call, "name") else {
                continue;
            };
            let id = self.id(s, step + i);
            items.push(Item::Call {
                tool,
                input: call["args"].clone(),
                sites: None,
                call: Some(id),
                id: Some(id),
                server: false,
            });
        }
        items
    }

    fn system(&self, v: &Value, s: &mut State, step: i64) -> Vec<Item> {
        let Some(content) = v["content"].as_str() else {
            return Vec::new();
        };
        if let Some((sender, body)) = notice(content) {
            // The end of a background command, whose own step stays `RUNNING`.
            // Rule: docs/formats.md `agy_background_end`.
            if let Some(task) = (sender.strip_prefix(&*s.session_id))
                .and_then(|t| t.strip_prefix("/task-"))
                .and_then(|t| t.parse().ok())
                && body
                    .lines()
                    .next()
                    .is_some_and(|l| l.ends_with(" finished with result:"))
            {
                return vec![Item::Result {
                    call: Some(self.id(s, task)),
                    id: Some(self.id(s, step)),
                    tool: None,
                    output: body.into(),
                    outcome: Some(task_outcome(body)),
                    denials: Vec::new(),
                }];
            }
            // A subagent's log opens with its task, sent by the conversation
            // that started it. Rule: docs/formats.md `agy_subagent_task`.
            if step == 0 && sender != "system" && !sender.contains('/') {
                s.session_kind = SessionKind::Subagent;
                s.parent_id = Some(Label::new(sender));
                return vec![message(Role::User, body)];
            }
        }
        vec![message(Role::System, content)]
    }

    fn error(&self, v: &Value, s: &State, step: i64) -> Vec<Item> {
        let text = v["error"].as_str().or_else(|| v["content"].as_str());
        // Rule: docs/formats.md `agy_request_error`.
        let words = text.map(|t| message(Role::System, t));
        let Some(code) = v["error_code"].as_i64() else {
            return words.into_iter().collect();
        };
        let retry_attempt = text
            .and_then(|t| t.strip_prefix("API error (attempt "))
            .and_then(|t| t.split_once(')'))
            .and_then(|(n, _)| n.parse().ok());
        let failure = Item::RequestError {
            id: Some(self.id(s, step)),
            source: "error_message",
            http_status: Some(code).filter(|code| (100..=599).contains(code)),
            code: None,
            retry_attempt,
            route: None,
        };
        [failure].into_iter().chain(words).collect()
    }

    /// Rule: docs/formats.md `agy_checkpoint`.
    fn checkpoint(&self, v: &Value, s: &State, step: i64) -> Vec<Item> {
        let request = self.request(v, s, step);
        let compaction = Item::Compaction {
            id: Some(self.id(s, step)),
            trigger: Trigger::Unknown,
            before: None,
            after: None,
            request: request.as_ref().map(|_| self.id(s, step)),
        };
        request.into_iter().chain([compaction]).collect()
    }

    fn request(&self, v: &Value, s: &State, step: i64) -> Option<Item> {
        let n = |key: &str| v[key].as_i64();
        // `input_tokens` leaves out the cached ones and `output_tokens` holds
        // the thinking ones, as `Usage` does.
        let usage = Usage {
            input: n("input_tokens")?,
            output: n("output_tokens")?,
            cache_read: n("cache_read_tokens"),
            cache_write: None,
            cache_write_5m: None,
            cache_write_1h: None,
            reasoning: None,
        };
        Some(Item::Request {
            id: Some(self.id(s, step)),
            finished: true,
            route: None,
            usage,
            passes: Vec::new(),
        })
    }
}

/// What a person typed, without what the program puts around it. A prompt too
/// long for the log is cut with its closing tag, and the program's notice of
/// the cut takes its place. Rule: docs/formats.md `agy_user_request`.
fn user_input(v: &Value) -> Vec<Item> {
    let Some((_, rest)) = (v["content"].as_str()).and_then(|c| c.split_once("<USER_REQUEST>\n"))
    else {
        return Vec::new();
    };
    let (text, truncated) = match rest.rsplit_once("\n</USER_REQUEST>") {
        Some((text, _)) => (text, false),
        None => {
            let typed = (rest.rsplit_once("\n<truncated "))
                .filter(|(_, notice)| notice.contains(" bytes>\n\nNOTE: "));
            (typed.map_or(rest, |(text, _)| text), true)
        }
    };
    vec![Item::Message {
        role: Role::User,
        synthetic: false,
        text: Redacted::new(text),
        truncated,
        id: None,
        model: None,
    }]
}

/// The sender and the content of a system message.
fn notice(content: &str) -> Option<(&str, &str)> {
    let (_, message) = content.split_once("<SYSTEM_MESSAGE>\n[Message] ")?;
    let (head, body) = message.split_once(" content=")?;
    let sender = head.split_once("sender=")?.1.split(' ').next()?;
    Some((sender, body.rsplit_once("\n</SYSTEM_MESSAGE>")?.0))
}

/// Who declined a call, by the words of its step's error. A tool that failed
/// by itself writes its own text there, so every form is anchored at the
/// start. A hook's reason and a quoted command are free text, so the hook and
/// the rule are told first. Rule: docs/formats.md `agy_denial`.
fn denial(error: &str) -> Option<&'static str> {
    if error.starts_with("tool call denied by pre-tool hook: ") {
        return Some("hook");
    }
    let check = error.strip_prefix("permission check failed for ")?;
    if check.ends_with("Matches user-configured deny rule.") {
        Some("permission_rule")
    } else {
        // After the quoted command or path.
        check
            .contains("\": user denied permission ")
            .then_some("user_rejected")
    }
}

/// The exit code that a finished task states before its output.
fn task_outcome(body: &str) -> Outcome {
    let head = body.split("Command output:").next().unwrap_or_default();
    head.lines()
        .find_map(|l| {
            l.strip_prefix("Command exited with code ")?
                .strip_suffix('.')?
                .parse()
                .ok()
        })
        .map_or_else(|| Outcome::flag(None), Outcome::exit)
}

fn message(role: Role, text: &str) -> Item {
    Item::Message {
        role,
        synthetic: false,
        text: Redacted::new(text),
        truncated: false,
        id: None,
        model: None,
    }
}
