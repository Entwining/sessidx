mod derived;
mod directories;
mod files;
mod listed;
mod lock;
mod packs;
mod rollups;
mod rows;
mod schema;

use crate::discovery::{self, DiscoveredFile, Presence, Root, RootKind};
use crate::sources::{Archive, Asked, Observed, Status, Trouble, troubles};
use anyhow::{Context, Result};
use derived::{delete_file, settle};
pub(crate) use files::Look;
use files::{FileCoverage, FileMeta, IndexedFile};
pub use lock::WriterLock;
pub(crate) use packs::key as log_key;
use packs::{Listing, recheck_moved};
pub use rollups::{DAILY_COUNTS, PROGRAM_COUNTS, Rollup};
use rusqlite::{Connection, config::DbConfig};
use schema::schema_version;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::{self, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const MAX_RECORD: usize = 16 * 1024 * 1024;
pub const SCHEMA_VERSION: i64 = 20;
/// The version of what every parser shares in how records become rows:
/// normalization, redaction, outcomes, denials, shell sites, and the rows of
/// each item. Each adapter has its own beside it. A file indexed by another
/// version is read again from its first record, so that a parser change reaches
/// its rows without a rebuild. Rule: docs/formats.md `parser_version`.
pub const PARSER_VERSION: i64 = 12;

#[derive(Default, Debug, Serialize)]
pub struct Refresh {
    pub deferred_tails: usize,
    pub parse_errors: u64,
    pub files_changed: usize,
    pub records: usize,
    pub stale: bool,
    pub continuation: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Trouble>,
    pub writer_busy: bool,
    #[serde(skip)]
    unsupported_requested: bool,
    /// What was seen of each root, and the files that could not be read, from
    /// which [`Self::answer`] names the sources.
    #[serde(skip)]
    pub observed: Vec<Observed>,
    #[serde(skip)]
    pub problems: Vec<(PathBuf, Status, String)>,
    /// What was seen of the archive, if this index reads one.
    #[serde(skip)]
    pub archive: Option<Archive>,
    /// The agents whose form changed, as [`crate::sources::changed`] found
    /// them in this snapshot.
    #[serde(skip)]
    pub changed: Vec<Trouble>,
    /// The path of the source whose trouble a page already gives as the cause of
    /// the records that it lacks.
    #[serde(skip)]
    pub told: Option<String>,
}

impl Refresh {
    /// Names the sources in trouble for a caller who asked `asked`, and says
    /// whether the answer is stale.
    pub fn answer(&mut self, asked: &Asked) {
        let (mut sources, mut counted) = troubles(&self.observed, &self.problems, asked);
        // What a pack holds could be part of any answer about its agents.
        if let Some(archive) = &self.archive
            && let Some(trouble) = archive.trouble(&self.problems, asked)
        {
            counted = true;
            sources.push(trouble);
        }
        // A root has one entry, and what was not read says more than what
        // its rows lack.
        for changed in &self.changed {
            if !sources.iter().any(|s| s.path == changed.path) {
                sources.push(changed.clone());
            }
        }
        self.unsupported_requested =
            !asked.agents.is_empty() && sources.iter().any(|s| s.status == Status::Unsupported);
        self.sources = sources;
        self.stale = self.writer_busy || self.continuation.is_some() || counted;
    }

    /// A stale answer is incomplete, and so is one about an agent whose newest
    /// sessions lost something, however current its rows.
    pub fn incomplete(&self) -> bool {
        self.stale || self.sources.iter().any(|source| self.withholds(source))
    }

    /// Whether what is wrong with a source leaves the answer incomplete.
    pub fn withholds(&self, source: &Trouble) -> bool {
        source.status != Status::Unsupported || self.unsupported_requested
    }
}

impl Refresh {
    /// Notes that the index is behind the logs, first at `path`.
    fn leave(&mut self, path: &Path) {
        self.stale = true;
        self.continuation
            .get_or_insert_with(|| path.to_string_lossy().into_owned());
    }

    /// Counts what was read of the log at `path`, and returns why it could not
    /// be read.
    fn add(&mut self, path: &Path, indexed: IndexedFile) -> Option<String> {
        self.files_changed += usize::from(indexed.changed);
        self.records += indexed.records;
        if indexed.coverage == FileCoverage::BudgetExhausted {
            self.leave(path);
        }
        indexed.reason
    }
}

/// Where the packs lie that a store reads. Rule: docs/formats.md `packed_log`.
pub struct ArchiveDir {
    pub path: PathBuf,
    /// It was named with `--archive`.
    pub given: bool,
}

pub struct Store {
    pub db: Connection,
    pub path: PathBuf,
    /// `None` reads no archive but the one the index already reads.
    pub archive: Option<ArchiveDir>,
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
            archive: None,
        })
    }

    pub fn lock(&self, deadline: Option<Instant>) -> Result<Option<WriterLock>> {
        WriterLock::acquire(&self.path, deadline)
    }

    /// Refreshes as `index` does. Only `full` always replaces an existing index.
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
        // The next refresh finds this version, and goes on from the files
        // already indexed. Read under the lock, so that two replacements cannot
        // follow one another.
        let version = schema_version(&self.db, &self.path, true)?;
        let reset = full || (version != 0 && version != SCHEMA_VERSION);
        // The walk fills the directory cache. The catalog and file keys can
        // be rebuilt in place. Rule: docs/formats.md `schema_replacement`.
        let reuse = !full
            && budget.is_none()
            && (version, SCHEMA_VERSION) == (19, 20)
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM files WHERE records_indexed>0)",
                [],
                |r| r.get(0),
            )?;
        self.refresh_locked(&lock, roots, reset, reuse, deadline)
    }

    /// Refreshes within `budget`, then begins the read transaction a query
    /// answers from before another process can write. It reads what is
    /// committed when the writer lock was not to be had. It never replaces an
    /// index.
    pub fn refresh_and_snapshot(&mut self, roots: &[Root], budget: Duration) -> Result<Refresh> {
        let deadline = Some(Instant::now() + budget);
        let lock = self.lock(deadline)?;
        let report = match &lock {
            Some(lock) => {
                // Another Sessidx can have written the index since this one
                // opened it.
                schema_version(&self.db, &self.path, false)?;
                self.refresh_locked(lock, roots, false, false, deadline)?
            }
            None => self.busy_refresh(roots)?,
        };
        self.begin_snapshot(&report)?;
        Ok(report)
    }

    fn refresh_locked(
        &mut self,
        lock: &WriterLock,
        roots: &[Root],
        reset: bool,
        reuse: bool,
        deadline: Option<Instant>,
    ) -> Result<Refresh> {
        let known = self.known_directories(reset)?;
        // The writer lock keeps the metadata snapshot stable while the roots
        // are walked. Neither read depends on the other.
        let (discovered, metadata) = std::thread::scope(|scope| {
            let walk = scope.spawn(|| discovery::files(roots, &known));
            let metadata = self.load_existing(reset && !reuse);
            (walk.join().expect("discovery worker panicked"), metadata)
        });
        let discovery::Discovered {
            mut files,
            presence,
            signs,
            listed,
        } = discovered?;
        let (mut existing, rebuild_paths) = metadata?;
        let held = |root: &Path| {
            rebuild_paths
                .iter()
                .chain(existing.keys())
                .any(|path| Path::new(path).starts_with(root))
        };
        // A missing session directory that never held indexed files is one this
        // user does not have; one that did (moved, unmounted) leaves its rows
        // unverified. A root that could not be checked may hold anything.
        let mut observed = observe(&self.path, roots, presence, signs, held);
        let mut packs = self.list_packs()?;
        let checked = if reset {
            refuse_reset(&observed, packs.as_ref(), &self.db)?
        } else {
            Vec::new()
        };
        let reuse = reuse
            && packs.as_ref().is_none_or(|packs| packs.missing.is_empty())
            && can_reuse_paths(&existing, &files, roots);
        if reset && !reuse {
            existing.clear();
        }
        self.initialize(lock, reset, &checked, deadline.is_some(), reuse)?;
        if reset {
            packs = self.list_packs()?;
        }
        // A refresh that cannot build a changed index writes nothing, because
        // the writer's upserts name unique indexes as their conflict targets;
        // it reports the work left like a spent budget, and `index` builds
        // the indexes.
        let reconciled = self.reconcile_definitions(deadline.is_none())?;
        let deadline = reconciled.pending_indexes.then(Instant::now).or(deadline);
        let mut report = Refresh::default();
        // Paths are compared as bytes, because hashing the parts of each is much
        // slower.
        let discovered: HashSet<&OsStr> = files.iter().map(|f| f.path.as_os_str()).collect();
        let roots_where = |wanted: fn(&Presence) -> bool| -> Vec<&Path> {
            observed
                .iter()
                .filter(|seen| wanted(&seen.presence))
                .map(|seen| seen.root.path.as_path())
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
                !discovered.contains(path.as_os_str())
                    && (under(&present) || meta.source == shell && !under(&unchecked))
            })
            .map(|(path, meta)| (meta.id, path.clone()))
            .collect();
        // One walk is no proof that a log is gone: it lists one that moves
        // between two of its reads at neither place. Rule: docs/formats.md
        // `moved_log`.
        if !vanished.is_empty() {
            let again = discovery::files(roots, &known)?;
            let mut found = again.files;
            found.retain(|file| !discovered.contains(file.path.as_os_str()));
            vanished.retain(|(_, path)| found.iter().all(|file| file.path != Path::new(path)));
            files.extend(found);
            for (seen, now) in observed.iter_mut().zip(again.presence) {
                if matches!(seen.presence, Presence::Present) && !matches!(now, Presence::Present) {
                    (seen.held, seen.presence) = (true, now);
                    vanished.clear();
                }
            }
        }
        vanished.sort_by_key(|(id, _)| *id);
        let (stale_files, current) = partition_stale_parser(&files, &existing);
        self.index_files(&current, roots, &existing, deadline, &mut report)?;
        let whole = match &packs {
            Some(packs) => {
                packs.report(&mut report);
                self.read_manifests(packs, deadline, &mut report)?
            }
            None => true,
        };
        // Rows of vanished files go after new records, which lookups need
        // first, and within the same budget, because each deletion is a
        // transaction that cannot be interrupted. Rule: docs/formats.md
        // `refresh_budget`.
        let gone = self.keep_packed(&mut vanished, &existing, whole)?;
        self.delete_files(gone, &existing, deadline, &mut report)?;
        self.index_files(&stale_files, roots, &existing, deadline, &mut report)?;
        self.settle_packs(&vanished, deadline, &mut report)?;
        self.keep_directories(listed)?;
        self.fill_directories(roots, deadline)?;
        if deadline.is_none() {
            self.maintenance(reconciled.changed_indexes)?;
        }
        report.parse_errors = parse_errors(&self.db)?;
        report.deferred_tails = deferred_tails(&self.db)?;
        report.observed = observed;
        report.answer(&Asked::default());
        Ok(report)
    }

    fn busy_refresh(&self, roots: &[Root]) -> Result<Refresh> {
        // Nothing is indexed without the lock, but the report still
        // describes the roots and the committed index.
        let current = schema_version(&self.db, &self.path, true)? == SCHEMA_VERSION;
        let (parse_errors, deferred_tails) = if current {
            (parse_errors(&self.db)?, deferred_tails(&self.db)?)
        } else {
            (0, 0)
        };
        let paths = self.load_existing(true)?.1;
        let held = |root: &Path| paths.iter().any(|path| Path::new(path).starts_with(root));
        let mut report = Refresh {
            writer_busy: true,
            parse_errors,
            deferred_tails,
            observed: observe(
                &self.path,
                roots,
                discovery::presence(roots),
                Vec::new(),
                held,
            ),
            ..Refresh::default()
        };
        if let Some(packs) = self.list_packs()? {
            packs.report(&mut report);
        }
        report.answer(&Asked::default());
        Ok(report)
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
            // What is in a pack is under no root.
            let live = if self.db.column_exists(None, "files", "pack_id")? {
                "SELECT path FROM files WHERE pack_id IS NULL"
            } else {
                "SELECT path FROM files"
            };
            let paths = self
                .db
                .prepare(live)?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            return Ok((HashMap::new(), paths));
        }
        Ok((FileMeta::load_live(&self.db)?, Vec::new()))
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
        existing: &HashMap<String, FileMeta>,
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<()> {
        for (id, path) in files {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(Path::new(&path));
                break;
            }
            if RootKind::named(&existing[&path].source)
                .and_then(RootKind::database)
                .is_some()
                && !self.empty_database(id, deadline)?
            {
                report.leave(Path::new(&path));
                break;
            }
            self.delete_file(id)?;
        }
        Ok(())
    }

    fn delete_file(&mut self, id: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        delete_file(&tx, id)?;
        settle(&tx, None)?;
        Ok(tx.commit()?)
    }

    /// Indexes `files` in order until the deadline, recording where it stopped.
    fn index_files(
        &mut self,
        files: &[&DiscoveredFile],
        roots: &[Root],
        existing: &HashMap<String, FileMeta>,
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<()> {
        for file in files {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(&file.path);
                break;
            }
            let path = file.path.to_string_lossy();
            let live = existing.get(path.as_ref());
            let source = file.source.name();
            if live.is_none_or(|old| old.source != source) {
                if let Some(old) = live {
                    recheck_moved(&self.db, &old.source, &path)?;
                }
                recheck_moved(&self.db, source, &path)?;
            }
            // One that is back in place of its copy in a pack.
            let packed = match live {
                Some(_) => None,
                None => FileMeta::named(&self.db, &path)?,
            };
            let cached = live.or(packed.as_ref());
            let Some(result) = self.index_file(file, roots, cached, deadline)? else {
                // The agent archived or deleted the log after the walk listed
                // it, so the next walk finds where it is. Rule: docs/formats.md
                // `moved_log`.
                report.leave(&file.path);
                continue;
            };
            let coverage = result.coverage;
            if let Some(error) = report.add(&file.path, result) {
                let status = if coverage == FileCoverage::Unsupported {
                    Status::Unsupported
                } else {
                    Status::Unreadable
                };
                report.problems.push((file.path.clone(), status, error));
            }
            if coverage == FileCoverage::BudgetExhausted {
                break;
            }
        }
        Ok(())
    }
}

/// SQLite distinguishes spellings that Path treats as equal. A vanished log
/// can go through normal refresh only if the walk covered its root.
fn can_reuse_paths(
    existing: &HashMap<String, FileMeta>,
    files: &[DiscoveredFile],
    roots: &[Root],
) -> bool {
    let discovered: HashSet<&Path> = files.iter().map(|f| f.path.as_path()).collect();
    existing.keys().all(|path| {
        let path = Path::new(path);
        match discovered.get(path) {
            Some(found) => found.as_os_str() == path.as_os_str(),
            None => roots.iter().any(|root| path.starts_with(&root.path)),
        }
    })
}

/// Refuses a rebuild that would drop the rows that keep later refreshes stale.
fn refuse_reset(
    observed: &[Observed],
    packs: Option<&Listing>,
    db: &Connection,
) -> Result<Vec<packs::Checked>> {
    for seen in observed {
        let (source, path) = (seen.root.source.name(), seen.root.path.display());
        match &seen.presence {
            Presence::Unchecked(error) => anyhow::bail!(
                "the {source} root cannot be checked: cannot read {error}; make it readable, or pass --root for each root that remains"
            ),
            Presence::Missing if seen.held => anyhow::bail!(
                "{source} root {path} is missing but holds indexed records; restore it, or pass --root for each root that remains"
            ),
            _ => {}
        }
    }
    packs.map_or_else(|| Ok(Vec::new()), |packs| packs.refuse_reset(db))
}

/// Pairs each root with what was seen of it. A shell log is one file the user
/// owns, so one that is gone was deleted or moved and leaves nothing to
/// verify, whatever rows it had. Rules: docs/formats.md `typed_commands`,
/// `root_unchecked`.
fn observe(
    index: &Path,
    roots: &[Root],
    presence: Vec<Presence>,
    signs: Vec<Option<&'static str>>,
    held: impl Fn(&Path) -> bool,
) -> Vec<Observed> {
    let observed: Vec<_> = roots
        .iter()
        .zip(presence)
        .enumerate()
        .map(|(i, (root, presence))| Observed {
            sign: signs.get(i).copied().flatten(),
            held: matches!(presence, Presence::Missing)
                && root.source != RootKind::Shell
                && held(&root.path),
            root: root.clone(),
            presence,
        })
        .collect();
    // A killed reader can leave a clone even when the source never changes again.
    if observed.iter().any(|seen| {
        (seen.root.source.database().is_some()
            || matches!(seen.root.source, RootKind::Agent(a) if a.directories.is_some()))
            && (seen.held || !matches!(seen.presence, Presence::Missing))
    }) {
        crate::clone::sweep(index);
    }
    observed
}

/// Splits out files indexed by an older parser version so they reindex after
/// new records and deletions, most recently changed first. Rule:
/// docs/formats.md `parser_version`.
fn partition_stale_parser<'f>(
    files: &'f [DiscoveredFile],
    existing: &HashMap<String, FileMeta>,
) -> (Vec<&'f DiscoveredFile>, Vec<&'f DiscoveredFile>) {
    let current =
        |m: &FileMeta| RootKind::named(&m.source).is_some_and(|k| k.version() == m.parser);
    if existing.values().all(current) {
        return (Vec::new(), files.iter().collect());
    }
    let (mut stale, current): (Vec<_>, Vec<_>) = files.iter().partition(|f| {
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
        "SELECT coalesce(sum(parse_errors),0)+(SELECT coalesce(sum(parse_errors),0) FROM transcripts WHERE parse_errors>0) FROM files WHERE parse_errors>0",
        [],
        |r| r.get(0),
    )?)
}

/// The files whose last line has no end, live or in a pack. Rule:
/// docs/formats.md `deferred_tail`.
fn deferred_tails(db: &Connection) -> Result<usize> {
    Ok(db.query_row(
        "SELECT count(*) FROM files WHERE status='deferred_tail'",
        [],
        |r| r.get(0),
    )?)
}

/// What an answer that ran out of time says when [`compaction_due`].
pub const COMPACT: &str = "most of the index was written since it was last compacted, which slows reads that are not cached; run `sessidx index` to compact it";

/// Whether more than half of the indexed records were written since the index
/// was last compacted. Rule: docs/formats.md `index_compaction`.
pub fn compaction_due(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT written*2>(SELECT coalesce(sum(records_indexed),0) FROM files) FROM index_identity",
        [],
        |r| r.get(0),
    )?)
}
