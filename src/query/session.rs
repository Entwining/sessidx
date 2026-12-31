use super::page::is_false;
use crate::output::{counted, directory, first_chars, one_line, span};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

/// How much of its first message says what a session is about.
const ABOUT_CHARS: usize = 160;

/// Transcripts `s` and `n` of one session. Rule: docs/formats.md `session_selector`.
pub(super) const SAME_SESSION: &str = "n.session_id=s.session_id AND n.agent=s.agent
    AND n.parent_session_id IS s.parent_session_id AND (s.session_id<>'' OR n.id=s.id)";

/// Use the lowest transcript key in this snapshot, even when a filter leaves
/// that transcript out. Usually the session ID index has no earlier entry.
pub(super) fn key() -> String {
    format!(
        "coalesce((SELECT min(n.id) FROM transcripts n WHERE {SAME_SESSION} AND n.id<s.id),s.id)"
    )
}

/// A session as one transcript holds it, for a caller who is to recognize it.
/// Rule: docs/formats.md `session_topic`.
#[derive(Debug, Serialize)]
pub struct Head {
    pub agent: String,
    pub session_id: String,
    pub session_kind: String,
    pub parent_session_id: Option<String>,
    pub path: String,
    /// The agent's file is gone, and a pack holds the log. Rule:
    /// docs/formats.md `session_archived`.
    #[serde(skip_serializing_if = "is_false")]
    pub archived: bool,
    pub cwd: Option<String>,
    /// The times of its first and its last record.
    pub started_at: Option<String>,
    pub max_ts: Option<String>,
    /// Those of the user, the assistant and other agents, without injected text.
    pub messages: usize,
    /// The beginning of the first message that no program injected, or of the
    /// first message from another agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// What names it in a command.
    #[serde(rename = "ref")]
    pub reference: String,
    /// How many transcripts share this session, when it continues in another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcripts: Option<usize>,
}

/// The user's messages of transcript `?1`, counted from the index that holds
/// them, and the assistant's and other agents', from the daily sums.
pub(super) const USER_MESSAGES: &str =
    "(SELECT count(*) FROM event_rows WHERE transcript_id=?1 AND role='user' AND synthetic=0)";
pub(super) const ASSISTANT_MESSAGES: &str = "(SELECT coalesce(sum(events),0) FROM daily_counts WHERE transcript_id=?1 AND kind='message' AND role='assistant')";
const AGENT_MESSAGES: &str = "(SELECT coalesce(sum(events),0) FROM daily_counts WHERE transcript_id=?1 AND kind='communication')";

/// Whether a pack holds the log of the transcript `s`.
pub(super) const ARCHIVED: &str = "(SELECT pack_id IS NOT NULL FROM files WHERE id=s.file_id)";

impl Head {
    pub(super) fn read(db: &Connection, transcript: i64) -> Result<Self> {
        Ok(db.prepare_cached(&format!(
            "SELECT s.agent,s.session_id,s.session_kind,s.parent_session_id,s.path,s.cwd,s.started_at,s.max_ts,
                    {USER_MESSAGES}+{ASSISTANT_MESSAGES}+{AGENT_MESSAGES},{ARCHIVED},
                    count(*) FILTER (WHERE {SAME_SESSION}),count(*)
             FROM transcripts s CROSS JOIN transcripts n ON n.session_id=s.session_id
             WHERE s.id=?1 GROUP BY s.id"
        ))?
        .query_row([transcript], |r| {
            let session_id: String = r.get(1)?;
            let parts: usize = r.get(10)?;
            let all: usize = r.get(11)?;
            Ok(Self {
                agent: r.get(0)?,
                reference: r.get(if !session_id.is_empty() && parts == all { 1 } else { 4 })?,
                session_id,
                session_kind: r.get(2)?,
                parent_session_id: r.get(3)?,
                path: r.get(4)?,
                cwd: r.get::<_, Option<String>>(5)?.filter(|cwd| !cwd.is_empty()),
                started_at: r.get(6)?,
                max_ts: r.get(7)?,
                messages: r.get(8)?,
                archived: r.get(9)?,
                about: None,
                transcripts: (parts > 1).then_some(parts),
            })
        })?)
    }

    pub(super) fn with_topic(db: &Connection, transcript: i64) -> Result<Self> {
        let first = |condition: &str| -> Result<Option<String>> {
            Ok(db
                .prepare_cached(&format!(
                    "SELECT t.text FROM event_rows e CROSS JOIN events_text_base t ON t.event_id=e.id
                     WHERE e.transcript_id=? AND {condition} ORDER BY e.line_no LIMIT 1"
                ))?
                .query_row([transcript], |r| r.get(0))
                .optional()?)
        };
        let text = match first("e.role='user' AND e.synthetic=0")? {
            Some(text) => Some(text),
            None => first("e.kind='communication'")?,
        };
        Ok(Self {
            about: text.map(|text| start(&text, ABOUT_CHARS)),
            ..Self::read(db, transcript)?
        })
    }

    /// Whose session it is, when and where it ran, and how long it is.
    pub(super) fn line(&self) -> String {
        let kind = match (self.session_kind.as_str(), &self.parent_session_id) {
            ("subagent", Some(parent)) => format!("subagent of {parent}"),
            ("unknown", _) => "session of unknown kind".into(),
            (kind, _) => kind.to_owned(),
        };
        let cwd = self.cwd.as_deref();
        let mut line = format!(
            "{} · {} · {} · {} · {}",
            self.agent,
            one_line(&kind),
            span(self.started_at.as_deref(), self.max_ts.as_deref()),
            cwd.map_or_else(|| "no directory recorded".into(), directory),
            counted(self.messages, "message", "messages")
        );
        if let Some(n) = self.transcripts {
            line += &format!(" · one of {n} transcripts");
        }
        line
    }
}

/// The first `limit` characters of a text as one line.
pub(super) fn start(text: &str, limit: usize) -> String {
    // Spaces in a row are dropped, so more than `limit` characters are read.
    let (head, _) = first_chars(text.trim_start(), 4 * limit);
    let line = one_line(head);
    match first_chars(&line, limit) {
        (_, true) if head.len() == text.trim_start().len() => line,
        (cut, _) => format!("{cut}…"),
    }
}
