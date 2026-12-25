//! Which sources an answer names, and what it says of each. A source is one
//! root. Rules: the `source_` rows of docs/formats.md.

use crate::{
    adapters::{ADAPTERS, Adapter},
    archive::AGENTS,
    discovery::{Presence, Root, RootKind},
    output::quoted,
};
use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Missing,
    Unreadable,
    Unsupported,
    /// The agent's program writes a form its adapter does not know.
    Changed,
}

/// One entry of `end.refresh.sources`: its reason is all a caller reads, so it
/// says what to do.
#[derive(Clone, Debug, Serialize)]
pub struct Trouble {
    pub source: &'static str,
    pub path: String,
    pub status: Status,
    pub reason: String,
}

/// What a refresh saw of one root.
#[derive(Debug)]
pub struct Observed {
    pub root: Root,
    pub presence: Presence,
    /// The index holds rows read under this root.
    pub held: bool,
    /// What its listing says all of the newest sessions lack.
    pub sign: Option<&'static str>,
}

/// What a refresh saw of the archive.
#[derive(Clone, Debug)]
pub struct Archive {
    pub path: PathBuf,
    /// It was named with `--archive`.
    pub given: bool,
    pub presence: Presence,
    /// The index has read packs of it.
    pub held: bool,
}

const ARCHIVE: &str = "archive";

impl Archive {
    /// What is wrong with it, if anything is that an answer to `asked` could
    /// rest on: `files` are those that could not be read. Rule:
    /// docs/formats.md `pack_trouble`.
    pub fn trouble(&self, files: &[(PathBuf, Status, String)], asked: &Asked) -> Option<Trouble> {
        if !AGENTS.iter().any(|a| asked.about(RootKind::Agent(a))) {
            return None;
        }
        const KEPT: &str = "sessions that only it holds are searched as last read, and their records cannot be printed";
        let path = self.path.display();
        let (status, reason) = match &self.presence {
            Presence::Unchecked(error) => (
                Status::Unreadable,
                format!(
                    "cannot read {error}, so sessions that only a pack holds may be missing; make it readable and run this again"
                ),
            ),
            Presence::Missing if self.held => (
                Status::Missing,
                format!(
                    "{path} is gone: {KEPT}; restore or mount it, or name the directory that has the packs now with --archive. If they were removed for good, `index --full` with --archive and a directory of those that remain drops them"
                ),
            ),
            Presence::Missing if self.given => (
                Status::Missing,
                format!(
                    "nothing is at {path}, given as --archive; correct the path or leave --archive out"
                ),
            ),
            Presence::Missing => return None,
            Presence::Present => {
                let mut under: Vec<_> =
                    (files.iter().filter(|(f, ..)| f.starts_with(&self.path))).collect();
                under.sort_by_key(|(f, ..)| f);
                let (pack, status, error) = under.first()?;
                let pack = match under.len() {
                    1 => pack.display().to_string(),
                    n => format!("{n} packs, the first {}", pack.display()),
                };
                match status {
                    Status::Missing => (
                        Status::Missing,
                        format!(
                            "gone from the archive: {pack} ({error}); {KEPT}; put back what is gone. If it was removed for good, `index --full` with --archive {} drops what nothing else holds",
                            quoted(&path.to_string())
                        ),
                    ),
                    // It says what to do.
                    Status::Unsupported => {
                        (Status::Unreadable, format!("cannot read {pack}: {error}"))
                    }
                    _ => (
                        Status::Unreadable,
                        format!(
                            "cannot read {pack}: {error}, so sessions that only a pack holds may be missing; make it readable or, if `{}` calls it damaged, put a sound copy in its place",
                            self.verify()
                        ),
                    ),
                }
            }
        };
        Some(Trouble {
            source: ARCHIVE,
            path: path.to_string(),
            status,
            reason,
        })
    }
}

impl Archive {
    /// The command that says which packs are damaged.
    fn verify(&self) -> String {
        let path = self.path.to_string_lossy();
        format!("sessidx archive verify --archive {}", quoted(&path))
    }
}

/// What a command asked, which decides the sources its answer names.
#[derive(Clone, Copy, Default)]
pub struct Asked<'a> {
    /// The roots were given with `--root`.
    pub given: bool,
    /// `--agent`; empty for every agent.
    pub agents: &'a [&'static Adapter],
    /// The statement reads `typed_commands`.
    pub typed: bool,
}

impl Asked<'_> {
    fn about(&self, kind: RootKind) -> bool {
        match kind {
            _ if self.agents.is_empty() => true,
            RootKind::Agent(adapter) => self.agents.contains(&adapter),
            RootKind::Shell => false,
        }
    }
}

impl Observed {
    /// What is wrong with this root, if anything is: `files` are those under
    /// any root that could not be read.
    fn trouble(&self, given: bool, files: &[(PathBuf, Status, String)]) -> Option<Trouble> {
        let source = self.root.source.name();
        let path = self.root.path.display();
        let (status, reason) = match &self.presence {
            Presence::Unchecked(error) => (
                Status::Unreadable,
                format!(
                    "cannot read {error}. Make it readable and run the command again; until then it is searched as last indexed, if it was"
                ),
            ),
            Presence::Missing if self.held => (
                Status::Missing,
                format!(
                    "sessions were indexed from {path} and it is gone: they are searched as last read and nothing newer is. Restore or mount it; if it was removed on purpose, run `sessidx index --full` with a --root for each source that remains, which drops them"
                ),
            ),
            Presence::Missing if given => (
                Status::Missing,
                format!(
                    "nothing is at {path}, given as --root {source}={path}; correct the path or leave that --root out"
                ),
            ),
            Presence::Missing => return None,
            Presence::Present => {
                let under = files
                    .iter()
                    .filter(|(f, ..)| f.starts_with(&self.root.path));
                let mut under: Vec<_> = under.collect();
                under.sort_by_key(|(f, ..)| f);
                let (file, status, error) = under.first()?;
                if *status == Status::Unsupported {
                    return Some(Trouble {
                        source,
                        path: path.to_string(),
                        status: *status,
                        reason: format!("{}: {error}", file.display()),
                    });
                }
                let file = file.display();
                let (what, them, then) = match under.len() {
                    1 => (
                        file.to_string(),
                        "it",
                        "it is searched as last indexed, if it was",
                    ),
                    n => (
                        format!("{n} files under {path}, the first {file}"),
                        "them",
                        "they are searched as last indexed, if they were",
                    ),
                };
                (
                    Status::Unreadable,
                    format!(
                        "cannot read {what}: {error}. Make {them} readable and run the command again; until then {then}"
                    ),
                )
            }
        };
        Some(Trouble {
            source,
            path: path.to_string(),
            status,
            reason,
        })
    }
}

/// The sources to name, only those of the agents asked for, and whether one of
/// them leaves the answer incomplete.
pub fn troubles(
    observed: &[Observed],
    files: &[(PathBuf, Status, String)],
    asked: &Asked,
) -> (Vec<Trouble>, bool) {
    let mut named = Vec::new();
    let mut counted = false;
    for seen in observed {
        let shell = seen.root.source == RootKind::Shell;
        // The shell log matters only to a statement that reads it, or to a
        // caller who named it.
        if !asked.about(seen.root.source) || shell && !asked.given && !asked.typed {
            continue;
        }
        if let Some(trouble) = seen.trouble(asked.given, files) {
            counted |= trouble.status != Status::Unsupported;
            named.push(trouble);
        } else if shell && matches!(seen.presence, Presence::Missing) {
            // A statement that reads the relation asks for this source.
            counted = true;
            let path = seen.root.path.display();
            named.push(Trouble {
                source: seen.root.source.name(),
                path: path.to_string(),
                status: Status::Missing,
                reason: format!(
                    "no shell log is at {path}, so typed_commands is empty whatever was typed; if the shell hook writes elsewhere, pass --root shell=PATH with a --root for each session directory"
                ),
            });
        }
    }
    // An agent the caller names and that left nothing here: the answer about it
    // is empty because there was nothing to search.
    if asked.given {
        return (named, counted);
    }
    for &agent in asked.agents {
        let kind = RootKind::Agent(agent);
        let roots: Vec<&Observed> = observed.iter().filter(|o| o.root.source == kind).collect();
        let Some(first) = roots.first() else {
            continue;
        };
        if roots
            .iter()
            .all(|o| matches!(o.presence, Presence::Missing) && !o.held)
        {
            let paths: Vec<_> = roots
                .iter()
                .map(|o| o.root.path.display().to_string())
                .collect();
            counted = true;
            named.push(Trouble {
                source: agent.name,
                path: first.root.path.display().to_string(),
                status: Status::Missing,
                reason: format!(
                    "nothing is at {}, where {} keeps its history by default, so no log was read there. If it is kept elsewhere, pass --root {}=DIR for each of its directories, which replaces every default root",
                    paths.join(" or "),
                    agent.product,
                    agent.name
                ),
            });
        }
    }
    (named, counted)
}

/// The newest five sessions of an agent that hold ten records or more, among
/// its newest fifty, by the time of their first record, so that an old log
/// indexed late is not the newest. Then whether any session before them stated usage.
pub const WINDOW: &str = "WITH recent AS MATERIALIZED (
  SELECT newest.id,newest.started_at FROM (
   SELECT t.id,t.started_at FROM transcripts t WHERE t.agent=?1
   ORDER BY t.started_at DESC,t.id DESC LIMIT 50) newest
  WHERE (SELECT count(*) FROM (SELECT 1 FROM records r WHERE r.transcript_id=newest.id LIMIT 10))=10
  ORDER BY newest.started_at DESC,newest.id DESC LIMIT 5)
 SELECT count(*),
  total(EXISTS(SELECT 1 FROM event_rows e WHERE e.transcript_id=recent.id AND (e.kind='message' AND e.role='user' OR e.kind='communication'))),
  total(EXISTS(SELECT 1 FROM event_rows e WHERE e.transcript_id=recent.id AND (e.kind='message' AND e.role='assistant' OR e.kind='tool_call'))
    OR EXISTS(SELECT 1 FROM error_rows f WHERE f.transcript_id=recent.id)),
  total(EXISTS(SELECT 1 FROM event_rows e WHERE e.transcript_id=recent.id AND e.kind='tool_call')
    AND NOT EXISTS(SELECT 1 FROM event_rows e WHERE e.transcript_id=recent.id AND e.kind='tool_result')),
  total(EXISTS(SELECT 1 FROM request_rows q WHERE q.transcript_id=recent.id)
    OR EXISTS(SELECT 1 FROM error_rows f WHERE f.transcript_id=recent.id)),
  min(started_at)
 FROM recent";

pub const USED_BEFORE: &str =
    "SELECT EXISTS(SELECT 1 FROM transcripts t WHERE t.agent=?1 AND t.started_at<?2
  AND EXISTS(SELECT 1 FROM request_rows q WHERE q.transcript_id=t.id))";

/// What all of the newest sessions of `agent` lack, if they lack something an
/// agent always leaves. Rule: docs/formats.md `source_changed`.
fn sign(db: &Connection, agent: &str) -> Result<Option<&'static str>> {
    let (sessions, said, did, unanswered, used, oldest) =
        db.prepare_cached(WINDOW)?.query_row([agent], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, f64>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
    if sessions < 5 {
        return Ok(None);
    }
    Ok(if said == 0.0 {
        Some("no message from a user or another agent")
    } else if did == 0.0 {
        Some("no reply and no call")
    } else if unanswered == 5.0 {
        Some("calls and never a result")
    } else if used == 0.0
        && db
            .prepare_cached(USED_BEFORE)?
            .query_row((agent, oldest), |r| r.get(0))?
    {
        Some("no token usage, which earlier ones have")
    } else {
        None
    })
}

/// The agents asked for whose newest sessions no longer give what they did,
/// each at its first root that is there.
pub fn changed(
    db: &Connection,
    observed: &[Observed],
    agents: &[&'static Adapter],
) -> Result<Vec<Trouble>> {
    let asked = Asked {
        agents,
        ..Asked::default()
    };
    let mut named: Vec<Trouble> = Vec::new();
    let mut looked = BTreeSet::new();
    for seen in observed {
        let RootKind::Agent(adapter) = seen.root.source else {
            continue;
        };
        if !asked.about(seen.root.source) || !matches!(seen.presence, Presence::Present) {
            continue;
        }
        let first = looked.insert(adapter.name);
        // The index holds nothing of a session whose log was not found.
        let found = match seen.sign {
            Some(lacks) => Some((lacks, "what they hold is not searched")),
            None if first => sign(db, adapter.name)?
                .map(|lacks| (lacks, "`grep` and `show` still read the records")),
            None => None,
        };
        if let Some((lacks, then)) = found {
            named.push(Trouble {
                source: adapter.name,
                path: seen.root.path.display().to_string(),
                status: Status::Changed,
                reason: format!(
                    "the newest five sessions of {product} have {lacks}, so {product} may write a form this version of Sessidx does not know. Look for a newer Sessidx; {then}",
                    product = adapter.product
                ),
            });
        }
    }
    Ok(named)
}

/// One entry of `doctor` for every source, well or not.
#[derive(Serialize)]
pub struct SourceReport {
    pub source: &'static str,
    pub product: &'static str,
    pub level: Option<&'static str>,
    pub path: String,
    /// `ok`, `not_found`, or the status of its trouble.
    pub status: serde_json::Value,
    pub reason: Option<String>,
    pub files: i64,
    pub sessions: i64,
    /// The time of the newest indexed record, a shell log's newest day.
    pub newest: Option<String>,
    pub not_recorded: &'static [&'static str],
}

pub fn report(
    db: &Connection,
    observed: &[Observed],
    files: &[(PathBuf, Status, String)],
    changed: &[Trouble],
    archive: Option<&Archive>,
    given: bool,
) -> Result<Vec<SourceReport>> {
    let indexed: Vec<(PathBuf, i64, Option<String>)> = db
        .prepare(
            "SELECT f.path,count(t.id),
                    coalesce(max(t.max_ts),(SELECT max(day) FROM typed_rows r WHERE r.file_id=f.id))
             FROM files f LEFT JOIN transcripts t ON t.file_id=f.id WHERE f.pack_id IS NULL GROUP BY f.id",
        )?
        .query_map([], |r| {
            Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let archive = archive
        .map(|seen| -> Result<_> {
            let trouble = seen.trouble(files, &Asked::default());
            let (sessions, newest) = db.query_row(
                "SELECT count(*),max(t.max_ts) FROM transcripts t JOIN files f ON f.id=t.file_id WHERE f.pack_id IS NOT NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(SourceReport {
                source: ARCHIVE,
                product: "packs of old logs",
                level: None,
                path: seen.path.display().to_string(),
                status: status(trouble.as_ref(), &seen.presence),
                reason: trouble.map(|t| t.reason),
                files: db.query_row("SELECT count(*) FROM packs", [], |r| r.get(0))?,
                sessions,
                newest,
                not_recorded: &[],
            })
        })
        .transpose()?;
    Ok(observed
        .iter()
        .map(|seen| {
            let under: Vec<_> = indexed
                .iter()
                .filter(|(path, ..)| path.starts_with(&seen.root.path))
                .collect();
            let path = seen.root.path.display().to_string();
            let trouble = seen
                .trouble(given, files)
                .or_else(|| changed.iter().find(|t| t.path == path).cloned());
            let (product, level, not_recorded) = match seen.root.source {
                RootKind::Agent(adapter) => {
                    (adapter.product, Some(adapter.level), adapter.not_recorded)
                }
                RootKind::Shell => ("shell log", None, &[] as &[_]),
            };
            SourceReport {
                source: seen.root.source.name(),
                product,
                level,
                path,
                status: status(trouble.as_ref(), &seen.presence),
                reason: trouble.map(|t| t.reason),
                files: under.len() as i64,
                sessions: under.iter().map(|(_, sessions, _)| sessions).sum(),
                newest: under.iter().filter_map(|(.., at)| at.clone()).max(),
                not_recorded,
            }
        })
        .chain(archive)
        .collect())
}

fn status(trouble: Option<&Trouble>, presence: &Presence) -> serde_json::Value {
    match (trouble, presence) {
        (Some(t), _) => serde_json::json!(t.status),
        (None, Presence::Missing) => "not_found".into(),
        (None, _) => "ok".into(),
    }
}

/// What of `read`, the relations and columns an answer took, an agent that the
/// answer `covers` never writes, under the name it was read by. A NULL cannot
/// say this where there is no row. Rule: docs/formats.md `not_recorded`.
pub fn not_recorded<'a>(
    read: impl IntoIterator<Item = (&'a str, &'a str)> + Clone,
    mut covers: impl FnMut(&Adapter) -> Result<bool>,
) -> Result<BTreeMap<String, Vec<&'static str>>> {
    let mut named: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
    for adapter in ADAPTERS {
        let never: BTreeSet<String> = read
            .clone()
            .into_iter()
            .flat_map(|(relation, column)| {
                adapter
                    .not_recorded
                    .iter()
                    .filter_map(move |entry| listed(entry, relation, column))
            })
            .collect();
        if never.is_empty() || !covers(adapter)? {
            continue;
        }
        for name in never {
            named.entry(name).or_default().push(adapter.name);
        }
    }
    Ok(named)
}

/// The name `entry` gives to a read of `column` of `relation`, if it lists it.
/// `request_passes` repeats the columns of `requests`, so their entries hold
/// for both.
fn listed(entry: &str, relation: &str, column: &str) -> Option<String> {
    let (of, field) = match entry.split_once('.') {
        Some((of, field)) => (of, Some(field)),
        None => (entry, None),
    };
    if of != relation && !(of == "requests" && relation == "request_passes") {
        return None;
    }
    let Some(field) = field else {
        return Some(relation.to_owned());
    };
    let matches = match field.strip_suffix('*') {
        Some(start) => column.starts_with(start),
        None => column == field,
    };
    matches.then(|| format!("{relation}.{column}"))
}
