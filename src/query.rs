mod grep;
mod page;
mod ranges;
mod resume;
mod search;
mod session;
mod show;
mod terms;

use crate::{
    adapters::{self, Adapter},
    model::{SessionKind, name},
    normalize::stored_time,
};
use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
pub use grep::scan;
use jiff::{Timestamp, civil::DateTime, tz::Offset};
pub use page::{CURSOR_MISMATCH, Coverage, Cut, Hit, Position, What};
pub use resume::Continuation;
use rusqlite::{Connection, types::Value};
pub use search::{
    EXCERPT_BYTES, EndedBy, FilteredOut, Listing, Nothing, Ranked, SearchPage, Session, newest,
    search,
};
use serde::Serialize;
pub use session::Head;
pub use show::{Ask, Block, Body, Next, Place, Reading, Scope, Speaker, show};
use std::time::Instant;
pub use terms::{Terms, fts_query, shown};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    Tool,
    System,
    Developer,
    Unknown,
}

#[derive(Args, Clone, Debug, Default, Serialize)]
pub struct Filters {
    #[arg(skip)]
    #[serde(skip)]
    pub roots: std::sync::Arc<[crate::discovery::Root]>,
    #[arg(long, value_parser = adapters::agent(), help = format!("Only this agent ({}); repeat for a union", adapters::names()))]
    pub agent: Vec<&'static Adapter>,
    /// Only events from this speaker
    #[arg(long, value_enum)]
    pub role: Option<Role>,
    /// Only sessions started on their own (main) or that their agent's log records as spawned
    /// by another session of the same agent (subagent)
    #[arg(long, value_enum)]
    pub session_kind: Option<SessionKind>,
    /// Only events at or after this time: YYYY-MM-DD, YYYY-MM-DDTHH:MM or with seconds, in UTC
    /// unless it names a zone as RFC 3339 does
    #[arg(long, value_name = "TIME", value_parser = date)]
    pub since: Option<Timestamp>,
    /// Only events before this time, written as for --since
    #[arg(long, value_name = "TIME", value_parser = date)]
    pub until: Option<Timestamp>,
    /// Only transcripts that started in DIR or below it
    #[arg(long, value_name = "DIR", value_parser = directory)]
    pub cwd: Option<String>,
    /// A whole ID or codex://threads/ID link selects a session. A path selects
    /// one transcript. A record reference selects the same as its ID or path
    #[arg(long, value_name = "ID|PATH")]
    pub session: Option<String>,
}

/// A directory as sessions record theirs. An absolute path stays as given, since
/// a session's directory can be gone; any other is read from where the command
/// runs. Rule: docs/formats.md `cwd_prefix`.
fn directory(given: &str) -> Result<String> {
    if given.starts_with('/') {
        return Ok(given.into());
    }
    match std::fs::canonicalize(given) {
        Ok(path) if path.is_dir() => Ok(path.to_string_lossy().into()),
        _ => anyhow::bail!(
            "no such directory from here; give an absolute path, which can name one that is gone"
        ),
    }
}

impl Filters {
    /// Every filter, over events `e` joined to their transcripts `s`.
    pub fn sql(&self, db: &Connection) -> Result<(String, Vec<Value>)> {
        let (sessions, mut args) = self.session_sql(db)?;
        let (events, event_args) = self.event_sql();
        args.extend(event_args);
        Ok((format!("{sessions} AND {events}"), args))
    }

    /// The filters on events `e` themselves: role and time.
    pub fn event_sql(&self) -> (String, Vec<Value>) {
        all(self.event_conditions())
    }

    /// `--since` in the stored timestamp format.
    pub fn since(&self) -> Option<String> {
        self.since.map(stored_time)
    }

    /// `--until` in the stored timestamp format.
    pub fn until(&self) -> Option<String> {
        self.until.map(stored_time)
    }

    /// The filters on transcripts `s`: agent, kind, selector, and directory.
    pub fn session_sql(&self, db: &Connection) -> Result<(String, Vec<Value>)> {
        Ok(all(self.session_conditions(db)?))
    }

    /// Each option given that filters events `e` themselves.
    fn event_conditions(&self) -> Vec<Condition> {
        let mut conditions = Vec::new();
        if let Some(role) = self.role {
            conditions.push(Condition {
                option: "--role",
                sql: "e.role=?".into(),
                args: vec![Value::Text(name(role))],
            });
        }
        for (option, op, value) in [
            ("--since", ">=", self.since()),
            ("--until", "<", self.until()),
        ] {
            if let Some(value) = value {
                conditions.push(Condition {
                    option,
                    sql: format!("e.ts{op}?"),
                    args: vec![Value::Text(value)],
                });
            }
        }
        conditions
    }

    /// Each option given that filters transcripts `s`.
    fn session_conditions(&self, db: &Connection) -> Result<Vec<Condition>> {
        let mut conditions = Vec::new();
        if !self.agent.is_empty() {
            conditions.push(Condition {
                option: "--agent",
                sql: format!("s.agent IN ({})", vec!["?"; self.agent.len()].join(",")),
                args: self
                    .agent
                    .iter()
                    .map(|a| Value::Text(a.name.into()))
                    .collect(),
            });
        }
        if let Some(kind) = self.session_kind {
            conditions.push(Condition {
                option: "--session-kind",
                sql: "s.session_kind=?".into(),
                args: vec![Value::Text(name(kind))],
            });
        }
        if let Some(session) = &self.session {
            let transcripts = session_transcripts(db, session)?;
            conditions.push(Condition {
                option: "--session",
                sql: format!("s.id IN ({})", vec!["?"; transcripts.len()].join(",")),
                args: transcripts.into_iter().map(Value::Integer).collect(),
            });
        }
        if let Some(cwd) = &self.cwd {
            conditions.push(Condition {
                option: "--cwd",
                sql: "(s.cwd=? OR substr(s.cwd,1,length(?)+1)=?||'/')".into(),
                args: vec![Value::Text(cwd.trim_end_matches('/').to_owned()); 3],
            });
        }
        Ok(conditions)
    }

    /// Each filter option given, with the condition it puts on events `e`
    /// joined to their transcripts `s`.
    pub(crate) fn conditions(&self, db: &Connection) -> Result<Vec<Condition>> {
        let mut conditions = self.session_conditions(db)?;
        conditions.extend(self.event_conditions());
        Ok(conditions)
    }
}

/// One condition of a query with its arguments, under the filter option that
/// asked for it.
pub(crate) struct Condition {
    pub option: &'static str,
    pub sql: String,
    pub args: Vec<Value>,
}

/// The conjunction of `conditions`, true when there are none.
fn all(conditions: Vec<Condition>) -> (String, Vec<Value>) {
    let mut sql = vec!["1=1".to_owned()];
    let mut args = Vec::new();
    for condition in conditions {
        sql.push(condition.sql);
        args.extend(condition.args);
    }
    (sql.join(" AND "), args)
}

/// Whether the source line of event `e` holds a `sessidx` tool call whose
/// result its transcript does not hold yet, such as the call running the
/// lookup itself, which its own refresh indexed. Search and grep pass such a
/// line over. Referencing `k.event_id=c.id` inside the inner `NOT EXISTS` is
/// what keeps SQLite probing the covering partial index `commands_sessidx`
/// before evaluating the correlated `events_call` subquery, keeping
/// non-`sessidx` candidates off `events_call` and `c`'s table row. Rule:
/// docs/formats.md `in_flight_lookup`.
pub const IN_FLIGHT_LOOKUP: &str = "EXISTS (SELECT 1 FROM event_rows c JOIN command_rows k ON k.event_id=c.id
  WHERE c.transcript_id=e.transcript_id AND c.line_no=e.line_no AND k.program='sessidx'
  AND NOT EXISTS (SELECT 1 FROM event_rows r WHERE k.event_id=c.id AND r.call_id=c.call_id AND r.kind='tool_result' AND r.transcript_id=c.transcript_id))";

/// A transcript that a session selector names.
struct Named {
    id: i64,
    session_id: String,
    path: String,
    key: i64,
}

/// What a target names and, behind a colon, the line or the two lines of a
/// range in it. Rule: docs/formats.md `reference`.
pub(crate) fn split_reference(target: &str) -> (&str, Option<(i64, i64)>) {
    let lines = |lines: &str| -> Option<(i64, i64)> {
        let line = |s: &str| {
            (s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse().ok())
                .flatten()
        };
        match lines.split_once('-') {
            Some((first, last)) => Some((line(first)?, line(last)?)),
            None => line(lines).map(|line| (line, line)),
        }
    };
    match target.rsplit_once(':') {
        Some((selector, behind)) if let Some(lines) = lines(behind) => (selector, Some(lines)),
        _ => (target, None),
    }
}

/// The transcripts a session selector names, in the order they began.
fn named(db: &Connection, selector: &str) -> Result<Vec<Named>> {
    let (selector, _) = split_reference(selector);
    let (id, agent, link) = adapters::ADAPTERS
        .iter()
        .find_map(|a| {
            a.links.iter().find_map(|&link| {
                selector
                    .strip_prefix(link)
                    .map(|id| (id, Some(a.name), link))
            })
        })
        .unwrap_or((selector, None, ""));
    let named = matching(db, id, agent)?;
    if !named.is_empty() {
        return Ok(named);
    }
    let Some(whole) = only_begun(db, id)? else {
        return Err(unmatched(selector));
    };
    let parts = matching(db, &whole, agent)?;
    if parts.is_empty() {
        return Err(unmatched(selector));
    }
    let mut message = format!(
        "session selector {selector} names no indexed transcript, because a selector is a whole session ID; the only indexed one that begins with it is {link}{whole}"
    );
    if !one_session(&parts) {
        message += &format!(", but {}", ambiguous(&whole, &parts));
    }
    anyhow::bail!(message)
}

fn matching(db: &Connection, id: &str, agent: Option<&str>) -> Result<Vec<Named>> {
    let selector = if id.starts_with('/') && agent.is_none() {
        "s.path=?1"
    } else {
        "s.session_id=?1 AND ?1<>''"
    };
    Ok(db
        .prepare_cached(&format!(
            "SELECT s.id,s.session_id,s.path,{} FROM transcripts s
             WHERE {selector} AND (?2 IS NULL OR s.agent=?2) ORDER BY s.started_at,s.path",
            session::key()
        ))?
        .query_map([Some(id), agent], |r| {
            Ok(Named {
                id: r.get(0)?,
                session_id: r.get(1)?,
                path: r.get(2)?,
                key: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The session ID that begins with `start`, if only one does. Rule:
/// docs/formats.md `unmatched_selector`.
fn only_begun(db: &Connection, start: &str) -> Result<Option<String>> {
    let mut begun: Vec<String> = db
        .prepare("SELECT DISTINCT session_id FROM transcripts WHERE session_id>? ORDER BY session_id LIMIT 2")?
        .query_map([start], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    begun.retain(|id| id.starts_with(start));
    Ok(begun.pop().filter(|_| begun.is_empty()))
}

/// The one transcript that holds the record or range of a reference.
fn named_one(db: &Connection, selector: &str) -> Result<i64> {
    match named(db, selector)?.as_slice() {
        [one] => Ok(one.id),
        several => {
            let paths: Vec<&str> = several.iter().map(|t| t.path.as_str()).collect();
            anyhow::bail!(
                "session ID {selector} names {} transcripts, which each number their own lines; pass PATH:LINE with the path of the one you mean: {}",
                paths.len(),
                paths.join(", ")
            )
        }
    }
}

/// The error for an ID that names several transcripts where one is needed:
/// parts of one session, to be read in turn, or different sessions, of which
/// the caller picks one.
fn ambiguous(selector: &str, named: &[Named]) -> anyhow::Error {
    let paths: Vec<&str> = named.iter().map(|t| t.path.as_str()).collect();
    let (count, paths) = (paths.len(), paths.join(", "));
    if one_session(named) {
        anyhow::anyhow!(
            "session ID {selector} names {count} transcripts, parts of one session; read them one after the other by path, in the order they began: {paths}"
        )
    } else {
        anyhow::anyhow!(
            "session ID {selector} names {count} transcripts of different sessions, whose agents or parents differ; pass the path of the one you mean: {paths}"
        )
    }
}

fn one_session(named: &[Named]) -> bool {
    named.iter().all(|t| t.key == named[0].key)
}

/// The transcripts a session selector opens, in the order they began: a
/// session that goes on in another file has one for each. Rule:
/// docs/formats.md `session_selector`.
pub fn session_transcripts(db: &Connection, selector: &str) -> Result<Vec<i64>> {
    let named = named(db, selector)?;
    if !one_session(&named) {
        return Err(ambiguous(selector, &named));
    }
    Ok(named.into_iter().map(|t| t.id).collect())
}

/// What `sql --bind-session` binds: the session ID of a selector's
/// transcripts, and its one transcript, or the error for a statement that
/// reads `:transcript_id` when there are several.
pub fn session_binding(db: &Connection, selector: &str) -> Result<(String, Result<i64>)> {
    let named = named(db, selector)?;
    if !one_session(&named) {
        return Err(ambiguous(selector, &named));
    }
    let transcript = match named.as_slice() {
        [one] => Ok(one.id),
        several => Err(ambiguous(selector, several)),
    };
    Ok((named[0].session_id.clone(), transcript))
}

/// A selector that names no transcript fails rather than selecting nothing,
/// because an empty complete result reads as absence. Rule: docs/formats.md
/// `unmatched_selector`.
pub(super) fn unmatched(selector: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "session selector {selector} names no indexed transcript; a selector is a whole session ID, transcript path, or codex://threads/ link, not a prefix; its transcript may not be indexed yet, which sessidx index finishes, or may have been deleted, or moved, as Codex moves the log of a thread it archives, which the session ID in the log's file name still opens; find an indexed session's ID with sessidx search or sessidx sql"
    )
}

/// Parses `--since` and `--until`: RFC 3339, or a date or time in UTC, as every
/// time that is printed. Rule: docs/formats.md `utc_time`.
pub fn date(s: &str) -> Result<Timestamp> {
    if let Ok(time) = s.parse() {
        return Ok(time);
    }
    let time = ["%Y-%m-%d", "%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S"]
        .iter()
        .find_map(|format| DateTime::strptime(format, s).ok())
        .context("a time must be YYYY-MM-DD, YYYY-MM-DDTHH:MM[:SS] in UTC, or RFC 3339")?;
    Ok(Offset::UTC.to_timestamp(time)?)
}

/// Whether a statement ended because its time ran out.
fn interrupted(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
}

/// Runs `work` with SQLite interrupting any statement still running at
/// `deadline`, and returns `None` when it interrupted one. The handler is
/// removed after an error too, because a caller may query the connection past
/// the deadline, as `search` does to choose its recovery.
pub(crate) fn with_deadline<T>(
    db: &mut Connection,
    deadline: Instant,
    work: impl FnOnce(&Connection) -> Result<T>,
) -> Result<Option<T>> {
    db.progress_handler(1000, Some(move || Instant::now() >= deadline))?;
    let result = work(db);
    db.progress_handler(0, None::<fn() -> bool>)?;
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.downcast_ref::<rusqlite::Error>().is_some_and(interrupted) => Ok(None),
        Err(e) => Err(e),
    }
}
