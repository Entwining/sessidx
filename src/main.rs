#![warn(clippy::unwrap_used)]

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, builder::RangedU64ValueParser};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sessidx::{
    adapters::{self, Adapter},
    archive,
    counting::{self, By, Metric},
    discovery::{self, Root, RootKind},
    memory,
    query::{self, Continuation, Coverage, Filters},
    reads,
    redaction::redact,
    sources::{self, Asked},
    store::{Refresh, Store},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Parser)]
#[command(
    version,
    about = format!("Local session index for {}", products()),
    after_help = "Examples:\n  sessidx search 'instruction hash'\n  sessidx grep 'Script error:' --agent codex\n  sessidx show /path/to/session.jsonl:42\n  sessidx count commands --program rg\n  sessidx sql 'SELECT role,count(*) FROM events GROUP BY role'\n  sessidx memory 'review preference'\n  sessidx index\n  sessidx doctor"
)]
struct Cli {
    /// Index database to use instead of ~/.cache/sessidx/index.db
    #[arg(long, global = true, value_name = "PATH")]
    db: Option<PathBuf>,
    #[arg(long = "root", global = true, value_name = "SOURCE=PATH", value_parser = root, help = format!("Session directory of an agent ({}), or the shell log file (shell), to read instead of the defaults; repeat for each root", adapters::names()))]
    roots: Vec<Root>,
    #[command(subcommand)]
    command: Command,
}

fn products() -> String {
    let names: Vec<_> = adapters::ADAPTERS.iter().map(|a| a.product).collect();
    names.join(", ")
}

/// The roots a command reads, and whether `--root` gave them.
struct Roots {
    list: Vec<Root>,
    given: bool,
}

impl std::ops::Deref for Roots {
    type Target = [Root];
    fn deref(&self) -> &[Root] {
        &self.list
    }
}

impl Roots {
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

    fn asked<'a>(&self, agents: &'a [&'static Adapter], typed: bool) -> Asked<'a> {
        Asked {
            given: self.given,
            agents,
            typed,
        }
    }
}

#[derive(clap::Args)]
struct Page {
    /// Maximum results per page, 1-1000; a page also ends within 24 KiB
    #[arg(long, default_value_t = 20, value_parser = RangedU64ValueParser::<usize>::new().range(1..=1000))]
    limit: usize,
    /// Continue from the previous end record's `next` with the same command and filters
    #[arg(long)]
    cursor: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Ranked full-text lookup
    Search {
        /// Terms joined with AND, where a bare OR, AND, or NOT is an error; quote a phrase to keep its word order
        query: String,
        #[command(flatten)]
        filters: Filters,
        /// Maximum sessions, 1-1000; the result also ends within 24 KiB
        #[arg(long, default_value_t = 20, value_parser = RangedU64ValueParser::<usize>::new().range(1..=1000))]
        limit: usize,
    },
    /// Regex match over original indexed source ranges; requires narrowing
    Grep {
        /// Regular expression matched against the original source bytes
        pattern: String,
        #[command(flatten)]
        filters: Filters,
        #[command(flatten)]
        page: Page,
    },
    /// Expand a hit ref or session ID to source records, or to stored redacted messages with --messages
    Show {
        /// A hit's ref (path:line), a session ID, a transcript path, or a codex://threads/ID link
        target: String,
        /// Records to include on each side of a path:line target
        #[arg(long, default_value_t = 3)]
        around: usize,
        /// Return stored redacted conversation messages instead of raw source records
        #[arg(long)]
        messages: bool,
        /// With --messages, only messages from this speaker (default: user and assistant)
        #[arg(long, value_enum)]
        role: Option<query::Role>,
        /// Maximum records per page, 1-1000; a page also ends within 24 KiB
        #[arg(long, default_value_t = 100, value_parser = RangedU64ValueParser::<usize>::new().range(1..=1000))]
        limit: usize,
        /// Continue from the previous end record's `next` with the same target
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Aggregate static sites, native failures, denial events, model requests' token usage, or compactions
    Count {
        #[arg(value_enum)]
        metric: Metric,
        /// Comma-separated grouping; with no value, one total row [default: agent,model,role,week; for usage and compactions agent,model,week]
        #[arg(long, value_enum, value_delimiter = ',', num_args = 0..=1, action = clap::ArgAction::Set)]
        by: Option<Vec<By>>,
        /// Select shell calls whose static syntax names this program
        #[arg(long, value_name = "NAME")]
        program: Option<String>,
        #[command(flatten)]
        filters: Filters,
    },
    /// Run one read-only SELECT/WITH over the refreshed index
    Sql {
        /// One SELECT or WITH statement over the views in src/schema.sql
        query: String,
        /// Bind one session ID, transcript path, or codex://threads/ link to :session_id and :transcript_id. Use WHERE transcript_id = :transcript_id to filter rows.
        #[arg(long, value_name = "ID|PATH")]
        bind_session: Option<String>,
    },
    /// Search the memory files Claude Code and Codex keep in this home directory, read now and not indexed
    Memory {
        /// Terms joined with AND and matched ignoring case within one Markdown section, where a bare OR, AND, or NOT is an error; quote a phrase to keep its word order
        query: String,
        /// Only this agent's memory; repeat for a union
        #[arg(long, value_parser = adapters::agent())]
        agent: Vec<&'static Adapter>,
        /// Maximum sections, 1-1000; the result also ends within 24 KiB
        #[arg(long, default_value_t = 20, value_parser = RangedU64ValueParser::<usize>::new().range(1..=1000))]
        limit: usize,
    },
    /// Refresh the derived index, replacing one an earlier Sessidx wrote
    Index {
        /// Rebuild the index and its schema from the raw logs
        #[arg(long)]
        full: bool,
    },
    /// Report parse errors and the unknown part of each counted population
    Doctor,
    /// Copy the session logs of Claude Code, Codex, and Pi that have been idle for 90 days into compressed packs, unredacted, but without the reasoning that only a vendor can read
    Archive {
        /// Archive directory to use instead of ~/.local/share/sessidx/archive
        #[arg(long, global = true, value_name = "PATH")]
        archive: Option<PathBuf>,
        #[command(subcommand)]
        command: ArchiveCommand,
    },
    /// Print or install the agent skill this version ships
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
}

#[derive(Subcommand)]
enum ArchiveCommand {
    /// Seal the sessions idle for 90 days that the archive does not hold yet as one new pack; the originals stay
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
    /// Print the skill as Markdown
    Show,
    /// Link ~/.claude/skills/sessidx and ~/.agents/skills/sessidx to the skill packaged beside this binary
    Install,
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
struct Cursor {
    version: u8,
    scope: String,
    from: Continuation,
}

const CURSOR_VERSION: u8 = 7;

fn scope(db: &rusqlite::Connection, request: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(request)?);
    let instance: String =
        db.query_row("SELECT instance FROM index_identity WHERE id=1", [], |r| {
            r.get(0)
        })?;
    hash.update(instance);
    Ok(hex::encode(hash.finalize()))
}

/// Where the page that `cursor` asks for starts, or `None` for a first page.
fn resume(
    db: &rusqlite::Connection,
    cursor: Option<&str>,
    request: &Value,
) -> Result<Option<Continuation>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let cursor: Cursor = serde_json::from_str(cursor)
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
    from: Option<Continuation>,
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

fn emit(kind: &str, value: Value) -> Result<()> {
    let mut value = value;
    value
        .as_object_mut()
        .context("output record must be an object")?
        .insert("type".into(), json!(kind));
    writeln!(io::stdout().lock(), "{}", serde_json::to_string(&value)?)?;
    Ok(())
}

/// Adds the fields of `extra` to the object `record`.
fn merge(record: &mut Value, extra: &impl Serialize) -> Result<()> {
    if let (Some(record), Value::Object(extra)) =
        (record.as_object_mut(), serde_json::to_value(extra)?)
    {
        record.extend(extra);
    }
    Ok(())
}

fn status(refresh: Option<&Refresh>, coverage: &Coverage) -> Value {
    json!({
        "complete": !coverage.incomplete && refresh.is_none_or(|r| !r.incomplete()),
        "stale": refresh.map(|r| r.stale),
    })
}

/// `refresh` is `None` for a command that runs no refresh, whose `stale` is
/// then null.
fn end(
    refresh: Option<&Refresh>,
    coverage: &Coverage,
    page: Option<Value>,
    unit: &str,
    returned: usize,
) -> Result<()> {
    let mut record = page.unwrap_or_else(|| status(refresh, coverage));
    record["searched"] =
        json!({"unit":unit,"records":coverage.records,"bytes":coverage.bytes,"returned":returned});
    record["unavailable_ranges"] = json!(coverage.unavailable_ranges);
    if record.get("next").is_none() {
        record["next"] = Value::Null;
    }
    if let Some(refresh) = refresh {
        record["refresh"] = json!(refresh);
    }
    if let Some(filtered_out) = &coverage.filtered_out {
        record["filtered_out"] = json!(filtered_out);
    }
    if !coverage.not_recorded.is_empty() {
        record["not_recorded"] = json!(coverage.not_recorded);
    }
    emit("end", record)
}

/// Writes a query's data records and its `end` record, and returns its exit
/// code: 0 with data, 1 without.
fn finish<T: Serialize>(
    kind: &str,
    records: &[T],
    refresh: Option<&Refresh>,
    coverage: &Coverage,
    page: Option<Value>,
    unit: &str,
) -> Result<i32> {
    for record in records {
        emit(kind, serde_json::to_value(record)?)?;
    }
    end(refresh, coverage, page, unit, records.len())?;
    Ok(i32::from(records.is_empty()))
}

/// Rule: docs/formats.md `page_status`.
fn finish_page<T: Serialize>(
    kind: &str,
    records: &[T],
    refresh: &Refresh,
    coverage: &Coverage,
    cursor: Option<String>,
    unit: &str,
) -> Result<i32> {
    let mut page = status(Some(refresh), coverage);
    page["returned"] = json!(records.len());
    if let Some(window) = &coverage.window {
        page["window"] = json!(window);
    }
    match &coverage.ranked {
        Some(ranked) => merge(&mut page, ranked)?,
        None => page["more"] = json!(cursor.is_some()),
    }
    emit("begin", page.clone())?;
    page["next"] = json!(cursor);
    finish(kind, records, Some(refresh), coverage, Some(page), unit)
}

fn run(cli: Cli) -> Result<i32> {
    let home = std::env::home_dir().context("home directory unknown")?;
    let path = cli
        .db
        .unwrap_or_else(|| home.join(".cache/sessidx/index.db"));
    let given = !cli.roots.is_empty();
    let roots = Roots {
        list: if given {
            cli.roots
        } else {
            discovery::defaults(&home)
        },
        given,
    };
    match cli.command {
        Command::Search {
            query,
            filters,
            limit,
        } => search(&path, &roots, &query, filters, limit),
        Command::Grep {
            pattern,
            filters,
            page,
        } => grep(&path, &roots, &pattern, filters, page),
        Command::Show {
            target,
            around,
            messages,
            role,
            limit,
            cursor,
        } => show(
            &path,
            &roots,
            &target,
            around,
            messages,
            role,
            limit,
            cursor.as_deref(),
        ),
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
                !given,
                "memory reads the memory files under HOME, which --root does not replace; run it with HOME set to another directory to search that one"
            );
            memory(&home, &agent, &query, limit)
        }
        Command::Index { full } => index(&path, &roots, full),
        Command::Doctor => doctor(&path, &roots),
        Command::Archive { archive, command } => {
            let archive = archive.unwrap_or_else(|| home.join(".local/share/sessidx/archive"));
            run_archive(&home, &archive, &roots, command)
        }
        Command::Skill {
            command: SkillCommand::Show,
        } => {
            io::stdout().lock().write_all(SKILL.as_bytes())?;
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
    let mut store = Store::open(path)?;
    let mut refresh = store.refresh_and_snapshot(roots, sessidx::BUDGET)?;
    refresh.changed = sources::changed(&store.db, &refresh.observed, agents)?;
    refresh.answer(&roots.asked(agents, false));
    Ok((store, refresh))
}

fn search(path: &Path, roots: &Roots, query: &str, filters: Filters, limit: usize) -> Result<i32> {
    let (mut store, refresh) = refreshed_snapshot(path, roots, &filters.agent)?;
    let found = query::search(&mut store.db, query, &filters, limit, sessidx::BUDGET)?;
    let coverage = Coverage {
        incomplete: found.ranked.ended_by.is_some(),
        records: found.sessions.iter().map(|s| s.hits.len()).sum(),
        filtered_out: found.filtered_out,
        ranked: Some(found.ranked),
        ..Coverage::default()
    };
    finish_page(
        "session",
        &found.sessions,
        &refresh,
        &coverage,
        None,
        "session_hits",
    )
}

fn source_errors(refresh: &mut Refresh, coverage: &mut Coverage, asked: &Asked) {
    if coverage.unreadable.is_empty() {
        return;
    }
    for (file, reason) in std::mem::take(&mut coverage.unreadable) {
        if !refresh.problems.iter().any(|(path, ..)| path == &file) {
            refresh
                .problems
                .push((file, sources::Status::Unreadable, reason));
        }
    }
    refresh.answer(asked);
}

fn grep(path: &Path, roots: &Roots, pattern: &str, filters: Filters, page: Page) -> Result<i32> {
    anyhow::ensure!(
        filters.narrowed(),
        "grep requires a narrowing filter: add --since, --until, --cwd, --session, or --agent"
    );
    let (mut store, mut refresh) = refreshed_snapshot(path, roots, &filters.agent)?;
    let db = &mut store.db;
    let request = json!(["grep", path, pattern, filters]);
    let from = resume(db, page.cursor.as_deref(), &request)?;
    let (hits, mut coverage) = query::scan(
        db,
        pattern,
        &filters,
        page.limit,
        from.as_ref(),
        sessidx::BUDGET,
    )?;
    let cursor = next(db, &request, coverage.continuation.take())?;
    source_errors(
        &mut refresh,
        &mut coverage,
        &roots.asked(&filters.agent, false),
    );
    finish_page("hit", &hits, &refresh, &coverage, cursor, "source_ranges")
}

#[expect(
    clippy::too_many_arguments,
    reason = "CLI show options pass directly to the query without a wrapper struct"
)]
fn show(
    path: &Path,
    roots: &Roots,
    target: &str,
    around: usize,
    messages: bool,
    role: Option<query::Role>,
    limit: usize,
    cursor: Option<&str>,
) -> Result<i32> {
    anyhow::ensure!(
        messages || role.is_none(),
        "--role applies to show --messages"
    );
    let (store, mut refresh) = refreshed_snapshot(path, roots, &[])?;
    let db = &store.db;
    let request = if messages {
        json!(["show_messages", path, target, around, role])
    } else {
        json!(["show", path, target, around])
    };
    let from = resume(db, cursor, &request)?;
    let (hits, mut coverage) = if messages {
        query::show_messages(db, target, around, role, limit, from.as_ref())?
    } else {
        query::show(db, target, around, limit, from.as_ref())?
    };
    let (kind, unit) = if messages {
        ("message", "messages")
    } else {
        ("record", "source_ranges")
    };
    let cursor = next(db, &request, coverage.continuation.take())?;
    source_errors(&mut refresh, &mut coverage, &roots.asked(&[], false));
    finish_page(kind, &hits, &refresh, &coverage, cursor, unit)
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
    let rows = counting::count(db, metric, by, program, filters)?;
    // The sessions the filters on sessions keep; a time window is not one.
    let (sessions, args) = filters.session_sql(db)?;
    let not_recorded = sources::not_recorded(metric.reads().iter().copied(), |adapter| {
        let args = std::iter::once(adapter.name.to_owned().into()).chain(args.clone());
        covers(db, &sessions, args)
    })?;
    finish(
        "count",
        &rows,
        Some(&refresh),
        &Coverage {
            records: rows.len(),
            not_recorded,
            ..Coverage::default()
        },
        None,
        "aggregate_rows",
    )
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
        roots.given
    )?);
    finish(
        "doctor",
        &[doctor],
        Some(&refresh),
        &Coverage::default(),
        None,
        "diagnostic",
    )
}

fn sql(path: &Path, roots: &Roots, query: &str, bind_session: Option<&str>) -> Result<i32> {
    let (mut store, mut refresh) = refreshed_snapshot(path, roots, &[])?;
    let rows: Vec<Value> = counting::sql(&mut store.db, query, bind_session)?
        .into_iter()
        .map(|row| json!({"data":row}))
        .collect();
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
    finish(
        "row",
        &rows,
        Some(&refresh),
        &Coverage {
            records: rows.len(),
            not_recorded,
            ..Coverage::default()
        },
        None,
        "sql_rows",
    )
}

/// Rule: docs/formats.md `memory_page`.
fn memory(home: &Path, agents: &[&Adapter], query: &str, limit: usize) -> Result<i32> {
    let mut found = memory::search(home, agents, query, Instant::now() + sessidx::BUDGET)?;
    let matched = found.hits.len();
    let ended_by = memory::page(&mut found.hits, limit);
    let complete = ended_by.is_none() && found.unreadable.is_empty() && found.files_left == 0;
    let mut status = json!({"complete": complete, "stale": null, "returned": found.hits.len(), "matched_sections": matched});
    if let Some(ended_by) = ended_by {
        status["ended_by"] = json!(ended_by);
    }
    emit("begin", status.clone())?;
    for hit in &found.hits {
        emit("memory", serde_json::to_value(hit)?)?;
    }
    let mut end = status;
    end["next"] = Value::Null;
    end["searched"] = json!({"unit": "memory_sections", "records": found.sections, "bytes": found.bytes, "returned": found.hits.len(), "files": found.files});
    end["unavailable_ranges"] = json!(0);
    end["stores"] = json!(found.stores);
    end["unreadable"] = json!(found.unreadable);
    end["files_left"] = json!(found.files_left);
    emit("end", end)?;
    Ok(i32::from(found.hits.is_empty()))
}

fn index(path: &Path, roots: &Roots, full: bool) -> Result<i32> {
    let mut store = Store::open_for_index(path)?;
    let mut report = store.refresh(roots, full, None)?;
    // A run that another's lock turned away may have no current tables to read.
    if !report.writer_busy {
        report.changed = sources::changed(&store.db, &report.observed, &[])?;
    }
    report.answer(&roots.asked(&[], false));
    emit("index", serde_json::to_value(&report)?)?;
    end(
        Some(&report),
        &Coverage {
            records: report.records,
            ..Coverage::default()
        },
        None,
        "source_records",
        report.records,
    )?;
    Ok(if report.stale { 2 } else { 0 })
}

/// Rule: docs/formats.md `archive_status`.
fn run_archive(home: &Path, archive: &Path, roots: &Roots, command: ArchiveCommand) -> Result<i32> {
    let mut report = None;
    let packs = match command {
        ArchiveCommand::Pack => {
            let (pack, left) = archive::pack(archive, roots, roots.given)?;
            report = Some(left);
            Vec::from_iter(pack)
        }
        ArchiveCommand::Verify => archive::verify(archive)?,
        ArchiveCommand::Restore { target, to } => {
            // The real session directories stay closed when `--root` names others.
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
    let mut page = status(None, &coverage);
    if let Some(report) = &report {
        merge(&mut page, report)?;
    }
    let code = finish(
        "pack",
        &packs,
        None,
        &coverage,
        Some(page),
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
        "no skill is packaged at {}; skill install links the skill a package such as Homebrew's installs beside the binary, so install the skill as the README describes instead",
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
        None,
        "skill_paths",
    )
}

fn fail(message: &str) -> io::Result<()> {
    writeln!(
        io::stdout().lock(),
        "{}",
        json!({"type":"end","complete":false,"stale":null,"next":null,"searched":{"unit":null,"records":0,"bytes":0,"returned":0},"error":redact(message)})
    )
}

/// A reader that stops early (`| head`) is not an error, as in other filters.
fn closed_stdout(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    })
}

fn main() {
    let code = match Cli::try_parse() {
        Ok(cli) => match run(cli) {
            Ok(code) => code,
            Err(e) if closed_stdout(&e) => 0,
            Err(e) => {
                let _ = fail(&format!("{e:#}"));
                2
            }
        },
        Err(e) => {
            let code = e.exit_code();
            // Help and version text are static; a bare `sessidx` gets the
            // help as text too, though it still exits 2.
            let _ = if code == 0
                || e.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            {
                write!(io::stdout().lock(), "{e}")
            } else {
                fail(&e.to_string())
            };
            code
        }
    };
    std::process::exit(code);
}
