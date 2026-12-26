//! Reads another program's live SQLite database through a private APFS clone of
//! it. SQLite never gets the original's path: `mode=ro` creates and changes its
//! `-wal` and `-shm` files and holds back the writer's checkpoints, and
//! `immutable=1` returns old rows while a WAL exists.
//!
//! The clone holds the whole database, so also tables the caller did not list.
//! It is removed before the first row is read, and the connection that stays
//! open reads the listed columns only. Rules: docs/formats.md `clone_*`.

use rusqlite::{
    Connection, OpenFlags,
    config::DbConfig,
    hooks::{AuthAction, AuthContext, Authorization},
};
use std::{
    fmt::Write,
    fs::{self, DirBuilder, File, Permissions},
    io::{self, ErrorKind, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The tables an adapter reads, each with its columns. A statement over them
/// joins with `ON`: SQLite does not ask an authorizer about the right-hand
/// column of `USING` or `NATURAL`.
pub type Tables = &'static [(&'static str, &'static [&'static str])];

/// Why a database gave no connection. A reason starts with the file's path.
#[derive(Debug)]
pub enum Refused {
    Gone,
    Unreadable(String),
    Busy(String),
    /// A listed table or column is not there; `tables` are the names of those
    /// that are.
    Lacks {
        what: String,
        tables: Vec<String>,
    },
}

/// A change younger than this can share its status-change time with the next
/// one, and can still be in the middle of a write that no WAL header guards.
const YOUNG: Duration = Duration::from_millis(20);
/// Recovering a WAL cannot be interrupted and takes up to 0.8 ms per MB, so
/// this keeps one reading under half a second.
const WAL_LIMIT: u64 = 512 << 20;
/// What is waited before each further attempt.
const PAUSES: [Duration; 4] = [
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
];
/// The main file and the files SQLite keeps beside it that a clone takes. Never
/// `-shm`: without it SQLite reads the WAL itself.
const SUFFIXES: [&str; 3] = ["", "-wal", "-journal"];
const COPY: &str = "copy.db";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stat {
    dev: u64,
    inode: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

/// What tells a database that changed from one that did not, without opening
/// it.
pub struct Look {
    database: PathBuf,
    main: Stat,
    wal: Option<Stat>,
    journal: Option<Stat>,
    /// The WAL's header, when SQLite would accept it.
    header: Option<[u8; 32]>,
    taken: SystemTime,
}

impl Look {
    /// Stats and 32 bytes of the WAL, no wait.
    pub fn of(database: &Path) -> Result<Self, Refused> {
        let database = fs::canonicalize(database).map_err(|e| main_error(database, &e))?;
        // Taken before the stats, so that no change looks older than it is.
        let taken = SystemTime::now();
        let main = stat(&database)
            .map_err(|e| main_error(&database, &e))?
            .ok_or(Refused::Gone)?;
        let beside = |suffix| {
            let path = side(&database, suffix);
            stat(&path).map_err(|e| unreadable(&path, &e))
        };
        let (wal, journal) = (beside("-wal")?, beside("-journal")?);
        let log = side(&database, "-wal");
        let header = wal_header(&log).map_err(|e| unreadable(&log, &e))?;
        Ok(Self {
            database,
            main,
            wal,
            journal,
            header,
            taken,
        })
    }

    /// The text for `files.stamp`; its first four numbers are those of a log's
    /// stamp. None while a change is younger than 20 ms, so that the next
    /// refresh reads again.
    pub fn stamp(&self) -> Option<String> {
        if !self.older([Some(self.main), self.wal, self.journal]) {
            return None;
        }
        let Stat { mtime, ctime, .. } = self.main;
        let mut text = format!("{}:{}:{}:{}", mtime.0, mtime.1, ctime.0, ctime.1);
        for file in [Some(self.main), self.wal, self.journal] {
            let Some(s) = file else {
                text.push_str(":-");
                continue;
            };
            // Writing to a `String` cannot fail.
            let _ = write!(
                text,
                ":{}:{}:{}:{}.{}:{}.{}",
                s.dev, s.inode, s.size, s.mtime.0, s.mtime.1, s.ctime.0, s.ctime.1
            );
        }
        if let Some(header) = self.header {
            text.push(':');
            text.push_str(&hex::encode(header));
        }
        Some(text)
    }

    /// Whether the last status change of each of `files` was [`YOUNG`] ago.
    fn older(&self, files: [Option<Stat>; 3]) -> bool {
        files.into_iter().flatten().all(|file| {
            let (secs, nanos) = file.ctime;
            rested(self.taken, secs, nanos)
        })
    }
}

/// Whether what had this status-change time when it was looked at, at `taken`
/// or later, last changed [`YOUNG`] before.
pub(crate) fn rested(taken: SystemTime, secs: i64, nanos: i64) -> bool {
    let since = Duration::new(secs.max(0) as u64, nanos.clamp(0, 999_999_999) as u32);
    taken
        .duration_since(UNIX_EPOCH + since)
        .is_ok_and(|age| age >= YOUNG)
}

/// The directory of one clone, locked while it holds a file, so that
/// [`sweep`] can tell a dead reader's from a live one's.
struct Scratch {
    dir: PathBuf,
    dev: u64,
    _lock: File,
}

impl Scratch {
    /// None when a sweep holds the new directory for the moment.
    fn new(index: &Path) -> io::Result<Option<Self>> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (parent, prefix) = beside(index)?;
        let dir = loop {
            let mut name = prefix.clone();
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            name.push(format!("{}-{next}", std::process::id()));
            let dir = parent.join(name);
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        let lock = File::open(&dir)?;
        if lock.try_lock().is_err() {
            return Ok(None);
        }
        let dev = lock.metadata()?.dev();
        Ok(Some(Self {
            dir,
            dev,
            _lock: lock,
        }))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Gone already after a reading; a sweep takes what stays.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The directory of `index` and what the names of its clones start with.
fn beside(index: &Path) -> io::Result<(&Path, std::ffi::OsString)> {
    let mut prefix = index
        .file_name()
        .ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?
        .to_owned();
    prefix.push(".clone-");
    let parent = index.parent().filter(|p| !p.as_os_str().is_empty());
    Ok((parent.unwrap_or(Path::new(".")), prefix))
}

/// Removes the clones that killed readers left beside `index`. What cannot be
/// removed stays for the next sweep.
pub fn sweep(index: &Path) {
    let Ok((parent, prefix)) = beside(index) else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.as_bytes().strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let Some((pid, number)) = str::from_utf8(rest).ok().and_then(|s| s.split_once('-')) else {
            continue;
        };
        if pid.parse::<u32>().is_err()
            || number.parse::<u64>().is_err()
            || !entry.file_type().is_ok_and(|t| t.is_dir())
        {
            continue;
        }
        let path = entry.path();
        let Ok(dir) = File::open(&path) else {
            continue;
        };
        // An empty one may be a reader's that is about to lock it.
        // Never remove another file that happens to share the directory.
        if dir.try_lock().is_ok() && fs::read_dir(&path).is_ok_and(|mut d| d.next().is_some()) {
            for suffix in SUFFIXES.into_iter().rev() {
                let _ = fs::remove_file(side(&path.join(COPY), suffix));
            }
            let _ = fs::remove_dir(&path);
        }
    }
}

/// A connection to the state of `database` at one moment, which reads the
/// columns of `tables` and nothing else. The [`Look`] is that of the state the
/// connection shows. Never waits past `deadline`.
pub fn open(
    database: &Path,
    index: &Path,
    tables: Tables,
    deadline: Option<Instant>,
) -> Result<(Connection, Look), Refused> {
    sweep(index);
    for wait in std::iter::once(Duration::ZERO).chain(PAUSES) {
        pause(database, wait, deadline)?;
        let Some(look) = settled(database, deadline)? else {
            continue;
        };
        fits(&look.database, look.wal)?;
        if let Some(db) = read(&look, index, tables)? {
            return Ok((db, look));
        }
    }
    Err(busy(database))
}

/// Clones the files of `look` and opens them. None when the clone does not
/// hold one state of the database.
fn read(look: &Look, index: &Path, tables: Tables) -> Result<Option<Connection>, Refused> {
    let Some(clone) = copy(look, index)? else {
        return Ok(None);
    };
    let copied = side(&clone.dir.join(COPY), "-wal");
    let header = wal_header(&copied).map_err(|e| unreadable(&copied, &e))?;
    if !one_state(look, header, &Look::of(&look.database)?) {
        return Ok(None);
    }
    connect(&clone, tables)
        .map(Some)
        .map_err(|refused| refused.of(&look.database))
}

/// A look that a clone can be checked against: with a WAL header the header
/// tells the states apart; without one the files have to have rested, and are
/// given one chance to. None when they have not.
fn settled(database: &Path, deadline: Option<Instant>) -> Result<Option<Look>, Refused> {
    let rested =
        |look: &Look| look.header.is_some() || look.older([Some(look.main), look.journal, None]);
    let look = Look::of(database)?;
    if rested(&look) {
        return Ok(Some(look));
    }
    pause(database, YOUNG, deadline)?;
    let look = Look::of(database)?;
    Ok(rested(&look).then_some(look))
}

fn pause(database: &Path, wait: Duration, deadline: Option<Instant>) -> Result<(), Refused> {
    if wait.is_zero() {
        return Ok(());
    }
    if deadline.is_some_and(|end| Instant::now() + wait >= end) {
        return Err(Refused::Busy(format!(
            "{}: no time was left to wait for it to stop changing",
            database.display()
        )));
    }
    std::thread::sleep(wait);
    Ok(())
}

fn fits(database: &Path, wal: Option<Stat>) -> Result<(), Refused> {
    match wal {
        Some(wal) if wal.size > WAL_LIMIT => Err(Refused::Unreadable(format!(
            "{}: its write-ahead log holds {} MB, more than the {} MB read; it shrinks when the \
             program that has the database open is closed",
            database.display(),
            wal.size >> 20,
            WAL_LIMIT >> 20
        ))),
        _ => Ok(()),
    }
}

/// Clones the files of `look` into a new directory beside `index`. None when
/// that has to be tried again.
fn copy(look: &Look, index: &Path) -> Result<Option<Scratch>, Refused> {
    let made = Scratch::new(index).map_err(|e| unreadable(index, &e))?;
    let Some(clone) = made else {
        return Ok(None);
    };
    // `fs::copy` clones on one APFS volume and otherwise writes the bytes
    // anew, without a word.
    if clone.dev != look.main.dev {
        return Err(Refused::Unreadable(format!(
            "{}: it is on another volume than the index {}, so it cannot be cloned; keep the index \
             on the same volume",
            look.database.display(),
            index.display()
        )));
    }
    for suffix in SUFFIXES {
        let from = side(&look.database, suffix);
        let to = side(&clone.dir.join(COPY), suffix);
        match fs::copy(&from, &to) {
            Ok(_) => fs::set_permissions(&to, Permissions::from_mode(0o600))
                .map_err(|e| unreadable(&to, &e))?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if suffix.is_empty() {
                    return Err(Refused::Gone);
                }
            }
            Err(e) => return Err(unreadable(&from, &e)),
        }
    }
    // The WAL can have grown since the look.
    let wal = side(&clone.dir.join(COPY), "-wal");
    fits(
        &look.database,
        stat(&wal).map_err(|e| unreadable(&wal, &e))?,
    )?;
    Ok(Some(clone))
}

/// Whether a clone made between `before` and `after`, whose WAL starts with
/// `copied`, holds one state of the database.
fn one_state(before: &Look, copied: Option<[u8; 32]>, after: &Look) -> bool {
    let still = || {
        before.main == after.main
            && before.journal == after.journal
            && before.wal.map(|w| w.size) == after.wal.map(|w| w.size)
    };
    before.main.inode == after.main.inode
        && before.header == copied
        && copied == after.header
        && (copied.is_some() || still())
}

/// Opens the clone, removes it, and confines the connection to `tables`.
fn connect(clone: &Scratch, tables: Tables) -> Result<Connection, Refused> {
    let failed = |e: rusqlite::Error| Refused::Unreadable(e.to_string());
    let mut db = Connection::open_with_flags(
        clone.dir.join(COPY),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(failed)?;
    // The WAL's index stays in memory, so no `-shm` appears; a sort leaves no
    // text of the database in the temporary directory; and closing writes no
    // WAL frame into the clone.
    db.query_row("PRAGMA locking_mode=EXCLUSIVE", [], |_| Ok(()))
        .map_err(failed)?;
    db.execute_batch("PRAGMA temp_store=MEMORY")
        .map_err(failed)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .map_err(failed)?;
    let present = columns(&db, tables).map_err(failed)?;
    fs::remove_dir_all(&clone.dir).map_err(|e| unreadable(&clone.dir, &e))?;
    for &(table, wanted) in tables {
        let lacks = |what| Refused::Lacks {
            what,
            tables: present.iter().map(|(name, _)| name.clone()).collect(),
        };
        let Some((_, there)) = present.iter().find(|(name, _)| name == table) else {
            return Err(lacks(format!("no table `{table}`")));
        };
        if let Some(column) = wanted.iter().find(|c| !there.iter().any(|t| t == *c)) {
            return Err(lacks(format!("table `{table}` has no column `{column}`")));
        }
    }
    db.authorizer(Some(move |context: AuthContext<'_>| {
        let allowed = match context.action {
            AuthAction::Select | AuthAction::Recursive => true,
            AuthAction::Function { function_name } => {
                !function_name.eq_ignore_ascii_case("load_extension")
            }
            // An empty column is a table that is only counted.
            AuthAction::Read {
                table_name,
                column_name,
            } => tables.iter().any(|(table, columns)| {
                *table == table_name && (column_name.is_empty() || columns.contains(&column_name))
            }),
            _ => false,
        };
        if allowed {
            Authorization::Allow
        } else {
            Authorization::Deny
        }
    }))
    .map_err(failed)?;
    Ok(db)
}

/// Every table of the database, with the columns of those in `tables`. Its one
/// statement is all that runs before the clone is removed, and recovers the WAL.
fn columns(db: &Connection, tables: Tables) -> rusqlite::Result<Vec<(String, Vec<String>)>> {
    let listed: Vec<&str> = tables.iter().map(|(table, _)| *table).collect();
    let mut statement = db.prepare(
        "SELECT m.name, p.name FROM sqlite_schema m LEFT JOIN pragma_table_xinfo(\
         CASE WHEN m.name IN (SELECT value FROM json_each(?1)) THEN m.name END) p \
         WHERE m.type='table' ORDER BY m.name",
    )?;
    let mut rows = statement.query([serde_json::json!(listed).to_string()])?;
    let mut present: Vec<(String, Vec<String>)> = Vec::new();
    while let Some(row) = rows.next()? {
        let table: String = row.get(0)?;
        if present.last().is_none_or(|(last, _)| *last != table) {
            present.push((table, Vec::new()));
        }
        if let (Some(column), Some((_, columns))) = (row.get(1)?, present.last_mut()) {
            columns.push(column);
        }
    }
    Ok(present)
}

impl Refused {
    /// Names the file in a reason that SQLite gave for its clone.
    fn of(self, database: &Path) -> Self {
        match self {
            Self::Unreadable(why) => Self::Unreadable(format!("{}: {why}", database.display())),
            other => other,
        }
    }
}

fn unreadable(path: &Path, error: &io::Error) -> Refused {
    Refused::Unreadable(format!("{}: {error}", path.display()))
}

fn main_error(path: &Path, error: &io::Error) -> Refused {
    if error.kind() == ErrorKind::NotFound {
        Refused::Gone
    } else {
        unreadable(path, error)
    }
}

fn busy(database: &Path) -> Refused {
    Refused::Busy(format!(
        "{}: it changed each time it was read; run the query again",
        database.display()
    ))
}

fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// None for a file that is not there. Any other failure is one: a side file
/// that cannot be statted must not count as absent.
fn stat(path: &Path) -> io::Result<Option<Stat>> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some(Stat {
            dev: m.dev(),
            inode: m.ino(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        })),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The WAL's first 32 bytes when SQLite would accept them: its magic, format
/// version and checksum (<https://sqlite.org/fileformat2.html#walformat>). The magic is
/// that of a writer with this machine's byte order, little-endian.
fn wal_header(path: &Path) -> io::Result<Option<[u8; 32]>> {
    let mut header = [0; 32];
    match File::open(path).and_then(|mut f| f.read_exact(&mut header)) {
        Ok(()) => {}
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::UnexpectedEof) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    }
    let word = |at: usize| [header[at], header[at + 1], header[at + 2], header[at + 3]];
    let (mut a, mut b) = (0_u32, 0_u32);
    for at in (0..24).step_by(8) {
        a = a.wrapping_add(u32::from_le_bytes(word(at))).wrapping_add(b);
        b = b
            .wrapping_add(u32::from_le_bytes(word(at + 4)))
            .wrapping_add(a);
    }
    let stored = |at| u32::from_be_bytes(word(at));
    let counts = (stored(0), stored(4), stored(24), stored(28)) == (0x377f_0682, 3_007_000, a, b);
    Ok(counts.then_some(header))
}

#[cfg(test)]
mod tests;
