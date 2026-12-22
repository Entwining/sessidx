mod grep;
mod page;
mod ranges;
mod resume;
mod search;
mod show;

use crate::{
    adapters::{self, Adapter},
    model::{SessionKind, name},
    normalize::stored_time,
};
use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
pub use grep::scan;
use jiff::{
    Timestamp,
    civil::{Date, Time},
    tz::Offset,
};
pub use page::{Body, CURSOR_MISMATCH, Coverage, Cut, Hit, Position};
pub(crate) use page::{PAGE_BYTES, line_len};
pub use resume::{Continuation, Part};
use rusqlite::{Connection, types::Value};
pub use search::{EXCERPT_BYTES, SearchPage, Session, fts_query, search, terms};
use serde::Serialize;
pub use show::{show, show_messages};
use std::time::Instant;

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
    #[arg(long, value_parser = adapters::agent(), help = format!("Only this agent ({}); repeat for a union", adapters::names()))]
    pub agent: Vec<&'static Adapter>,
    /// Only events from this speaker
    #[arg(long, value_enum)]
    pub role: Option<Role>,
    /// Only sessions started on their own (main) or that their agent's log records as spawned
    /// by another session of the same agent (subagent)
    #[arg(long, value_enum)]
    pub session_kind: Option<SessionKind>,
    /// Only events at or after this RFC 3339 time or UTC YYYY-MM-DD date
    #[arg(long, value_name = "TIME", value_parser = date)]
    pub since: Option<Timestamp>,
    /// Only events before this RFC 3339 time or UTC YYYY-MM-DD date
    #[arg(long, value_name = "TIME", value_parser = date)]
    pub until: Option<Timestamp>,
    /// Only sessions whose working directory is DIR or below it
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<String>,
    /// Only this session, by its whole native ID, transcript path, or codex://threads/ID link
    #[arg(long, value_name = "ID|PATH")]
    pub session: Option<String>,
}

impl Filters {
    pub fn narrowed(&self) -> bool {
        !self.agent.is_empty()
            || self.since.is_some()
            || self.until.is_some()
            || self.cwd.is_some()
            || self.session.is_some()
    }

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
    parent: Option<String>,
}

/// The transcripts a session selector names, in the order they began.
fn named(db: &Connection, selector: &str) -> Result<Vec<Named>> {
    let reference = show::reference(selector).filter(|(path, _)| {
        let Some((file, _)) = path.rsplit_once('#') else {
            return false;
        };
        let file = std::path::Path::new(file);
        adapters::ADAPTERS
            .iter()
            .any(|a| matches!(a.find, adapters::Find::Database(db) if file.ends_with(db.file)))
    });
    let selector = reference.map_or(selector, |(path, _)| path);
    let id = adapters::ADAPTERS
        .iter()
        .flat_map(|a| a.links)
        .find_map(|link| selector.strip_prefix(link))
        .unwrap_or(selector);
    let named: Vec<Named> = db
        .prepare_cached(
            "SELECT id,session_id,path,parent_session_id FROM transcripts WHERE session_id=? OR path=? ORDER BY started_at,path",
        )?
        .query_map([id, selector], |r| {
            Ok(Named {
                id: r.get(0)?,
                session_id: r.get(1)?,
                path: r.get(2)?,
                parent: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    if named.is_empty() {
        return Err(unmatched(selector));
    }
    if let Some((path, line)) = reference {
        show::window(db, (named[0].id, path, line), 0, i64::MAX)?;
    }
    Ok(named)
}

/// The error for an ID that names several transcripts where one is needed:
/// parts of one session, to be read in turn, or different sessions, of which
/// the caller picks one.
fn ambiguous(selector: &str, named: &[Named]) -> anyhow::Error {
    let paths: Vec<&str> = named.iter().map(|t| t.path.as_str()).collect();
    let (count, paths) = (paths.len(), paths.join(", "));
    if of_one_parent(named) {
        anyhow::anyhow!(
            "session ID {selector} names {count} transcripts, parts of one session; read them one after the other by path, in the order they began: {paths}"
        )
    } else {
        anyhow::anyhow!(
            "session ID {selector} names {count} transcripts of different sessions, whose parents differ; pass the path of the one you mean: {paths}"
        )
    }
}

fn of_one_parent(named: &[Named]) -> bool {
    named.iter().all(|t| t.parent == named[0].parent)
}

/// The transcripts a session selector opens, in the order they began: a
/// session that goes on in another file has one for each. Claude Code's
/// subagent IDs are unique only within their parent session, so an ID whose
/// transcripts name different parents is refused with their paths rather than
/// merged. Rule: docs/formats.md `session_selector`.
pub fn session_transcripts(db: &Connection, selector: &str) -> Result<Vec<i64>> {
    let named = named(db, selector)?;
    if !of_one_parent(&named) {
        return Err(ambiguous(selector, &named));
    }
    Ok(named.into_iter().map(|t| t.id).collect())
}

/// What `sql --bind-session` binds: the session ID of a selector's
/// transcripts, and its one transcript, or the error for a statement that
/// reads `:transcript_id` when there are several.
pub fn session_binding(db: &Connection, selector: &str) -> Result<(String, Result<i64>)> {
    let named = named(db, selector)?;
    if !of_one_parent(&named) {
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

/// Parses `--since` and `--until`: RFC 3339, or a UTC date.
pub fn date(s: &str) -> Result<Timestamp> {
    if let Ok(time) = s.parse() {
        return Ok(time);
    }
    let day = Date::strptime("%Y-%m-%d", s).context("date must be RFC 3339 or YYYY-MM-DD")?;
    Ok(Offset::UTC.to_timestamp(day.to_datetime(Time::midnight()))?)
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
        Err(e)
            if matches!(
                e.downcast_ref::<rusqlite::Error>(),
                Some(rusqlite::Error::SqliteFailure(f, _))
                    if f.code == rusqlite::ErrorCode::OperationInterrupted
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
