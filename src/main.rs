#![warn(clippy::unwrap_used)]

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum, builder::RangedU64ValueParser};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sessidx::{
    counting::{self, By, Metric},
    discovery::{self, Root},
    memory,
    model::{Agent, Source, name},
    query::{self, Coverage, Filters, Incomplete},
    redaction::redact,
    store::{Refresh, Store},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Parser)]
#[command(
    version,
    about = "Local Claude Code, Codex, and Pi session index",
    after_help = "Examples:\n  sessidx search 'instruction hash'\n  sessidx grep 'Script error:' --agent codex\n  sessidx show /path/to/session.jsonl:42\n  sessidx count commands --program rg\n  sessidx sql 'SELECT role,count(*) FROM events GROUP BY role'\n  sessidx memory 'review preference'\n  sessidx index --full\n  sessidx doctor"
)]
struct Cli {
    /// Index database to use instead of ~/.cache/sessidx/index.db
    #[arg(long, global = true, value_name = "PATH")]
    db: Option<PathBuf>,
    /// Session directory of an agent (claude, codex, pi), or the shell log file (shell), to read instead of the defaults; repeat for each root
    #[arg(long = "root", global = true, value_name = "SOURCE=PATH", value_parser = root)]
    roots: Vec<Root>,
    #[command(subcommand)]
    command: Command,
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
        /// Source lines to include on each side of a path:line target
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
        /// One SELECT or WITH statement over the tables in src/schema.sql
        query: String,
        /// Bind one session ID, transcript path, or codex://threads/ link to :file_id. Use WHERE file_id = :file_id to filter rows.
        #[arg(long, value_name = "ID|PATH")]
        bind_session: Option<String>,
    },
    /// Search the memory files Claude Code and Codex keep in this home directory, read now and not indexed
    Memory {
        /// Terms joined with AND and matched ignoring case within one Markdown section, where a bare OR, AND, or NOT is an error; quote a phrase to keep its word order
        query: String,
        /// Only this agent's memory; repeat for a union
        #[arg(long, value_enum)]
        agent: Vec<Agent>,
        /// Maximum sections, 1-1000; the result also ends within 24 KiB
        #[arg(long, default_value_t = 20, value_parser = RangedU64ValueParser::<usize>::new().range(1..=1000))]
        limit: usize,
    },
    /// Refresh the derived index; --full rebuilds its schema
    Index {
        /// Rebuild the index and its schema from the raw logs
        #[arg(long)]
        full: bool,
    },
    /// Report parse errors and the unknown part of each counted population
    Doctor,
    /// Print or install the agent skill this version ships
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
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
    let source = Source::from_str(source, false).map_err(|_| {
        let names: Vec<_> = Source::value_variants().iter().map(|h| name(*h)).collect();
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

/// A page's place in a query over one snapshot of the index: events up to
/// `high_water`, and the changes up to `revision`, which later changes are
/// checked against.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    scope: String,
    high_water: i64,
    revision: i64,
    /// The last event examined.
    after: Option<query::Position>,
    /// show: where the record at `after` resumes in its JSON text, as
    /// `Coverage::within`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    within: Option<usize>,
}

const CURSOR_VERSION: u8 = 6;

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

/// The snapshot a page reads: a new one without a cursor, or the cursor's
/// unless `invalidated` finds a change since it that the later pages would
/// read. Rule: docs/formats.md `cursor_invalidation`.
fn snapshot(
    db: &rusqlite::Connection,
    cursor: Option<&str>,
    request: &Value,
    invalidated: impl Fn(&Cursor) -> Result<bool>,
) -> Result<Cursor> {
    let revision: i64 = db.query_row("SELECT coalesce(max(id),0) FROM index_changes", [], |r| {
        r.get(0)
    })?;
    let Some(cursor) = cursor else {
        return Ok(Cursor {
            version: CURSOR_VERSION,
            scope: scope(db, request)?,
            high_water: db.query_row("SELECT coalesce(max(id),0) FROM event_rows", [], |r| {
                r.get(0)
            })?,
            revision,
            after: None,
            within: None,
        });
    };
    let cursor: Cursor = serde_json::from_str(cursor)
        .context("invalid cursor; restart the query without --cursor")?;
    anyhow::ensure!(
        cursor.version == CURSOR_VERSION
            && cursor
                .after
                .is_none_or(|(file, line, ordinal)| file >= 0 && line >= 0 && ordinal >= 0)
            && cursor.high_water >= 0
            && cursor.revision <= revision
            && cursor.revision >= 0
            && cursor.scope == scope(db, request)?
            && !invalidated(&cursor)?,
        query::CURSOR_MISMATCH
    );
    Ok(cursor)
}

fn encode(cursor: Option<Cursor>) -> Result<Option<String>> {
    cursor
        .map(|cursor| Ok(serde_json::to_string(&cursor)?))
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

fn status(stale: Option<bool>, mut incomplete: BTreeSet<Incomplete>) -> Value {
    if stale == Some(true) {
        incomplete.insert(Incomplete::Stale);
    }
    json!({"complete": incomplete.is_empty(), "incomplete": incomplete, "stale": stale})
}

fn searched(unit: &str, records: usize, bytes: u64, returned: usize) -> Value {
    json!({"unit": unit, "records": records, "bytes": bytes, "returned": returned})
}

fn finish(
    kind: &str,
    records: &[impl Serialize],
    refresh: Option<&Refresh>,
    mut end: Value,
) -> Result<i32> {
    if let Some(refresh) = refresh {
        end["refresh"] = json!(refresh);
    }
    for record in records {
        emit(kind, serde_json::to_value(record)?)?;
    }
    emit("end", end)?;
    Ok(i32::from(records.is_empty()))
}

fn plain(
    kind: &str,
    records: &[impl Serialize],
    refresh: Option<&Refresh>,
    counts: Value,
) -> Result<i32> {
    let mut end = status(refresh.map(|r| r.stale), BTreeSet::new());
    end["searched"] = counts;
    end["next"] = Value::Null;
    end["unavailable_ranges"] = json!(0);
    finish(kind, records, refresh, end)
}

/// Rule: docs/formats.md `page_status`.
fn begin(mut page: Value, returned: usize) -> Result<Value> {
    page["returned"] = json!(returned);
    emit("begin", page.clone())?;
    page["next"] = Value::Null;
    page["unavailable_ranges"] = json!(0);
    Ok(page)
}

fn finish_page(
    kind: &str,
    records: &[query::Hit],
    refresh: &Refresh,
    cursor: Option<String>,
    coverage: Coverage,
    unit: &str,
) -> Result<i32> {
    let mut page = status(Some(refresh.stale), coverage.incomplete);
    if let Some(window) = coverage.window {
        page["window"] = json!(window);
    }
    page["more"] = json!(cursor.is_some());
    let mut end = begin(page, records.len())?;
    end["next"] = json!(cursor);
    end["unavailable_ranges"] = json!(coverage.unavailable_ranges);
    end["searched"] = searched(unit, coverage.records, coverage.bytes, records.len());
    finish(kind, records, Some(refresh), end)
}

fn run(cli: Cli) -> Result<i32> {
    let home = std::env::home_dir().context("home directory unknown")?;
    let path = cli
        .db
        .unwrap_or_else(|| home.join(".cache/sessidx/index.db"));
    let explicit_roots = !cli.roots.is_empty();
    let roots = if cli.roots.is_empty() {
        discovery::defaults(&home)
    } else {
        cli.roots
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
                !explicit_roots,
                "memory reads the memory files under HOME, which --root does not replace; run it with HOME set to another directory to search that one"
            );
            memory(&home, &agent, &query, limit)
        }
        Command::Index { full } => index(&path, &roots, full),
        Command::Doctor => doctor(&path, &roots),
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
fn refreshed_snapshot(path: &Path, roots: &[Root]) -> Result<(Store, Refresh)> {
    let mut store = Store::open(path)?;
    let refresh = store.refresh(roots, false, Some(sessidx::BUDGET))?;
    store.begin_snapshot(&refresh)?;
    Ok((store, refresh))
}

fn search(path: &Path, roots: &[Root], query: &str, filters: Filters, limit: usize) -> Result<i32> {
    let (mut store, refresh) = refreshed_snapshot(path, roots)?;
    let found = query::search(&mut store.db, query, &filters, limit, sessidx::BUDGET)?;
    let mut page = status(Some(refresh.stale), found.incomplete.into_iter().collect());
    page["matched_sessions"] = json!(found.matched_sessions);
    page["tool_output_prefix_bytes"] = json!(sessidx::normalize::OUTPUT_PREFIX_BYTES);
    let mut end = begin(page, found.sessions.len())?;
    let hits = found.sessions.iter().map(|s| s.hits.len()).sum();
    end["searched"] = searched("session_hits", hits, 0, found.sessions.len());
    if let Some(filtered) = found.filtered_out {
        end["filtered_out"] = json!(filtered);
    }
    finish("session", &found.sessions, Some(&refresh), end)
}

fn grep(
    path: &Path,
    roots: &[Root],
    pattern: &str,
    mut filters: Filters,
    page: Page,
) -> Result<i32> {
    anyhow::ensure!(
        filters.narrowed(),
        "grep requires a narrowing filter: add --since, --until, --cwd, --session, or --agent"
    );
    let (mut store, refresh) = refreshed_snapshot(path, roots)?;
    let db = &mut store.db;
    let request = json!(["grep", path, pattern, filters]);
    // Files are read in ID order, so a change matters only from the file the
    // cursor stopped in, and only to a file that held events then.
    let snapshot = snapshot(db, page.cursor.as_deref(), &request, |c| {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM index_changes WHERE id>? AND first_event_id<=? AND file_id>=?)",
            [c.revision, c.high_water, c.after.map_or(0, |a| a.0)],
            |r| r.get(0),
        )?)
    })?;
    filters.high_water = Some(snapshot.high_water);
    let (hits, coverage) = query::scan(
        db,
        pattern,
        &filters,
        page.limit,
        snapshot.after,
        sessidx::BUDGET,
    )?;
    finish_page(
        "hit",
        &hits,
        &refresh,
        encode(coverage.continuation.map(|after| Cursor {
            after: Some(after),
            ..snapshot
        }))?,
        coverage,
        "source_ranges",
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "CLI show options pass directly to the query without a wrapper struct"
)]
fn show(
    path: &Path,
    roots: &[Root],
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
    let (store, refresh) = refreshed_snapshot(path, roots)?;
    let db = &store.db;
    let request = if messages {
        json!(["show_messages", path, target, around, role])
    } else {
        json!(["show", path, target, around])
    };
    // A replaced transcript has a new file ID, which `show_snapshot` refuses.
    let snapshot = snapshot(db, cursor, &request, |_| Ok(false))?;
    let (hits, coverage) = if messages {
        query::show_messages_snapshot(
            db,
            target,
            around,
            role,
            limit,
            snapshot.after,
            snapshot.within,
            snapshot.high_water,
        )?
    } else {
        query::show_snapshot(
            db,
            target,
            around,
            limit,
            snapshot.after,
            snapshot.within,
            snapshot.high_water,
        )?
    };
    let (kind, unit) = if messages {
        ("message", "messages")
    } else {
        ("record", "source_ranges")
    };
    finish_page(
        kind,
        &hits,
        &refresh,
        encode(coverage.continuation.map(|after| Cursor {
            after: Some(after),
            within: coverage.within,
            ..snapshot
        }))?,
        coverage,
        unit,
    )
}

fn count(
    path: &Path,
    roots: &[Root],
    metric: Metric,
    by: &[By],
    program: Option<&str>,
    filters: &Filters,
) -> Result<i32> {
    counting::check(metric, by, program, filters)?;
    let (store, refresh) = refreshed_snapshot(path, roots)?;
    let db = &store.db;
    let rows = counting::count(db, metric, by, program, filters)?;
    plain(
        "count",
        &rows,
        Some(&refresh),
        searched("aggregate_rows", rows.len(), 0, rows.len()),
    )
}

fn doctor(path: &Path, roots: &[Root]) -> Result<i32> {
    let (store, refresh) = refreshed_snapshot(path, roots)?;
    let db = &store.db;
    plain(
        "doctor",
        &[counting::doctor(db)?],
        Some(&refresh),
        searched("diagnostic", 0, 0, 1),
    )
}

fn sql(path: &Path, roots: &[Root], query: &str, bind_session: Option<&str>) -> Result<i32> {
    let (mut store, refresh) = refreshed_snapshot(path, roots)?;
    let rows: Vec<Value> = counting::sql(&mut store.db, query, bind_session)?
        .into_iter()
        .map(|row| json!({"data":row}))
        .collect();
    plain(
        "row",
        &rows,
        Some(&refresh),
        searched("sql_rows", rows.len(), 0, rows.len()),
    )
}

/// Rule: docs/formats.md `memory_page`.
fn memory(home: &Path, agents: &[Agent], query: &str, limit: usize) -> Result<i32> {
    let mut found = memory::search(home, agents, query, Instant::now() + sessidx::BUDGET)?;
    let matched = found.hits.len();
    let mut page = status(None, found.page(limit));
    page["matched_sections"] = json!(matched);
    let mut end = begin(page, found.hits.len())?;
    end["searched"] = searched(
        "memory_sections",
        found.sections,
        found.bytes,
        found.hits.len(),
    );
    end["searched"]["files"] = json!(found.files);
    end["stores"] = json!(found.stores);
    end["unreadable"] = json!(found.unreadable);
    end["files_left"] = json!(found.files_left);
    finish("memory", &found.hits, None, end)
}

fn index(path: &Path, roots: &[Root], full: bool) -> Result<i32> {
    let mut store = if full {
        Store::open_for_rebuild(path)?
    } else {
        Store::open(path)?
    };
    let report = store.refresh(roots, full, None)?;
    plain(
        "index",
        &[&report],
        Some(&report),
        searched("source_records", report.records, 0, report.records),
    )?;
    Ok(if report.stale { 2 } else { 0 })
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
    plain(
        "link",
        &links,
        None,
        searched("skill_paths", links.len(), 0, links.len()),
    )
}

fn fail(message: &str) -> io::Result<()> {
    let mut end = status(None, BTreeSet::from([Incomplete::Error]));
    end["type"] = json!("end");
    end["next"] = Value::Null;
    end["searched"] = json!({"unit":null,"records":0,"bytes":0,"returned":0});
    end["error"] = json!(redact(message));
    writeln!(io::stdout().lock(), "{end}")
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
