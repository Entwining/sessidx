//! What the adapters read from a record, which the store writes as read. Text
//! that reaches the index carries its redaction in its type: `Redacted` for
//! free text, `Label` for labels and identities, `Digest` for native IDs. A
//! plain `String` that reaches it is a normalized timestamp, a name from this
//! parser's own vocabulary, or a reason marker's parts, which
//! `Denial::from_marker` keeps only when redaction leaves them unchanged.
//! Rule: docs/formats.md `stored_strings`.

use crate::{
    normalize::Digest,
    query::Role,
    redaction::{Label, Redacted},
    shell::Site,
};
use clap::ValueEnum;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The command-line spelling of a value, which is also the text stored and reported for it.
pub fn name(value: impl ValueEnum) -> String {
    value
        .to_possible_value()
        .expect("ValueEnum variants are not skipped")
        .get_name()
        .to_owned()
}

/// Whether a session was started on its own or spawned by another session of
/// the same agent. Rule: docs/formats.md `session_kind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    Main,
    Subagent,
    #[default]
    Unknown,
}

/// What a transcript has established so far, carried across appends.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub first_ts: Option<String>,
    /// The earliest and the latest time of any record.
    pub times: Option<(Timestamp, Timestamp)>,
    /// The transcript's own identity is fixed by the first record that states
    /// it; copied history later in the file carries other sessions' identities.
    /// Rule: docs/formats.md `transcript_identity`.
    pub identified: bool,
    pub session_id: Label,
    pub parent_id: Option<Label>,
    pub session_kind: SessionKind,
    /// The directory the session started in.
    pub cwd: Label,
    pub model: Option<Label>,
}

/// The tokens one model request or pass used, as its record states them.
/// `input` excludes cached and cache-written tokens, and `output` includes
/// `reasoning`. Rule: docs/formats.md `usage_columns`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    pub cache_write_5m: Option<i64>,
    pub cache_write_1h: Option<i64>,
    pub reasoning: Option<i64>,
}

/// One model pass of a request that lists several, such as an advisor's. No
/// row takes a pass's `reasoning`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pass {
    pub kind: Label,
    pub model: Option<Label>,
    pub usage: Usage,
}

/// Evidence of where a request was sent, as the field named by `source`
/// states it, which does not establish how it was billed. Rule:
/// docs/formats.md `request_route`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub value: Label,
    pub source: &'static str,
}

/// How a call ended, as one result states it. `source` is the `ok_source`
/// column: `flag`, `exit_code`, `text`, `default`, or `none` where nothing
/// says whether it succeeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ok: Option<bool>,
    pub source: &'static str,
    pub exit_code: Option<i64>,
}

impl Default for Outcome {
    fn default() -> Self {
        Self {
            ok: None,
            source: "none",
            exit_code: None,
        }
    }
}

impl Outcome {
    /// What the exit code of a command says.
    pub fn exit(code: i64) -> Self {
        Self {
            ok: Some(code == 0),
            source: "exit_code",
            exit_code: Some(code),
        }
    }

    /// What a record's own error flag says, where it has one.
    pub fn flag(ok: Option<bool>) -> Self {
        Self {
            ok,
            source: if ok.is_some() { "flag" } else { "none" },
            exit_code: None,
        }
    }
}

/// Who asked for a compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Auto,
    Manual,
    Unknown,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::Unknown => "unknown",
        }
    }
}

/// One thing an adapter read from a record: one variant per kind of row, so an
/// adapter cannot give a message an outcome. Each `id` is the digest of the ID
/// the agent gave the thing, by which copies of it are told. What a record
/// states about its whole transcript is in [`State`], and its time is the
/// record's.
#[derive(Clone, Debug)]
pub enum Item {
    /// The text of a record; a record without text gives none. Rule:
    /// docs/formats.md `textless_record`.
    Message {
        role: Role,
        /// Whether the agent's own program put this text into the user's role.
        synthetic: bool,
        text: Redacted,
        truncated: bool,
        id: Option<Digest>,
        /// The model this record names; without one the message has the
        /// state's. A reply Claude Code made itself names `<synthetic>`,
        /// which the state does not take.
        model: Option<Label>,
    },
    Call {
        tool: Label,
        /// The arguments, not yet redacted: the core stores them as text and
        /// reads the command line of a shell tool from them.
        input: Value,
        /// The command sites, where the input is no command line that the
        /// adapter's `shells` names but holds commands all the same.
        sites: Option<Vec<Site>>,
        call: Option<Digest>,
        id: Option<Digest>,
        /// Whether the model's provider ran the tool.
        server: bool,
    },
    Result {
        call: Option<Digest>,
        id: Option<Digest>,
        /// The tool, where the result names it itself.
        tool: Option<Label>,
        /// Not yet redacted: the core stores a redacted prefix of it.
        output: Value,
        /// `None` for a result of a tool that the model's provider ran, of
        /// which no outcome is stored.
        outcome: Option<Outcome>,
        denials: Vec<Denial>,
    },
    /// Output that no call returned, such as diagnostics the harness added.
    Output { output: Value, id: Option<Digest> },
    /// A message between agents.
    Communication { text: Redacted, id: Option<Digest> },
    /// The model request a record belongs to. `finished` is whether the record
    /// states that the response ended. Rule: docs/formats.md `usage_snapshot`.
    Request {
        id: Option<Digest>,
        finished: bool,
        route: Option<Route>,
        usage: Usage,
        passes: Vec<Pass>,
    },
    /// The agent states that a model request failed. `source` names that
    /// record. Rule: docs/formats.md `request_errors`.
    RequestError {
        id: Option<Digest>,
        source: &'static str,
        http_status: Option<i64>,
        code: Option<Label>,
        retry_attempt: Option<i64>,
        route: Option<Route>,
    },
    /// A compaction of a session's context, with the context sizes before and
    /// after it and the ID of the request that wrote the summary. Rules:
    /// docs/formats.md `compaction_records`, `codex_compaction_request`.
    Compaction {
        id: Option<Digest>,
        trigger: Trigger,
        before: Option<i64>,
        after: Option<i64>,
        request: Option<Digest>,
    },
}

/// One recognized denial of a tool call: the channel that recorded it, and
/// the class, producer, and rule ID a reason marker or a frozen legacy
/// sentence names. Values: docs/cli.md `denials`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denial {
    pub source: &'static str,
    pub class: &'static str,
    pub producer: Option<String>,
    pub reason_id: String,
}

impl Denial {
    /// A denial known only by its channel.
    pub fn channel(source: &'static str) -> Self {
        Self {
            source,
            class: "unknown",
            producer: None,
            reason_id: "unknown".into(),
        }
    }

    /// A denial classified by the frozen guard sentence table.
    pub fn legacy(source: &'static str, class: &'static str, reason_id: &'static str) -> Self {
        Self {
            source,
            class,
            producer: None,
            reason_id: reason_id.into(),
        }
    }

    /// A denial whose reason a reason marker declares. A marker that
    /// redaction would change keeps only its class. Rule: docs/formats.md
    /// `reason_marker`.
    pub fn from_marker(source: &'static str, marker: crate::outcomes::Marker) -> Self {
        let text = format!("[{}:{}/{}]", marker.class, marker.producer, marker.reason);
        let kept = Label::verbatim(&text).is_some();
        Self {
            source,
            class: marker.class,
            producer: kept.then_some(marker.producer),
            reason_id: if kept {
                marker.reason
            } else {
                "unknown".into()
            },
        }
    }
}
