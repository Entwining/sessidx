use super::{ranges::Unreadable, resume::Continuation};
use crate::{
    normalize::stored_time,
    output::{Print, number, push_block, time},
    redaction::redact,
    sources::Status,
};
use jiff::Timestamp;
use serde::Serialize;

/// One text of `search`, or one record of `grep`.
#[derive(Debug, Serialize)]
pub struct Hit {
    pub agent: String,
    pub session_id: String,
    pub path: String,
    pub line_no: u64,
    pub ts: Option<String>,
    #[serde(flatten)]
    pub what: What,
    pub model: Option<String>,
    /// The indexed text of the event, or the redacted record's JSON text, or
    /// the part of either around its matches.
    pub text: String,
    /// The index holds only the beginning of this text.
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Whether the match of a `grep` stands in the redacted text.
    #[serde(skip_serializing_if = "is_true")]
    pub match_located: bool,
    /// The terms this text was chosen for, where no text holds them all.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub has: Vec<String>,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<Cut>,
    /// How a user's message ends that goes on after the part shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ending: Option<String>,
    #[serde(skip)]
    pub event_id: i64,
    #[serde(skip)]
    pub position: Position,
}

/// What an event is and how it ended; a record has what its first event has.
#[derive(Clone, Debug, Serialize)]
pub struct What {
    pub role: String,
    pub kind: Option<String>,
    /// The tool of a call, or the one whose call a result answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "is_false")]
    pub synthetic: bool,
}

impl What {
    /// Its columns, from `event_rows e`.
    pub(super) const COLUMNS: &str = "e.role,e.kind,coalesce(e.tool,(SELECT c.tool FROM event_rows c WHERE c.id=e.call_event_id)),e.ok,e.exit_code,e.synthetic";

    pub(super) fn read(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            role: row.get(at)?,
            kind: row.get(at + 1)?,
            tool: row.get(at + 2)?,
            ok: row.get(at + 3)?,
            exit_code: row.get(at + 4)?,
            synthetic: row.get::<_, Option<bool>>(at + 5)?.unwrap_or(false),
        })
    }
}

impl std::fmt::Display for What {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tool = self.tool.as_deref().unwrap_or("a tool");
        match self.kind.as_deref() {
            Some("message") if self.synthetic => {
                write!(f, "{}, injected by the agent's program", self.role)
            }
            Some("message") => f.write_str(&self.role),
            Some("communication") => f.write_str("message between agents"),
            Some("tool_call" | "server_tool_call") => write!(f, "call of {tool}"),
            Some("tool_result" | "server_tool_result") => write!(f, "result of {tool}"),
            Some(_) => f.write_str("tool output"),
            None if self.role == "unknown" => f.write_str("record"),
            None => write!(f, "{} record", self.role),
        }?;
        match (self.exit_code, self.ok) {
            (Some(code), _) => write!(f, ", exit {code}"),
            (None, Some(false)) => f.write_str(", failed"),
            _ => Ok(()),
        }
    }
}

/// A place in the index: a transcript's ID, a record's number and an event's
/// ordinal in it. Each transcript is read in this order; `i64::MAX` as the
/// number says that none is left in the transcript.
pub type Position = (i64, i64, i64);

pub(super) fn is_true(value: &bool) -> bool {
    *value
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}

impl Hit {
    /// What a text says behind its reference: what it is, when, and how much
    /// of it follows.
    pub(super) fn heading(&self, day: Option<&str>) -> String {
        let mut line = format!("{} · {}", self.reference, self.what);
        if let Some(ts) = &self.ts {
            line += &format!(" · {}", time(ts, day));
        }
        if let Some(cut) = self.cut.first() {
            line += &format!(
                " · {} of {}{} bytes",
                number(cut.kept),
                if self.truncated { "over " } else { "" },
                number(cut.bytes)
            );
        }
        if !self.has.is_empty() {
            line += &format!(" · has: {}", self.has.join(", "));
        }
        if !self.match_located {
            line += " · matched in the log, not in the text shown";
        }
        line
    }

    /// The text, with a mark where it was cut, here or in the index.
    pub(super) fn marked(&self) -> String {
        let mark = |cut: bool| if cut { "…" } else { "" };
        let cut = self.cut.first();
        let before = mark(cut.is_some_and(|cut| cut.offset > 0));
        let after =
            mark(self.truncated || cut.is_some_and(|cut| cut.offset + cut.kept < cut.bytes));
        format!("{before}{}{after}", self.text)
    }
}

impl Print for Hit {
    fn kind(&self) -> &'static str {
        "hit"
    }

    fn text(&self, out: &mut String) {
        *out += &self.heading(None);
        out.push('\n');
        push_block(out, "    ", &self.marked());
    }
}

#[derive(Debug, Default)]
pub struct Coverage {
    pub incomplete: bool,
    pub continuation: Option<Continuation>,
    /// The time ran out before every selected record was read.
    pub out_of_time: bool,
    /// With it, how many records at most are still to be read.
    pub records_left: Option<usize>,
    pub unavailable_ranges: usize,
    /// Why the first of them could not be read.
    pub unavailable_reason: Option<String>,
    /// The source that this first cause lies in, if it is a whole one.
    pub unavailable_source: Option<std::path::PathBuf>,
    /// Source errors found by a page after its refresh.
    pub unreadable: std::collections::BTreeMap<std::path::PathBuf, (Status, String)>,
    pub records: usize,
    pub bytes: u64,
    /// Frames decoded for records, excluding manifest checks after a mismatch.
    pub decoded_frames: usize,
    /// `end.not_recorded`: what the answer took that an agent never writes.
    pub not_recorded: std::collections::BTreeMap<String, Vec<&'static str>>,
}

impl Coverage {
    /// Counts records whose log could not be read, the first for `reason`.
    pub(super) fn unavailable(&mut self, count: usize, reason: &anyhow::Error) {
        let source = self.source_of(reason);
        if self.unavailable_reason.is_none() {
            self.unavailable_reason = Some(redact(&format!("{reason:#}")));
            self.unavailable_source = source;
        }
        self.unavailable_ranges += count;
        self.incomplete = true;
    }

    /// Notes the source that an error of the answer lies in, if it is a whole
    /// one, and returns its file. Rule: docs/formats.md `source_read`.
    pub(super) fn source_of(&mut self, error: &anyhow::Error) -> Option<std::path::PathBuf> {
        let cause = error.downcast_ref::<Unreadable>()?;
        let slot = self.unreadable.entry(cause.file.clone());
        slot.or_insert_with(|| (cause.status, cause.reason.clone()));
        Some(cause.file.clone())
    }
}

/// A string shortened to fit: `field` is its JSON Pointer in the data record,
/// `bytes` the length of the whole string, and the record holds `kept` bytes of
/// it starting at `offset`.
#[derive(Clone, Debug, Serialize)]
pub struct Cut {
    pub field: String,
    pub bytes: usize,
    pub offset: usize,
    pub kept: usize,
}

pub const CURSOR_MISMATCH: &str =
    "cursor belongs to another query or index version; restart without --cursor";

/// What names a transcript `s` in a reference: its session ID, or its path
/// when several transcripts have that ID. Rule: docs/formats.md `reference`.
pub(super) const SELECTOR: &str = "iif(s.session_id<>'' AND (SELECT count(*) FROM transcripts n WHERE n.session_id=s.session_id)=1,s.session_id,s.path)";

/// A hit's columns, from `event_rows e` and `transcripts s`.
pub(super) fn columns() -> String {
    format!(
        "s.agent,s.session_id,s.path,{SELECTOR},e.line_no,e.ts,e.model,coalesce(e.id,0),e.transcript_id,coalesce(e.ordinal,0),{}",
        What::COLUMNS
    )
}

pub(super) const COLUMN_COUNT: usize = 16;

pub(super) fn hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<Hit> {
    let selector: String = row.get(3)?;
    let line_no: u64 = row.get(4)?;
    Ok(Hit {
        agent: row.get(0)?,
        session_id: row.get(1)?,
        path: row.get(2)?,
        line_no,
        ts: row.get(5)?,
        what: What::read(row, 10)?,
        model: row.get(6)?,
        text: String::new(),
        truncated: false,
        match_located: true,
        has: Vec::new(),
        reference: format!("{selector}:{line_no}"),
        cut: Vec::new(),
        ending: None,
        event_id: row.get(7)?,
        position: (row.get(8)?, row.get(4)?, row.get(9)?),
    })
}

/// A record's columns, from [`RECORDS`]: those of [`columns`] with its time
/// after them. It has the role and model of its first event; without one, a
/// record that states a request is the assistant's, with that request's model.
/// Rule: docs/formats.md `record_role`.
pub(super) fn record_columns() -> String {
    format!(
        "s.agent,s.session_id,s.path,{SELECTOR},r.line_no,NULL,iif(e.id IS NULL,q.model,e.model),coalesce(e.id,0),r.transcript_id,0,{},r.ts_ms",
        What::COLUMNS.replacen(
            "e.role",
            "coalesce(e.role,iif(q.id IS NULL,'unknown','assistant'))",
            1
        )
    )
}

pub(super) const RECORDS: &str = "records r JOIN transcripts s ON s.id=r.transcript_id
 LEFT JOIN event_rows e ON e.transcript_id=r.transcript_id AND e.line_no=r.line_no AND e.ordinal=0
 LEFT JOIN request_rows q ON q.transcript_id=r.transcript_id AND q.line_no=r.line_no";

pub(super) fn record(row: &rusqlite::Row<'_>) -> rusqlite::Result<Hit> {
    Ok(Hit {
        ts: milliseconds(row.get(COLUMN_COUNT)?),
        ..hit(row)?
    })
}

/// A record's time as an event's is stored.
pub(super) fn milliseconds(ts_ms: Option<i64>) -> Option<String> {
    ts_ms
        .and_then(|ms| Timestamp::from_millisecond(ms).ok())
        .map(stored_time)
}
