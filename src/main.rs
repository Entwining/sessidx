#![warn(clippy::unwrap_used)]

mod answer;

use answer::{More, Page, Summary, emit, merge, rows, searched, status};
use anyhow::{Context, Result};
use clap::{
    Parser, Subcommand,
    builder::RangedU64ValueParser,
    error::{ContextKind, ContextValue, ErrorKind},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sessidx::{
    adapters::{self, Adapter},
    archive,
    counting::{self, By, Metric},
    discovery::{self, Root, RootKind},
    memory,
    output::{ErrorText, Format, Invocation, counted, number},
    query::{self, Ask, Block, Coverage, EndedBy, Filters, Terms, shown},
    reads,
    sources::{self, Asked},
    store::{ArchiveDir, Refresh, Store},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    time::Instant,
};

#[derive(Parser)]
#[command(
    version,
    about = format!("Local session index for {}", products()),
    after_help = "Examples:\n  sessidx search 'instruction hash'\n  sessidx grep 'Script error:' --agent codex\n  sessidx show SESSION:42\n  sessidx count commands --program rg\n  sessidx sql 'SELECT role,count(*) FROM events GROUP BY role'\n  sessidx memory 'review preference'\n  sessidx index\n  sessidx doctor"
)]
struct Cli {
    /// Index database to use instead of ~/.cache/sessidx/index.db
    #[arg(long, global = true, value_name = "PATH")]
    db: Option<PathBuf>,
    #[arg(long = "root", global = true, value_name = "SOURCE=PATH", value_parser = root, help = format!("Session directory of an agent ({}), or the shell log file (shell), to read instead of the defaults; repeat for each root", adapters::names()))]
    roots: Vec<Root>,
    /// Print JSON Lines instead of text (search, grep, show, memory); the other commands always print them
    #[arg(long, global = true)]
    json: bool,
    /// Archive directory to use instead of ~/.local/share/sessidx/archive; with --root, only one that this names or that this index has read before is read
    #[arg(long, global = true, value_name = "DIR")]
    archive: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

fn products() -> String {
    let names: Vec<_> = adapters::ADAPTERS.iter().map(|a| a.product).collect();
    names.join(", ")
}

/// The roots a command reads, whether `--root` gave them, and the archive.
struct Roots {
    list: Vec<Root>,
    given: bool,
    archive: PathBuf,
    archive_given: bool,
}

impl std::ops::Deref for Roots {
    type Target = [Root];
    fn deref(&self) -> &[Root] {
        &self.list
    }
}

impl Roots {
    /// What `--root` and `--archive` gave, or else the defaults. The index and
    /// the manifest of a pack name a log by its path, which has to be the same
    /// from every directory. Rule: docs/formats.md `root_absolute`.
    fn new(roots: Vec<Root>, archive: Option<PathBuf>, home: &Path) -> Result<Self> {
        let given = !roots.is_empty();
        let mut list = if given {
            roots
        } else {
            discovery::defaults(home)
        };
        for root in &mut list {
            root.path = absolute(&root.path)?;
        }
        Ok(Self {
            list,
            given,
            archive_given: archive.is_some(),
            archive: match archive {
                Some(archive) => absolute(&archive)?,
                None => home.join(".local/share/sessidx/archive"),
            },
        })
    }

    /// Refuses an agent asked for that `--root` leaves out, whose answer would
    /// be empty and say it is complete. Rule: docs/formats.md
    /// `source_root_left_out`.
    fn cover(&self, agents: &[&Adapter]) -> Result<()> {
        for agent in agents {
            anyhow::ensure!(
                !self.given || self.list.iter().any(|r| r.source.name() == agent.name),
                "--agent {name}, but no --root given is for {name}; add --root {name}=DIR",
                name = agent.name
            );
        }
        Ok(())
    }

    /// Refuses a statement that reads the shell log that `--root` leaves out,
    /// as [`Self::cover`] refuses an agent.
    fn cover_shell(&self, typed: bool) -> Result<()> {
        anyhow::ensure!(
            !(typed && self.given) || self.list.iter().any(|r| r.source == RootKind::Shell),
            "typed_commands is read, but no --root given is for the shell log; add --root shell=PATH"
        );
        Ok(())
    }

    /// Has `store` read the archive too. Roots of the caller's own replace the
    /// default one with the default roots. Rule: docs/formats.md `packed_log`.
    fn with_archive(&self, mut store: Store) -> Store {
        store.archive = (self.archive_given || !self.given).then(|| ArchiveDir {
            path: self.archive.clone(),
            given: self.archive_given,
        });
        store
    }

    fn asked<'a>(&self, agents: &'a [&'static Adapter], typed: bool) -> Asked<'a> {
        Asked {
            given: self.given,
            agents,
            typed,
        }
    }
}

/// One name for a directory from wherever it is given. Only a path that goes
/// up needs the file system for that, since what is above a link is above its
/// target, so any other keeps its links. Rule: docs/formats.md `root_absolute`.
fn absolute(path: &Path) -> Result<PathBuf> {
    // POSIX lets `//` at the start mean something else, and macOS does not.
    let path: PathBuf = std::path::absolute(path)?.components().collect();
    if path.components().any(|part| part == Component::ParentDir)
        && let Ok(real) = fs::canonicalize(&path)
    {
        return Ok(real);
    }
    Ok(path)
}

/// How many sessions, hits, or sections a page holds unless `--limit` says.
const LIMIT: usize = 20;
const MAX_LIMIT: usize = 1000;

fn limit() -> RangedU64ValueParser<usize> {
    RangedU64ValueParser::new().range(1..=MAX_LIMIT as u64)
}

#[derive(Subcommand)]
enum Command {
    /// Find sessions by words, best match first, or list the newest
    Search {
        /// Words and "quoted phrases" in one session, even in different transcripts. Each phrase stays in one message. OR separates alternatives, so A B OR C is (A and B) or C, and A (B OR C) is A with either. Without terms, list the newest sessions
        #[arg(value_name = "TERMS")]
        query: Option<String>,
        #[command(flatten)]
        filters: Filters,
        /// Maximum sessions, 1-1000; the page also ends within 24 KiB
        #[arg(long, default_value_t = LIMIT, value_parser = limit())]
        limit: usize,
    },
    /// Find every record that a regex matches, in the original logs
    Grep {
        /// Regular expression matched against the bytes of the log; an archived session lacks the reasoning that only its vendor can read
        pattern: String,
        #[command(flatten)]
        filters: Filters,
        /// Maximum records per page, 1-1000; a page also ends within 24 KiB
        #[arg(long, default_value_t = LIMIT, value_parser = limit())]
        limit: usize,
        /// Go on from the page whose status gave this, with the same command
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Read a session's conversation, a range of its lines, or whole records
    Show(Show),
    /// Count shell commands, tool failures, denials, token usage, or compactions by agent, model, role, week, or session kind
    Count {
        #[arg(value_enum)]
        metric: Metric,
        /// Comma-separated grouping; with no value, one total row [default: agent,model,role,week; for usage and compactions agent,model,week]
        #[arg(long, value_enum, value_delimiter = ',', num_args = 0..=1, action = clap::ArgAction::Set)]
        by: Option<Vec<By>>,
        /// Only shell calls that name this program, whether or not it ran
        #[arg(long, value_name = "NAME")]
        program: Option<String>,
        #[command(flatten)]
        filters: Filters,
    },
    /// Run one read-only SELECT/WITH over the refreshed index
    Sql {
        /// One SELECT or WITH statement over the relations that `sessidx skill show sql` lists
        query: String,
        /// Bind :session_id and :transcript_id to the session of this ID, reference, transcript path, or codex://threads/ link; the statement has to filter by one of them
        #[arg(long, value_name = "ID|PATH")]
        bind_session: Option<String>,
    },
    /// Search the memory files Claude Code and Codex keep in this home directory, read now and not indexed
    Memory {
        /// Terms as for search, matched ignoring case within one Markdown section
        #[arg(value_name = "TERMS")]
        query: String,
        /// Only this agent's memory; repeat for a union
        #[arg(long, value_parser = adapters::agent())]
        agent: Vec<&'static Adapter>,
        /// Maximum sections, 1-1000; the page also ends within 24 KiB
        #[arg(long, default_value_t = LIMIT, value_parser = limit())]
        limit: usize,
    },
    /// Index new logs without a time limit, and finish what an upgrade left to do
    Index {
        /// Rebuild the whole index from the logs
        #[arg(long)]
        full: bool,
    },
    /// Report every source, parse errors, and the unknown part of each counted population
    Doctor,
    /// Keep unredacted, compressed copies of old session logs (Claude Code, Codex, Pi, Copilot CLI), check them, or restore them
    Archive {
        #[command(subcommand)]
        command: ArchiveCommand,
    },
    /// Print or install the agent skill this version ships
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
}

#[derive(clap::Args)]
struct Show {
    /// SESSION for its conversation, SESSION:A-B for everything between two lines, SESSION:LINE for that record whole; a session is its ID, its transcript's path, or a codex://threads/ID link
    #[arg(required = true, value_name = "TARGET")]
    targets: Vec<String>,
    /// Start the conversation of the first target at this line
    #[arg(long, value_name = "LINE", value_parser = clap::value_parser!(i64).range(0..))]
    from: Option<i64>,
    /// Records to add on each side of a SESSION:LINE target, long texts cut as in a range
    #[arg(long, value_name = "N", default_value_t = 0)]
    around: usize,
    /// Only this speaker's messages of a conversation
    #[arg(long, value_enum)]
    role: Option<query::Speaker>,
    /// Print each text of a conversation or a range whole, over as many pages as that takes
    #[arg(long)]
    full: bool,
    /// Print the redacted records in the agent's own JSON shape
    #[arg(long)]
    raw: bool,
    /// Go on inside the first target, from the page whose status gave this
    #[arg(long)]
    cursor: Option<String>,
    /// Refused with what replaced it
    #[arg(long, hide = true)]
    messages: bool,
}

#[derive(Subcommand)]
enum ArchiveCommand {
    /// Write the sessions idle for 90 days that the archive does not hold yet as one new pack, without the reasoning that only a vendor can read; the originals stay
    Pack,
    /// Read every pack whole and compare it with its manifest
    Verify,
    /// Write the archived files of one session or pack into an empty directory
    Restore {
        /// A main session's ID, the original path of one of its files, or a pack's file name
        target: String,
        /// The directory to write into, which must be empty or not exist
        #[arg(long, value_name = "DIR")]
        to: PathBuf,
    },
}

#[derive(Subcommand)]
enum SkillCommand {
    /// Print the skill as Markdown, or one of the references it names
    Show {
        #[arg(value_enum)]
        reference: Option<Reference>,
    },
    /// Link ~/.claude/skills/sessidx and ~/.agents/skills/sessidx to the skill packaged beside this binary
    Install,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Reference {
    /// The relations that sql reads
    Sql,
    /// Counting with count and sql
    Counting,
}

fn root(s: &str) -> Result<Root, String> {
    let (source, path) = s.split_once('=').ok_or("expected SOURCE=PATH")?;
    let source = RootKind::named(source).ok_or_else(|| {
        let names: Vec<_> = RootKind::names().collect();
        format!("SOURCE '{source}' must be one of {}", names.join(", "))
    })?;
    // Rule: docs/formats.md `root_empty_path`.
    if path.is_empty() {
        return Err("PATH in SOURCE=PATH is empty".into());
    }
    Ok(Root {
        source,
        path: path.into(),
    })
}

/// Where a query goes on, bound to that query on one index.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor<T> {
    version: u8,
    scope: String,
    from: T,
}

const CURSOR_VERSION: u8 = 8;

fn scope(db: &rusqlite::Connection, request: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(request)?);
    let instance: String =
        db.query_row("SELECT instance FROM index_identity WHERE id=1", [], |r| {
            r.get(0)
        })?;
    hash.update(instance);
    Ok(hex::encode(&hash.finalize()[..16]))
}

/// Where the page that `cursor` asks for starts, or `None` for a first page.
fn resume<T: DeserializeOwned>(
    db: &rusqlite::Connection,
    cursor: Option<&str>,
    request: &Value,
) -> Result<Option<T>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let cursor: Cursor<T> = serde_json::from_str(cursor)
        .context("invalid cursor; restart the query without --cursor")?;
    anyhow::ensure!(
        cursor.version == CURSOR_VERSION && cursor.scope == scope(db, request)?,
        query::CURSOR_MISMATCH
    );
    Ok(Some(cursor.from))
}

/// The cursor of the page after one of `request`.
fn next(
    db: &rusqlite::Connection,
    request: &Value,
    from: Option<impl Serialize>,
) -> Result<Option<String>> {
    from.map(|from| {
        Ok(serde_json::to_string(&Cursor {
            version: CURSOR_VERSION,
            scope: scope(db, request)?,
            from,
        })?)
    })
    .transpose()
}

/// Writes the records of a maintenance command and its `end` record, and
/// returns its exit code: 0 with data, 1 without.
fn finish<T: Serialize>(
    kind: &str,
    records: &[T],
    refresh: Option<&Refresh>,
    coverage: &Coverage,
    extra: &Value,
    unit: &str,
) -> Result<i32> {
    for record in records {
        emit(kind, serde_json::to_value(record)?)?;
    }
    let returned = match kind {
        "index" => coverage.records,
        _ => records.len(),
    };
    let mut end = status(refresh, coverage);
    merge(&mut end, extra)?;
    end["searched"] = searched(unit, coverage.records, coverage.bytes, returned);
    end["unavailable_ranges"] = json!(coverage.unavailable_ranges);
    end["next"] = Value::Null;
    if let Some(refresh) = refresh {
        end["refresh"] = json!(refresh);
    }
    emit("end", end)?;
    Ok(i32::from(records.is_empty()))
}

/// What every page is read from and printed as.
struct Call<'a> {
    path: &'a Path,
    roots: &'a Roots,
    format: Format,
    command: &'a Invocation,
}

impl<'a> Call<'a> {
    fn page(&self, refresh: Option<&'a Refresh>) -> Page<'a> {
        Page {
            format: self.format,
            command: self.command,
            refresh,
        }
    }
}

fn run(cli: Cli, command: &Invocation) -> Result<i32> {
    let format = if cli.json { Format::Json } else { Format::Text };
    let home = std::env::home_dir().context("home directory unknown")?;
    let path = cli
        .db
        .unwrap_or_else(|| home.join(".cache/sessidx/index.db"));
    let roots = Roots::new(cli.roots, cli.archive, &home)?;
    let call = Call {
        path: &path,
        roots: &roots,
        format,
        command,
    };
    match cli.command {
        Command::Search {
            query,
            filters,
            limit,
        } => {
            let terms = query.as_deref().map(Terms::parse).transpose()?;
            let (mut store, refresh) = refreshed_snapshot(&path, &roots, &filters.agent)?;
            let page = call.page(Some(&refresh));
            match terms {
                Some(terms) => search(&page, &mut store, &terms, &filters, limit),
                None => list(&page, &mut store, &filters, limit),
            }
        }
        Command::Grep {
            pattern,
            mut filters,
            limit,
            cursor,
        } => {
            filters.roots = roots.list.clone().into();
            grep(&call, &pattern, &filters, limit, cursor.as_deref())
        }
        Command::Show(asked) => show(&call, asked),
        Command::Count {
            metric,
            by,
            program,
            filters,
        } => count(
            &path,
            &roots,
            metric,
            &by.unwrap_or_else(|| metric.default_by()),
            program.as_deref(),
            &filters,
        ),
        Command::Sql {
            query,
            bind_session,
        } => sql(&path, &roots, &query, bind_session.as_deref()),
        Command::Memory {
            query,
            agent,
            limit,
        } => {
            // Rule: docs/formats.md `memory_sources`.
            anyhow::ensure!(
                !roots.given,
                "memory reads the memory files under HOME, which --root does not replace; run it with HOME set to another directory to search that one"
            );
            memory(
                &call.page(None),
                &home,
                &agent,
                &Terms::parse(&query)?,
                limit,
            )
        }
        Command::Index { full } => index(&path, &roots, full),
        Command::Doctor => doctor(&path, &roots),
        Command::Archive { command } => run_archive(&home, &roots, command),
        Command::Skill {
            command: SkillCommand::Show { reference },
        } => {
            let text = match reference {
                None => SKILL,
                Some(Reference::Sql) => SQL_REFERENCE,
                Some(Reference::Counting) => COUNTING_REFERENCE,
            };
            io::stdout().lock().write_all(text.as_bytes())?;
            Ok(0)
        }
        Command::Skill {
            command: SkillCommand::Install,
        } => install_skill(&home),
    }
}

/// A store refreshed within the budget whose connection then reads one SQLite
/// snapshot, so all records, resolved selectors, and cursor fingerprints agree.
/// The transaction is begun in SQL and ends with the connection: a transaction
/// guard borrows the connection, and setting a query's deadline needs it
/// exclusively.
fn refreshed_snapshot(
    path: &Path,
    roots: &Roots,
    agents: &[&'static Adapter],
) -> Result<(Store, Refresh)> {
    roots.cover(agents)?;
    let mut store = roots.with_archive(Store::open(path)?);
    let mut refresh = store.refresh_and_snapshot(roots, sessidx::BUDGET)?;
    refresh.changed = sources::changed(&store.db, &refresh.observed, agents)?;
    refresh.answer(&roots.asked(agents, false));
    Ok((store, refresh))
}

fn search(
    page: &Page,
    store: &mut Store,
    terms: &Terms,
    filters: &Filters,
    limit: usize,
) -> Result<i32> {
    let other = other_reading(page.command, terms);
    let found = query::search(
        &mut store.db,
        terms,
        filters,
        limit,
        page.room_beside(other.as_ref().map_or(0, |(note, _)| note.len())),
        sessidx::BUDGET,
    )?;
    let (returned, ranked) = (found.sessions.len(), &found.ranked);
    let coverage = Coverage {
        incomplete: ranked.ended_by.is_some(),
        ..Coverage::default()
    };
    let mut summary = Summary {
        here: out_of(returned, ranked.matched_sessions, "session", "sessions"),
        fields: json!(ranked),
        end: json!({"searched": searched("session_hits", found.sessions.iter().map(|s| s.hits.len()).sum(), 0, returned)}),
        ..Summary::default()
    };
    read_as(&mut summary, terms, other);
    match ranked.ended_by {
        Some(EndedBy::Deadline) => summary.incomplete.push(
            "the time ran out before sessions that hold the terms only across several messages were found; run this again, or add a distinctive term"
                .into(),
        ),
        ended_by => summary.more = more_sessions(page.command, ended_by, limit),
    }
    if ranked.matched_across.is_none() && ranked.ended_by != Some(EndedBy::Deadline) {
        let found = ranked.matched_sessions;
        summary.notes.push(format!(
            "counted here: sessions with all terms in one message; those that hold them only across several were not looked for, which {} does",
            if found < MAX_LIMIT {
                format!("a --limit above {found}")
            } else {
                "a narrower search".into()
            }
        ));
    }
    if let Some(first) = found.sessions.iter().find(|session| session.short) {
        summary.notes.push(format!(
            "from {}/{} on, one short excerpt each · `sessidx show REFERENCE`",
            first.rank, first.of
        ));
    }
    if found.sessions.is_empty() {
        summary.hints = nothing(page.command, terms, found.nothing.as_ref());
        if let Some(nothing) = &found.nothing {
            merge(&mut summary.end, nothing)?;
        }
    }
    page.print(&found.sessions, &coverage, summary)?;
    Ok(i32::from(returned == 0))
}

/// The line that gives the other reading of a query, and the command in it.
fn other_reading(command: &Invocation, terms: &Terms) -> Option<(String, String)> {
    let other = terms.other.as_ref()?;
    let command = (command.clone())
        .operands(vec![other.query.clone()])
        .to_string();
    let note = format!("for {} with any of them: {command}", other.shared);
    Some((note, command))
}

/// Says how a query with `OR` was read. Rule: docs/formats.md
/// `search_grammar`.
fn read_as(summary: &mut Summary, terms: &Terms, other: Option<(String, String)>) {
    if let Some(reading) = &terms.reading {
        summary.here += &format!(" · read as {reading}");
    }
    if let Some((note, command)) = other {
        summary.notes.push(note);
        summary.end["other_reading"] = json!(command);
    }
}

fn out_of(returned: usize, all: usize, one: &str, many: &str) -> String {
    if returned == all {
        counted(all, one, many)
    } else {
        format!("{} of {}", number(returned), counted(all, one, many))
    }
}

/// How to see more sessions than the page holds.
fn more_sessions(command: &Invocation, ended_by: Option<EndedBy>, limit: usize) -> Option<More> {
    match ended_by? {
        EndedBy::Limit if limit < MAX_LIMIT => {
            let higher = (2 * limit).min(MAX_LIMIT);
            Some(More::Command(
                command.clone().with("--limit", higher).to_string(),
            ))
        }
        _ => Some(More::Advice(
            "the page is full, so add a term or narrow with --cwd, --since, --until or --agent",
        )),
    }
}

/// The lines under a search that found nothing: what the filters hid, which
/// terms no text holds, and what `search` does not read. Rule: docs/formats.md
/// `search_filtered_out`.
fn nothing(command: &Invocation, terms: &Terms, why: Option<&query::Nothing>) -> Vec<String> {
    let mut lines = Vec::new();
    for id in why.iter().flat_map(|why| &why.session_ids) {
        let show = command.clone().operands(vec![id.clone()]);
        lines.push(format!(
            "{} is a session ID: {}",
            shown(id),
            show.verb("show", &[])
        ));
    }
    let hidden = why.and_then(|why| why.filtered_out.as_ref());
    if let Some(hidden) = hidden.filter(|hidden| hidden.sessions > 0) {
        lines.push(format!(
            "outside the filters the terms match {}:",
            counted(hidden.sessions, "session", "sessions")
        ));
        for (option, sessions) in hidden.without.iter().filter(|(_, n)| **n > 0) {
            let without = command.clone().without(option);
            lines.push(format!(
                "  {} without {option}: {without}",
                number(*sessions)
            ));
        }
        if hidden.without.values().all(|n| *n == 0) {
            lines.push("  none by leaving out one filter alone".into());
        }
    }
    let unknown: Vec<&String> = why.iter().flat_map(|why| &why.unknown_terms).collect();
    for term in &unknown {
        lines.push(format!("no indexed text holds {}", shown(term)));
    }
    let each = terms.each();
    let sought = unknown.first().map_or(each[0], |term| term.as_str());
    let words: Vec<String> = sought.split_whitespace().map(regex::escape).collect();
    let kept = [
        "--agent",
        "--role",
        "--session-kind",
        "--since",
        "--until",
        "--cwd",
        "--session",
    ];
    let grep = (command.clone())
        .operands(vec![format!("(?i){}", words.join("\\s+"))])
        .verb("grep", &kept);
    lines.push(format!(
        "search does not read tool output past its first 2 KiB, or text an agent's program injected; grep does: {grep}"
    ));
    lines
}

/// The newest sessions, for a search without terms.
fn list(page: &Page, store: &mut Store, filters: &Filters, limit: usize) -> Result<i32> {
    let listing = query::newest(&mut store.db, filters, limit, page.room(), sessidx::BUDGET)?;
    let returned = listing.sessions.len();
    let left_out = listing.subagents_left_out;
    let mut summary = Summary {
        here: out_of(returned, listing.matched_sessions, "session", "sessions") + ", newest first",
        more: more_sessions(page.command, listing.ended_by, limit),
        fields: json!({"matched_sessions": listing.matched_sessions, "subagents_left_out": left_out}),
        end: json!({"searched": searched("sessions", returned, 0, returned)}),
        ..Summary::default()
    };
    if let Some(ended_by) = listing.ended_by {
        summary.fields["ended_by"] = json!(ended_by);
    }
    if left_out > 0 {
        let subagents = page.command.clone().with("--session-kind", "subagent");
        summary.notes.push(format!(
            "left out: {}; list them with {subagents}",
            counted(left_out, "subagent session", "subagent sessions")
        ));
    }
    let coverage = Coverage {
        incomplete: listing.ended_by.is_some(),
        ..Coverage::default()
    };
    page.print(&listing.sessions, &coverage, summary)?;
    Ok(i32::from(returned == 0))
}

/// Names the sources that failed only when their records were read. Rule:
/// docs/formats.md `source_read`.
fn source_errors(refresh: &mut Refresh, coverage: &mut Coverage, asked: &Asked) {
    if coverage.unreadable.is_empty() {
        return;
    }
    let known: Vec<String> = refresh.sources.iter().map(|s| s.path.clone()).collect();
    for (file, (status, reason)) in std::mem::take(&mut coverage.unreadable) {
        if !refresh.problems.iter().any(|(path, ..)| path == &file) {
            refresh.problems.push((file, status, reason));
        }
    }
    refresh.answer(asked);
    refresh.told = coverage.unavailable_source.as_ref().and_then(|file| {
        let mut paths = refresh.sources.iter().map(|s| &s.path);
        let told = paths.find(|path| file.starts_with(path) && !known.contains(path));
        told.cloned()
    });
}

fn grep(
    call: &Call,
    pattern: &str,
    filters: &Filters,
    limit: usize,
    cursor: Option<&str>,
) -> Result<i32> {
    let asked = json!(["grep", call.path, pattern, filters]);
    let (mut store, mut refresh) = refreshed_snapshot(call.path, call.roots, &filters.agent)?;
    let db = &mut store.db;
    let from = resume(db, cursor, &asked)?;
    let room = call.page(Some(&refresh)).room();
    let (hits, mut coverage) = query::scan(
        db,
        pattern,
        filters,
        limit,
        from.as_ref(),
        room,
        sessidx::GREP_BUDGET,
    )?;
    let roots = call.roots.asked(&filters.agent, false);
    source_errors(&mut refresh, &mut coverage, &roots);
    let next = next(db, &asked, coverage.continuation.take())?;
    let page = call.page(Some(&refresh));
    let more = (next.as_ref()).map(|next| continued(page.command.clone(), next));
    let mut summary = Summary {
        here: format!(
            "{} in {} read",
            counted(hits.len(), "matching record", "matching records"),
            number(coverage.records)
        ),
        more,
        end: json!({
            "next": next,
            "searched": searched("source_ranges", coverage.records, coverage.bytes, hits.len()),
        }),
        ..Summary::default()
    };
    if coverage.out_of_time {
        let left = coverage.records_left.map_or_else(
            || "before every selected record was read".into(),
            |left| format!("with at most {} left", counted(left, "record", "records")),
        );
        summary.incomplete.push(format!(
            "the time ran out {left}; go on with the next command, or narrow with --session, --cwd, --since or --agent"
        ));
    }
    if hits.iter().any(|hit| !hit.cut.is_empty()) {
        summary.notes.push(
            "a match in a part of a record that show leaves out is in show REFERENCE --raw".into(),
        );
    }
    page.print(&hits, &coverage, summary)?;
    Ok(i32::from(hits.is_empty()))
}

/// The command for the page that starts at `cursor`.
fn continued(command: Invocation, cursor: &str) -> More {
    More::Command(command.with("--cursor", cursor).to_string())
}

fn show(call: &Call, asked: Show) -> Result<i32> {
    anyhow::ensure!(
        !asked.messages,
        "--messages is gone: show SESSION prints the conversation, and --full its messages whole"
    );
    let (store, mut refresh) = refreshed_snapshot(call.path, call.roots, &[])?;
    let db = &store.db;
    let place = |target: &str| json!(["show", call.path, target, asked.around, asked.raw]);
    let ask = Ask {
        roots: call.roots.list.clone(),
        place: resume(db, asked.cursor.as_deref(), &place(&asked.targets[0]))?,
        targets: asked.targets.clone(),
        from: asked.from,
        around: asked.around,
        role: asked.role,
        full: asked.full,
        raw: asked.raw,
    };
    // A continuation can name every target again.
    let mut reading = query::show(db, &ask, call.page(Some(&refresh)).room())?;
    let shown = reading.blocks.len();
    let named = |block: &Block| matches!(block, Block::Session(_) | Block::Named(_));
    let empty = reading.blocks.iter().all(named);
    let (mut cursor, mut more) = (None, None);
    if let Some(rest) = reading.next.take() {
        cursor = next(db, &place(&rest.targets[0]), rest.place)?;
        let mut command = call.command.clone().without("--from").without("--cursor");
        if let Some(from) = rest.from {
            command = command.with("--from", from);
        }
        command = command.operands(rest.targets);
        more = Some(match &cursor {
            Some(cursor) => continued(command, cursor),
            None => More::Command(command.to_string()),
        });
    }
    let mut incomplete = Vec::new();
    if reading.failed > 0 {
        incomplete.push(format!(
            "{} could not be opened, each with its error in its place",
            counted(reading.failed, "target", "targets")
        ));
    }
    if let Some(record) = &reading.cut {
        let whole = call.command.clone().verb("show", &["--raw"]);
        incomplete.push(format!(
            "the record {record} is longer than a page, so a part of it is left out; {} prints it whole",
            whole.operands(vec![record.clone()])
        ));
    }
    let coverage = &mut reading.coverage;
    source_errors(&mut refresh, coverage, &call.roots.asked(&[], false));
    let summary = Summary {
        here: reading.here,
        end: json!({
            "next": cursor,
            "searched": searched("texts", coverage.records, coverage.bytes, shown),
        }),
        more,
        incomplete,
        ..Summary::default()
    };
    call.page(Some(&refresh))
        .print(&reading.blocks, coverage, summary)?;
    Ok(if reading.failed == ask.targets.len() {
        2
    } else {
        i32::from(empty)
    })
}

fn count(
    path: &Path,
    roots: &Roots,
    metric: Metric,
    by: &[By],
    program: Option<&str>,
    filters: &Filters,
) -> Result<i32> {
    counting::check(metric, by, program, filters)?;
    let (store, refresh) = refreshed_snapshot(path, roots, &filters.agent)?;
    let db = &store.db;
    let counts = counting::count(db, metric, by, program, filters)?;
    // The sessions the filters on sessions keep; a time window is not one.
    let (sessions, args) = filters.session_sql(db)?;
    let not_recorded = sources::not_recorded(metric.reads().iter().copied(), |adapter| {
        let args = std::iter::once(adapter.name.to_owned().into()).chain(args.clone());
        covers(db, &sessions, args)
    })?;
    let coverage = Coverage {
        not_recorded,
        ..Coverage::default()
    };
    rows(&counts, &refresh, &coverage)
}

/// Whether a session of the agent named by the first of `args` passes
/// `sessions`, a condition on `transcripts s`.
fn covers(
    db: &rusqlite::Connection,
    sessions: &str,
    args: impl IntoIterator<Item = rusqlite::types::Value>,
) -> Result<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM transcripts s WHERE s.agent=? AND {sessions})");
    Ok(db.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))?)
}

fn doctor(path: &Path, roots: &Roots) -> Result<i32> {
    let (store, refresh) = refreshed_snapshot(path, roots, &[])?;
    let db = &store.db;
    let mut doctor = counting::doctor(db)?;
    doctor["sources"] = json!(sources::report(
        db,
        &refresh.observed,
        &refresh.problems,
        &refresh.changed,
        refresh.archive.as_ref(),
        roots.given
    )?);
    finish(
        "doctor",
        &[doctor],
        Some(&refresh),
        &Coverage::default(),
        &Value::Null,
        "diagnostic",
    )
}

fn sql(path: &Path, roots: &Roots, query: &str, bind_session: Option<&str>) -> Result<i32> {
    let (mut store, mut refresh) = refreshed_snapshot(path, roots, &[])?;
    let selected = counting::sql(&mut store.db, query, bind_session)?;
    // Which relations the statement reads is known once it has run.
    let read = reads::reads(&mut store.db, query)?;
    let typed = read
        .iter()
        .any(|(relation, _)| relation == "typed_commands");
    roots.cover_shell(typed)?;
    refresh.answer(&roots.asked(&[], typed));
    let read = read
        .iter()
        .map(|(relation, column)| (relation.as_str(), column.as_str()));
    let not_recorded = sources::not_recorded(read, |adapter| {
        covers(&store.db, "1", [adapter.name.to_owned().into()])
    })?;
    let coverage = Coverage {
        not_recorded,
        ..Coverage::default()
    };
    rows(&selected, &refresh, &coverage)
}

/// Rule: docs/formats.md `memory_page`.
fn memory(
    page: &Page,
    home: &Path,
    agents: &[&Adapter],
    terms: &Terms,
    limit: usize,
) -> Result<i32> {
    let mut found = memory::search(home, agents, terms, Instant::now() + sessidx::BUDGET);
    let matched = found.hits.len();
    let other = other_reading(page.command, terms);
    let room = page.room_beside(other.as_ref().map_or(0, |(note, _)| note.len()));
    let ended_by = memory::page(&mut found.hits, limit, room);
    let returned = found.hits.len();
    let mut read = searched("memory_sections", found.sections, found.bytes, returned);
    read["files"] = json!(found.files);
    let mut summary = Summary {
        here: format!(
            "{} in {}",
            out_of(returned, matched, "section", "sections"),
            counted(found.files, "memory file", "memory files")
        ),
        fields: json!({"matched_sections": matched}),
        end: json!({
            "searched": read,
            "stores": found.stores,
            "unreadable": found.unreadable,
            "files_left": found.files_left,
        }),
        incomplete: found.incomplete(),
        ..Summary::default()
    };
    read_as(&mut summary, terms, other);
    if let Some(ended_by) = ended_by {
        summary.fields["ended_by"] = json!(ended_by);
        summary.more = Some(match ended_by {
            memory::EndedBy::Limit if limit < MAX_LIMIT => {
                let higher = (2 * limit).min(MAX_LIMIT);
                More::Command(page.command.clone().with("--limit", higher).to_string())
            }
            _ => More::Advice("the page is full, so add a term or narrow with --agent"),
        });
    }
    let coverage = Coverage {
        incomplete: ended_by.is_some() || !summary.incomplete.is_empty(),
        ..Coverage::default()
    };
    page.print(&found.hits, &coverage, summary)?;
    Ok(i32::from(returned == 0))
}

fn index(path: &Path, roots: &Roots, full: bool) -> Result<i32> {
    let mut store = roots.with_archive(Store::open_for_index(path)?);
    let mut report = store.refresh(roots, full, None)?;
    // A run that another's lock turned away may have no current tables to read.
    if !report.writer_busy {
        report.changed = sources::changed(&store.db, &report.observed, &[])?;
    }
    report.answer(&roots.asked(&[], false));
    let coverage = Coverage {
        records: report.records,
        ..Coverage::default()
    };
    finish(
        "index",
        &[&report],
        Some(&report),
        &coverage,
        &Value::Null,
        "source_records",
    )?;
    Ok(if report.stale { 2 } else { 0 })
}

/// Rule: docs/formats.md `archive_status`.
fn run_archive(home: &Path, roots: &Roots, command: ArchiveCommand) -> Result<i32> {
    let archive = &roots.archive;
    let mut report = None;
    let packs = match command {
        ArchiveCommand::Pack => {
            // Rule: docs/formats.md `archive_root_given`.
            anyhow::ensure!(
                !roots.given || roots.archive_given,
                "pack with --root would mix the logs of other directories into the archive that every query reads; add --archive with a directory for them"
            );
            if roots.given {
                archive::outside(archive, &discovery::defaults(home))?;
            }
            let (pack, left) = archive::pack(archive, roots, roots.given, archive::FRAME)?;
            report = Some(left);
            Vec::from_iter(pack)
        }
        ArchiveCommand::Verify => archive::verify(archive)?,
        ArchiveCommand::Restore { target, to } => {
            let closed = [discovery::defaults(home), roots.to_vec()].concat();
            archive::restore(archive, &target, &to, &closed)?
        }
    };
    let coverage = Coverage {
        incomplete: packs.iter().any(|pack| pack.error.is_some())
            || report.as_ref().is_some_and(|r| !r.left.is_empty()),
        records: packs.iter().map(|pack| pack.members).sum(),
        bytes: packs.iter().map(|pack| pack.bytes).sum(),
        ..Coverage::default()
    };
    let code = finish(
        "pack",
        &packs,
        None,
        &coverage,
        &json!(report),
        "archive_members",
    )?;
    Ok(match (coverage.incomplete, report) {
        (true, _) => 2,
        // A run that finds nothing to pack has done its work.
        (false, Some(_)) => 0,
        (false, None) => code,
    })
}

const SKILL: &str = include_str!("../skills/sessidx/SKILL.md");
const SQL_REFERENCE: &str = include_str!("../skills/sessidx/references/sql.md");
const COUNTING_REFERENCE: &str = include_str!("../skills/sessidx/references/counting.md");

/// The binary's path is taken as it was run, not resolved, so that run through
/// Homebrew's `bin` link the skill links point through its `share` link and
/// follow upgrades.
fn install_skill(home: &Path) -> Result<i32> {
    let exe = std::env::current_exe()?;
    let source = exe
        .parent()
        .and_then(Path::parent)
        .context("the binary has no parent directory")?
        .join("share/sessidx/skills/sessidx");
    anyhow::ensure!(
        source.is_dir(),
        "no skill is packaged at {}; skill install links the skill a package such as Homebrew's installs beside the binary, so install it as https://github.com/Entwining/sessidx/blob/main/docs/install.md#other-ways-to-install-the-skill describes instead",
        source.display()
    );
    let dirs = [".agents/skills", ".claude/skills"].map(|dir| home.join(dir));
    // Both paths are checked before either changes, so a refusal changes nothing.
    for dir in &dirs {
        let link = dir.join("sessidx");
        if let Ok(meta) = fs::symlink_metadata(&link) {
            anyhow::ensure!(
                meta.file_type().is_symlink(),
                "{} exists and is not a link; remove it, then run sessidx skill install again",
                link.display()
            );
        }
    }
    // `~/.claude/skills` can be a link to `~/.agents/skills`, so that one is made first.
    let mut links = Vec::new();
    for dir in &dirs {
        let link = dir.join("sessidx");
        if fs::symlink_metadata(&link).is_ok() {
            fs::remove_file(&link)?;
        }
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        std::os::unix::fs::symlink(&source, &link)
            .with_context(|| format!("cannot link {}", link.display()))?;
        links.push(json!({"path": link, "target": source}));
    }
    finish(
        "link",
        &links,
        None,
        &Coverage {
            records: links.len(),
            ..Coverage::default()
        },
        &Value::Null,
        "skill_paths",
    )
}

/// A reader that stops early (`| head`) is not an error, as in other filters.
fn closed_stdout(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    })
}

/// What prints the lines that a caller asked `show` for with an option of
/// another command. Rule: docs/formats.md `show_views`.
fn part_of_a_session(command: &Invocation, error: &clap::Error) -> Option<&'static str> {
    let Some(ContextValue::String(option)) = error.get(ContextKind::InvalidArg) else {
        return None;
    };
    (command.verb == "show"
        && error.kind() == ErrorKind::UnknownArgument
        && ["--to", "--until", "--limit"].contains(&&**option))
    .then_some("show SESSION:A-B prints the lines from A to B")
}

fn main() {
    // A panic's own message can quote log text that no redaction has passed.
    std::panic::set_hook(Box::new(|panic| {
        let at = panic.location().map(ToString::to_string);
        let at = at.unwrap_or_default();
        let _ = writeln!(io::stderr(), "sessidx panicked at {at}");
    }));
    let args = std::env::args_os().skip(1);
    let args: Vec<String> = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    // Also where the parser refuses what stands around it.
    let mut options = args.iter().take_while(|arg| *arg != "--");
    let json = options.any(|arg| arg == "--json");
    let command = Invocation::new(args);
    let code = match Cli::try_parse() {
        Ok(cli) => match run(cli, &command) {
            Ok(code) => code,
            Err(e) if closed_stdout(&e) => 0,
            Err(e) => {
                let error = e
                    .downcast()
                    .unwrap_or_else(|e| ErrorText::new(&command.same_index(&format!("{e:#}"))));
                let _ = answer::fail(&command, json, &error);
                2
            }
        },
        Err(e) => {
            let code = e.exit_code();
            // Help and version text are static; a bare `sessidx` gets the
            // help as text too, though it still exits 2.
            let _ = if code == 0 || e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            {
                write!(io::stdout().lock(), "{e}")
            } else {
                let message = e.to_string();
                let message = message.strip_prefix("error: ").unwrap_or(&message);
                let message = match part_of_a_session(&command, &e) {
                    Some(advice) => format!("{advice}; {message}"),
                    None => message.to_owned(),
                };
                answer::fail(&command, json, &ErrorText::new(&message))
            };
            code
        }
    };
    std::process::exit(code);
}
