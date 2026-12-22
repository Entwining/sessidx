mod derived;
mod files;
mod lock;
mod rollups;
mod rows;
mod schema;

use crate::discovery::{self, DiscoveredFile, Presence, Root, RootKind, UncheckedRoot};
use anyhow::{Context, Result};
use derived::{delete_file, settle};
use files::{FileCoverage, FileMeta};
pub use lock::WriterLock;
pub use rollups::{DAILY_COUNTS, PROGRAM_COUNTS, Rollup};
use rusqlite::{Connection, config::DbConfig};
use schema::schema_version;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const MAX_RECORD: usize = 16 * 1024 * 1024;
pub const SCHEMA_VERSION: i64 = 18;
/// The version of what every parser shares in how records become rows:
/// normalization, redaction, outcomes, denials, shell sites, and the rows of
/// each item. Each adapter has its own beside it. A file indexed by another
/// version is read again from its first record, so that a parser change reaches
/// its rows without a rebuild. Rule: docs/formats.md `parser_version`.
pub const PARSER_VERSION: i64 = 11;

#[derive(Default, Debug, Serialize)]
pub struct Refresh {
    pub deferred_tails: usize,
    pub parse_errors: u64,
    pub files_changed: usize,
    pub records: usize,
    pub stale: bool,
    pub continuation: Option<String>,
    pub missing_roots: Vec<String>,
    pub unchecked_roots: Vec<UncheckedRoot>,
    pub writer_busy: bool,
}

impl Refresh {
    /// Notes that the index is behind the logs, first at `path`.
    fn leave(&mut self, path: &Path) {
        self.stale = true;
        self.continuation
            .get_or_insert_with(|| path.to_string_lossy().into_owned());
    }
}

pub struct Store {
    pub db: Connection,
    pub path: PathBuf,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_mode(path, false)
    }

    /// Opens an index that may be older, for a refresh that replaces it. No
    /// query opens one this way.
    pub fn open_for_index(path: &Path) -> Result<Self> {
        Self::open_mode(path, true)
    }

    fn open_mode(path: &Path, replacing: bool) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && !parent.exists()
        {
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(50))?;
        // Plans independent of bound values keep cached statements prepared.
        // Rule: docs/formats.md `statement_reuse`.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
        // An unknown name in double quotes is an error, not a string.
        // Rule: docs/formats.md `sql_missing_name`.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
        // Room for all the statements that write a record, which the default of
        // 16 would prepare again and again.
        db.set_prepared_statement_cache_capacity(64);
        schema_version(&db, path, replacing)?;
        Ok(Self {
            db,
            path: path.into(),
        })
    }

    pub fn lock(&self, deadline: Option<Instant>) -> Result<Option<WriterLock>> {
        WriterLock::acquire(&self.path, deadline)
    }

    pub fn refresh(
        &mut self,
        roots: &[Root],
        full: bool,
        budget: Option<Duration>,
    ) -> Result<Refresh> {
        let deadline = budget.map(|d| Instant::now() + d);
        let Some(lock) = self.lock(deadline)? else {
            return self.busy_refresh(roots);
        };
        self.refresh_locked(&lock, roots, full, budget, deadline)
    }

    /// Refreshes within `budget`, then begins the read transaction a query
    /// answers from before another process can write. It reads what is
    /// committed when the writer lock was not to be had.
    pub fn refresh_and_snapshot(&mut self, roots: &[Root], budget: Duration) -> Result<Refresh> {
        let deadline = Some(Instant::now() + budget);
        let lock = self.lock(deadline)?;
        let report = match &lock {
            Some(lock) => self.refresh_locked(lock, roots, false, Some(budget), deadline)?,
            None => self.busy_refresh(roots)?,
        };
        self.begin_snapshot(&report)?;
        Ok(report)
    }

    fn refresh_locked(
        &mut self,
        lock: &WriterLock,
        roots: &[Root],
        full: bool,
        budget: Option<Duration>,
        deadline: Option<Instant>,
    ) -> Result<Refresh> {
        // An older index is replaced as by a full rebuild. The next refresh
        // then finds this version, and goes on from the files already indexed.
        // Read under the lock, so that two replacements cannot follow one
        // another.
        let version = schema_version(&self.db, &self.path, true)?;
        let reset = full || (version != 0 && version != SCHEMA_VERSION);
        // The writer lock keeps the metadata snapshot stable while the roots
        // are walked. Neither read depends on the other.
        let (discovered, metadata) = std::thread::scope(|scope| {
            let walk = scope.spawn(|| discovery::files(roots));
            let metadata = self.load_existing(reset);
            (walk.join().expect("discovery worker panicked"), metadata)
        });
        let discovery::Discovered {
            mut files,
            presence,
        } = discovered?;
        let (existing, rebuild_paths) = metadata?;
        let held = |root: &Path| {
            if reset {
                rebuild_paths
                    .iter()
                    .any(|path| Path::new(path).starts_with(root))
            } else {
                existing
                    .keys()
                    .any(|path| Path::new(path).starts_with(root))
            }
        };
        // A missing session directory that never held indexed files is one this
        // user does not have; one that did (moved, unmounted) leaves its rows
        // unverified. A shell log is one file the user owns, so one that is gone
        // was deleted or moved and leaves nothing to verify. A root that could
        // not be checked may hold anything. Rules: docs/formats.md
        // `typed_commands`, `root_unchecked`.
        let unverified = roots
            .iter()
            .zip(&presence)
            .find(|(r, presence)| match presence {
                Presence::Present => false,
                Presence::Missing => r.source != RootKind::Shell && held(&r.path),
                Presence::Unchecked(_) => true,
            });
        // A rebuild would drop the rows that keep later refreshes stale.
        if let (true, Some((root, presence))) = (reset, unverified) {
            let (source, path) = (root.source.name(), root.path.display());
            match presence {
                Presence::Unchecked(error) => anyhow::bail!(
                    "{source} root {path} cannot be checked: {error}; make it readable, or pass --root for each root that remains"
                ),
                _ => anyhow::bail!(
                    "{source} root {path} is missing but holds indexed records; restore it, or pass --root for each root that remains"
                ),
            }
        }
        let (missing_roots, unchecked_roots) = discovery::absent(roots, &presence);
        self.initialize(lock, reset)?;
        // A refresh that cannot build a changed index writes nothing, because
        // the writer's upserts name unique indexes as their conflict targets;
        // it reports the work left like a spent budget, and `index` builds
        // the indexes.
        let reconciled = self.reconcile_definitions(budget.is_none())?;
        let deadline = if reconciled.pending_indexes {
            Some(Instant::now())
        } else {
            deadline
        };
        let mut report = Refresh {
            missing_roots,
            unchecked_roots,
            stale: unverified.is_some(),
            ..Refresh::default()
        };
        let discovered: HashSet<&Path> = files.iter().map(|f| f.path.as_path()).collect();
        let roots_where = |wanted: fn(&Presence) -> bool| -> Vec<&Path> {
            roots
                .iter()
                .zip(&presence)
                .filter(|(_, p)| wanted(p))
                .map(|(r, _)| r.path.as_path())
                .collect()
        };
        let present = roots_where(|p| matches!(p, Presence::Present));
        let unchecked = roots_where(|p| matches!(p, Presence::Unchecked(_)));
        // Only the shell logs this refresh reads, or cannot check, keep their
        // rows, as in a clean index of these roots, so a deleted or moved log's
        // rows go.
        let shell = RootKind::Shell.name();
        let mut vanished: Vec<(i64, String)> = existing
            .iter()
            .filter(|(path, meta)| {
                let path = Path::new(path);
                let under = |roots: &[&Path]| roots.iter().any(|root| path.starts_with(root));
                (under(&present) || meta.source == shell && !under(&unchecked))
                    && !discovered.contains(path)
            })
            .map(|(path, meta)| (meta.id, path.clone()))
            .collect();
        // One walk is no proof that a log is gone: it lists one that moves
        // between two of its reads at neither place. Rule: docs/formats.md
        // `moved_log`.
        if !vanished.is_empty() {
            let mut found = discovery::files(roots)?.files;
            found.retain(|file| !discovered.contains(file.path.as_path()));
            vanished.retain(|(_, path)| found.iter().all(|file| file.path != Path::new(path)));
            files.extend(found);
        }
        vanished.sort_by_key(|(id, _)| *id);
        let (stale_files, files) = partition_stale_parser(files, &existing);
        self.index_files(files, &existing, deadline, &mut report)?;
        // Rows of vanished files go after new records, which lookups need
        // first, and within the same budget, because each deletion is a
        // transaction that cannot be interrupted. Rule: docs/formats.md
        // `refresh_budget`.
        self.delete_files(vanished, deadline, &mut report)?;
        self.index_files(stale_files, &existing, deadline, &mut report)?;
        if budget.is_none() {
            self.maintenance(reconciled.changed_indexes)?;
        }
        report.parse_errors = parse_errors(&self.db)?;
        Ok(report)
    }

    fn busy_refresh(&self, roots: &[Root]) -> Result<Refresh> {
        // Nothing is indexed without the lock, but the report still
        // describes the roots and the committed index.
        let parse_errors = if schema_version(&self.db, &self.path, true)? == SCHEMA_VERSION {
            parse_errors(&self.db)?
        } else {
            0
        };
        let (missing_roots, unchecked_roots) =
            discovery::absent(roots, &discovery::presence(roots));
        Ok(Refresh {
            stale: true,
            writer_busy: true,
            missing_roots,
            unchecked_roots,
            parse_errors,
            ..Refresh::default()
        })
    }

    fn load_existing(&self, reset: bool) -> Result<(HashMap<String, FileMeta>, Vec<String>)> {
        let has_files_table = self.db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='files'",
            [],
            |r| r.get::<_, i64>(0),
        )? == 1;
        if !has_files_table {
            return Ok((HashMap::new(), Vec::new()));
        }
        // A rebuild may open an older schema whose `files` table lacks newer
        // columns, so it reads only `path` to check missing roots.
        if reset {
            let paths = self
                .db
                .prepare("SELECT path FROM files")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            return Ok((HashMap::new(), paths));
        }
        Ok((FileMeta::load_all(&self.db)?, Vec::new()))
    }

    /// Compacts the database when due and refreshes planner statistics on
    /// unbudgeted `index` runs. Rules: docs/formats.md `index_compaction`,
    /// `planner_statistics`.
    fn maintenance(&mut self, changed_indexes: bool) -> Result<()> {
        let compact = compaction_due(&self.db)?;
        if compact {
            self.db
                .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
                .context("the index is built and answers queries, but compacting it failed; compaction needs free disk space up to twice the database size, and `sessidx index` runs it again")?;
            self.db.execute("UPDATE index_identity SET written=0", [])?;
        }
        // Full `ANALYZE` (without a low `analysis_limit`) avoids prefix-sampling
        // bias on small per-session indexes. Clearing any existing `sqlite_stat1` rows first
        // ensures a failed `ANALYZE` after compaction runs again on the next
        // `sessidx index` without repeating `VACUUM`.
        if (compact || changed_indexes || !has_statistics(&self.db)?) && should_analyze(&self.db)? {
            if has_stat_table(&self.db)? {
                self.db.execute("DELETE FROM sqlite_stat1", [])?;
            }
            self.db
                .execute_batch("ANALYZE")
                .context("the index is built and answers queries, but updating planner statistics failed; `sessidx index` runs it again")?;
        }
        Ok(())
    }

    /// Deletes the rows of `files` in order until the deadline, recording where
    /// it stopped.
    fn delete_files(
        &mut self,
        files: Vec<(i64, String)>,
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<()> {
        for (id, path) in files {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(Path::new(&path));
                break;
            }
            let tx = self.db.transaction()?;
            delete_file(&tx, id)?;
            settle(&tx, None)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Indexes `files` in order until the deadline, recording where it stopped.
    fn index_files(
        &mut self,
        files: Vec<DiscoveredFile>,
        existing: &HashMap<String, FileMeta>,
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<()> {
        for file in files {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(&file.path);
                break;
            }
            let cached = existing.get(file.path.to_string_lossy().as_ref());
            let Some(result) = self.index_file(
                file.source,
                &file.path,
                file.meta.as_ref(),
                cached,
                deadline,
            )?
            else {
                // The agent archived or deleted the log after the walk listed
                // it, so the next walk finds where it is. Rule: docs/formats.md
                // `moved_log`.
                report.leave(&file.path);
                continue;
            };
            report.files_changed += usize::from(result.changed);
            report.records += result.records;
            if result.coverage == FileCoverage::DeferredTail {
                report.deferred_tails += 1;
            }
            if result.coverage == FileCoverage::BudgetExhausted {
                report.leave(&file.path);
                break;
            }
        }
        Ok(())
    }
}

/// Splits out files indexed by an older parser version so they reindex after
/// new records and deletions, most recently changed first. Rule:
/// docs/formats.md `parser_version`.
fn partition_stale_parser(
    files: Vec<DiscoveredFile>,
    existing: &HashMap<String, FileMeta>,
) -> (Vec<DiscoveredFile>, Vec<DiscoveredFile>) {
    let current =
        |m: &FileMeta| RootKind::named(&m.source).is_some_and(|k| k.version() == m.parser);
    if existing.values().all(current) {
        return (Vec::new(), files);
    }
    let (mut stale, current): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| {
        existing
            .get(f.path.to_string_lossy().as_ref())
            .is_some_and(|meta| meta.parser != f.source.version())
    });
    stale.sort_by(|a, b| {
        let a_ts = existing
            .get(a.path.to_string_lossy().as_ref())
            .map_or(0, FileMeta::modified_secs);
        let b_ts = existing
            .get(b.path.to_string_lossy().as_ref())
            .map_or(0, FileMeta::modified_secs);
        b_ts.cmp(&a_ts).then_with(|| a.path.cmp(&b.path))
    });
    (stale, current)
}

/// Minimum indexed files and lines before `ANALYZE` stores planner statistics:
/// larger delays statistics on small histories, smaller lets tiny-table or
/// single-session counts in `sqlite_stat1` turn indexed lookups into table
/// scans as history grows. Rule: docs/formats.md `planner_statistics`.
const MIN_ANALYZE_FILES: i64 = 10;
const MIN_ANALYZE_LINES: i64 = 10_000;

fn should_analyze(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT count(*)>=? AND coalesce(sum(records_indexed),0)>=? FROM files",
        [MIN_ANALYZE_FILES, MIN_ANALYZE_LINES],
        |r| r.get(0),
    )?)
}

fn has_stat_table(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='sqlite_stat1')",
        [],
        |r| r.get(0),
    )?)
}

/// Whether `ANALYZE` has stored non-empty planner statistics. Rule:
/// docs/formats.md `planner_statistics`.
pub fn has_statistics(db: &Connection) -> Result<bool> {
    if !has_stat_table(db)? {
        return Ok(false);
    }
    Ok(
        db.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_stat1)", [], |r| {
            r.get(0)
        })?,
    )
}

fn parse_errors(db: &Connection) -> Result<u64> {
    Ok(db.query_row(
        "SELECT coalesce(sum(parse_errors),0)+(SELECT coalesce(sum(parse_errors),0) FROM transcripts WHERE parse_errors>0) FROM files",
        [],
        |r| r.get(0),
    )?)
}

/// Whether more than half of the indexed records were written since the index
/// was last compacted. Rule: docs/formats.md `index_compaction`.
pub fn compaction_due(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT written*2>(SELECT coalesce(sum(records_indexed),0) FROM files) FROM index_identity",
        [],
        |r| r.get(0),
    )?)
}
