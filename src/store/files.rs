#[path = "database.rs"]
mod database;

use super::{
    MAX_RECORD, Store,
    derived::{delete_file, delete_from, mark, settle},
    rollups::add_counts,
    rows::{Place, Record},
};
use crate::{
    adapters::{self, Adapter, Transcript},
    discovery::RootKind,
    model::{State, name},
    normalize::{Digest, sha256, stored_time},
    redaction::Label,
    source::{self, Source},
};
use anyhow::Result;
use rusqlite::{
    Connection, ToSql, Transaction, params,
    types::{Assign, FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use std::{
    fs,
    io::{self, BufRead},
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FileCoverage {
    Ready,
    DeferredTail,
    BudgetExhausted,
    Unsupported,
    Unreadable,
}
impl ToSql for FileCoverage {
    fn to_sql(&self, a: Assign) -> rusqlite::Result<()> {
        match self {
            Self::Unsupported => "unsupported",
            Self::Unreadable => "unreadable",
            Self::Ready => "ready",
            Self::DeferredTail => "deferred_tail",
            Self::BudgetExhausted => "budget_exhausted",
        }
        .to_sql(a)
    }
}
impl ToSql for Label {
    fn to_sql(&self, a: Assign) -> rusqlite::Result<()> {
        (**self).to_sql(a)
    }
}
impl ToSql for Digest {
    fn to_sql(&self, a: Assign) -> rusqlite::Result<()> {
        self.0.to_sql(a)
    }
}
impl FromSql for FileCoverage {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "unsupported" => Ok(Self::Unsupported),
            "unreadable" => Ok(Self::Unreadable),
            "ready" => Ok(Self::Ready),
            "deferred_tail" => Ok(Self::DeferredTail),
            "budget_exhausted" => Ok(Self::BudgetExhausted),
            other => Err(FromSqlError::Other(
                format!("unknown file status {other}").into(),
            )),
        }
    }
}

/// What tells a file that changed from one that did not, without reading it.
#[derive(PartialEq)]
struct Look {
    dev: u64,
    inode: u64,
    size: u64,
    /// Modification and status-change times, so a rewrite that restores the
    /// size and modification time still reads as changed. Rule:
    /// docs/formats.md `ctime_invalidation`.
    stamp: String,
}

impl Look {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            inode: meta.ino(),
            size: meta.len(),
            stamp: format!(
                "{}:{}:{}:{}",
                meta.mtime(),
                meta.mtime_nsec(),
                meta.ctime(),
                meta.ctime_nsec()
            ),
        }
    }
}

/// What one scan at the start of a refresh loads of each `files` row, without
/// `state_json`, so that an unchanged file needs no query of its own.
pub(super) struct FileMeta {
    pub(super) id: i64,
    pub(super) source: String,
    pub(super) parser: i64,
    look: Look,
    status: FileCoverage,
    reason: Option<String>,
}

impl FileMeta {
    pub(super) fn load_all(db: &Connection) -> Result<std::collections::HashMap<String, Self>> {
        let mut stmt = db.prepare(
            "SELECT path,id,source,parser,dev,inode,size,stamp,status,reason FROM files",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                Self {
                    id: r.get(1)?,
                    source: r.get(2)?,
                    parser: r.get(3)?,
                    look: Look {
                        dev: r.get(4)?,
                        inode: r.get(5)?,
                        size: r.get(6)?,
                        stamp: r.get(7)?,
                    },
                    status: r.get(8)?,
                    reason: r.get(9)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn modified_secs(&self) -> i64 {
        self.look
            .stamp
            .split_once(':')
            .and_then(|(s, _)| s.parse().ok())
            .unwrap_or(0)
    }

    /// The coverage of a file these rows still describe, or None when it must
    /// be read.
    fn unchanged(
        &self,
        kind: RootKind,
        path: &Path,
        discovered: Option<&fs::Metadata>,
    ) -> Option<FileCoverage> {
        // Another agent parses the same bytes differently, so neither the
        // cached rows nor an append to them can be reused. Only a refresh that
        // ran out of budget leaves an unchanged file's records unread. Most
        // files a refresh visits are unchanged, so a stat decides before opening.
        if self.source != kind.name()
            || self.parser != kind.version()
            || self.status == FileCoverage::BudgetExhausted
        {
            return None;
        }
        let fetched;
        let meta = match discovered {
            Some(meta) => meta,
            None => {
                fetched = source::metadata(path).ok()?;
                &fetched
            }
        };
        (self.look == Look::of(meta)).then_some(self.status)
    }

    /// Whether reading goes on where it ended: `source` is the file that was
    /// read, or that one grown behind what was read of it, whose outermost
    /// records are `ends`. Pi changes the first one of an older log in place
    /// before it appends. Nothing appends to a compressed file. Rule:
    /// docs/formats.md `record_comparison`.
    fn goes_on(&self, source: &Source, ends: &[Place]) -> bool {
        let look = Look::of(&source.meta);
        self.look == look
            || !source.compressed
                && (self.look.dev, self.look.inode) == (look.dev, look.inode)
                && self.look.size < look.size
                && ends.iter().all(|end| {
                    let mut bytes = vec![0; end.length.min(MAX_RECORD as u64) as usize];
                    source
                        .file
                        .read_exact_at(&mut bytes, end.offset.expect("log offset"))
                        .is_ok()
                        && sha256(&bytes) == end.digest
                })
    }
}

/// Where reading stands in a file: only complete records advance it.
#[derive(Default)]
struct Cursor {
    offset: u64,
    line: u64,
    errors: u64,
}

/// What one transaction read from a file.
struct Batch {
    /// Where `files` keeps that reading stands, with the errors that are the
    /// file's and not its transcript's.
    cursor: Cursor,
    coverage: FileCoverage,
    /// `files.state_json`.
    state: String,
    /// How many records it wrote.
    records: usize,
}

pub(super) struct IndexedFile {
    pub(super) changed: bool,
    pub(super) records: usize,
    pub(super) coverage: FileCoverage,
    /// Why the file could not be read.
    pub(super) reason: Option<String>,
}

impl IndexedFile {
    fn unchanged(coverage: FileCoverage) -> Self {
        Self {
            changed: false,
            records: 0,
            coverage,
            reason: None,
        }
    }
}

impl Store {
    /// Brings the rows of a listed file up to date, or returns `None`, having
    /// written nothing, when it is no longer there.
    pub(super) fn index_file(
        &mut self,
        kind: RootKind,
        path: &Path,
        discovered: Option<&fs::Metadata>,
        cached: Option<&FileMeta>,
        deadline: Option<Instant>,
    ) -> Result<Option<IndexedFile>> {
        if let Some((adapter, db)) = kind.database() {
            return self.index_database(adapter, db, path, cached, deadline);
        }
        if let Some(coverage) = cached.and_then(|o| o.unchanged(kind, path, discovered)) {
            return Ok(Some(IndexedFile::unchanged(coverage)));
        }
        let source = match source::open(path) {
            Ok(Some(source)) => source,
            Ok(None) => return Ok(None),
            Err(e) => {
                return Ok(Some(IndexedFile {
                    reason: Some(e.to_string()),
                    ..IndexedFile::unchanged(FileCoverage::Ready)
                }));
            }
        };
        let tx = self.db.transaction()?;
        let (file_id, old) = file_row(&tx, kind, path, cached)?;
        let batch = match kind {
            RootKind::Agent(adapter) => {
                index_log(&tx, file_id, adapter, path, old, &source, deadline)?
            }
            RootKind::Shell => Some(index_typed(&tx, file_id, old, &source, deadline)?),
        };
        let Some(batch) = batch else {
            return Ok(Some(IndexedFile::unchanged(FileCoverage::BudgetExhausted)));
        };
        let (look, cursor) = (Look::of(&source.meta), &batch.cursor);
        tx.prepare_cached("UPDATE files SET dev=?,inode=?,size=?,stamp=?,parser=?,bytes_indexed=?,records_indexed=?,parse_errors=?,status=?,state_json=? WHERE id=?")?
            .execute(params![look.dev, look.inode, look.size, look.stamp, kind.version(), cursor.offset, cursor.line, cursor.errors, batch.coverage, batch.state, file_id])?;
        tx.prepare_cached("UPDATE index_identity SET written=written+? WHERE id=1")?
            .execute([batch.records as i64])?;
        tx.commit()?;
        Ok(Some(IndexedFile {
            changed: true,
            records: batch.records,
            coverage: batch.coverage,
            reason: None,
        }))
    }
}

fn file_row<'a>(
    tx: &Transaction,
    kind: RootKind,
    path: &Path,
    cached: Option<&'a FileMeta>,
) -> Result<(i64, Option<&'a FileMeta>)> {
    let old = cached.filter(|old| old.source == kind.name());
    // Another agent's log now has this path.
    if let (Some(other), None) = (cached, old) {
        delete_file(tx, other.id)?;
        settle(tx, None)?;
    }
    let file_id = match old {
        Some(old) => old.id,
        // What was read fills the row in below.
        None => {
            tx.prepare_cached("INSERT INTO files(path,source,dev,inode,size,stamp,parser,status) VALUES (?,?,0,0,0,'',0,'budget_exhausted')")?
                    .execute([&path.to_string_lossy(), kind.name()])?;
            tx.last_insert_rowid()
        }
    };
    Ok((file_id, old))
}

/// A record as its row describes it, by number, length and digest.
type Stored = (u64, u64, [u8; 8]);

/// What the index holds of a log it has read.
struct Known {
    transcript_id: i64,
    session_id: String,
    started_at: Option<String>,
    cursor: Cursor,
    /// What the parser remembered at the cursor.
    state: String,
}

/// Where reading of a known log starts.
struct Start<'s> {
    /// At its cursor, with what the parser remembered there, or at the first
    /// record.
    resumes: bool,
    /// The stored records from there on.
    stored: Vec<Stored>,
    reader: Box<dyn BufRead + 's>,
}

impl Known {
    fn read(tx: &Transaction, file_id: i64) -> Result<Self> {
        Ok(tx
            .prepare_cached("SELECT t.id,t.session_id,t.started_at,f.bytes_indexed,f.records_indexed,t.parse_errors,f.state_json FROM files f JOIN transcripts t ON t.file_id=f.id WHERE f.id=?")?
            .query_row([file_id], |r| {
                Ok(Self {
                    transcript_id: r.get(0)?,
                    session_id: r.get(1)?,
                    started_at: r.get(2)?,
                    cursor: Cursor {
                        offset: r.get(3)?,
                        line: r.get(4)?,
                        errors: r.get(5)?,
                    },
                    state: r.get(6)?,
                })
            })?)
    }

    /// Finds where to start in `source`, or `None` when time runs out first.
    /// A log that is not the one last read, or that one grown, is compared by
    /// digests alone, because the parser's memory after its last record is
    /// stored; only a difference sends the parser over all of it again. Rule:
    /// docs/formats.md `record_comparison`.
    fn start<'s>(
        &self,
        tx: &Transaction,
        old: &FileMeta,
        version: i64,
        source: &'s Source,
        deadline: Option<Instant>,
    ) -> Result<Option<Start<'s>>> {
        let from_first = |stored| -> Result<_> {
            Ok(Some(Start {
                resumes: false,
                stored,
                reader: source.records_from(0)?,
            }))
        };
        if old.parser != version {
            delete_from(tx, self.transcript_id, 0)?;
            return from_first(Vec::new());
        }
        let ends: Vec<Place> = tx
            .prepare_cached("SELECT byte_off,byte_len,digest FROM records WHERE transcript_id=? AND line_no IN (1,?)")?
            .query_map(params![self.transcript_id, self.cursor.line], |r| {
                Ok(Place {
                    offset: r.get(0)?,
                    length: r.get(1)?,
                    digest: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if old.goes_on(source, &ends) {
            return Ok(Some(Start {
                resumes: true,
                stored: stored_from(tx, self.transcript_id, self.cursor.line + 1)?,
                reader: source.records_from(self.cursor.offset)?,
            }));
        }
        let stored = stored_from(tx, self.transcript_id, 0)?;
        // An earlier comparison ran out of time and left records behind the
        // cursor, which the memory stored there does not know.
        if stored.len() as u64 > self.cursor.line {
            return from_first(stored);
        }
        let mut reader = source.records_from(0)?;
        let mut buffer = Vec::new();
        for record in &stored {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(None);
            }
            match read_record(&mut *reader, &mut buffer) {
                Ok((length, true)) if (record.1, record.2) == (length, sha256(&buffer)) => {}
                _ => return from_first(stored),
            }
        }
        Ok(Some(Start {
            resumes: true,
            stored: Vec::new(),
            reader,
        }))
    }
}

fn stored_from(tx: &Transaction, id: i64, line: u64) -> Result<Vec<Stored>> {
    Ok(tx
        .prepare_cached(
            "SELECT line_no,byte_len,digest FROM records
             WHERE transcript_id=? AND line_no>=? ORDER BY line_no",
        )?
        .query_map(params![id, line], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// A transcript being read.
struct Reading<'t> {
    tx: &'t Transaction<'t>,
    transcript_id: i64,
    transcript: Transcript,
    /// The stored records that the next ones are compared with.
    stored: std::vec::IntoIter<Stored>,
    /// How many records were written, the first one's line, and the ID of the
    /// first event.
    records: usize,
    first_line: Option<u64>,
    first_event: Option<i64>,
}

impl<'t> Reading<'t> {
    fn new(
        tx: &'t Transaction<'t>,
        transcript_id: i64,
        transcript: Transcript,
        stored: Vec<Stored>,
    ) -> Self {
        Self {
            tx,
            transcript_id,
            transcript,
            stored: stored.into_iter(),
            records: 0,
            first_line: None,
            first_event: None,
        }
    }

    /// Takes in the next record and returns whether it parsed. The parser sees
    /// also a record whose rows stay, for what it remembers.
    fn record(&mut self, line: u64, bytes: Option<&[u8]>, place: Place) -> Result<bool> {
        let adapter = self.transcript.adapter;
        let parsed = bytes.and_then(|bytes| (adapter.record)(bytes).ok());
        let (time, items) = parsed
            .as_ref()
            .map_or_else(Default::default, |v| self.transcript.parse(v));
        if let Some(stored) = self.stored.next() {
            if stored == (line, place.length, place.digest) {
                return Ok(parsed.is_some());
            }
            delete_from(self.tx, self.transcript_id, line.min(stored.0))?;
            self.stored = Vec::new().into_iter();
        }
        let event = Record::insert(self.tx, self.transcript_id, line, time, place)?.insert_items(
            adapter,
            self.transcript.state.model.as_ref(),
            items,
        )?;
        self.records += 1;
        self.first_line.get_or_insert(line);
        self.first_event = self.first_event.or(event);
        Ok(parsed.is_some())
    }

    /// Writes what the transcript's records have established, and derives
    /// what its new rows and a changed identity touch.
    fn finish(&self, known: Option<(&str, &Option<String>)>, errors: u64) -> Result<()> {
        let (tx, id, state) = (self.tx, self.transcript_id, &self.transcript.state);
        // Its rows derive from its identity and its start.
        let renamed = known.is_some_and(|(session, start)| {
            session != &*state.session_id || *start != state.first_ts
        });
        if renamed {
            mark(tx, id, 0)?;
        }
        let (min, max) = state.times.unzip();
        tx.prepare_cached("UPDATE transcripts SET session_id=?,parent_session_id=?,session_kind=?,cwd=coalesce(?,CASE WHEN ? THEN cwd END),started_at=?,min_ts=?,max_ts=?,parse_errors=? WHERE id=?")?
            .execute(params![state.session_id, state.parent_id, name(state.session_kind), Some(&state.cwd).filter(|cwd| !cwd.is_empty()), self.transcript.adapter.directories.is_some(), state.first_ts, min.map(stored_time), max.map(stored_time), errors, id])?;
        if renamed {
            mark(tx, id, 0)?;
        } else if let Some(line) = self.first_line {
            mark(tx, id, line as i64)?;
        }
        settle(tx, self.first_event)?;
        // This transaction's rows count once, with the values `settle` gave them.
        if let Some(first) = self.first_event {
            add_counts(tx, 1, "e.id>=?", [first])?;
        }
        Ok(())
    }
}

/// Reads a log on from where its rows end, or compares it from its first
/// record, keeps the rows of the records that are still the stored ones, and
/// replaces the rest from the first difference on. Returns `None`, having
/// written nothing, when time ran out in a comparison of digests, which begins
/// again next time. Rule: docs/formats.md `record_comparison`.
fn index_log(
    tx: &Transaction,
    file_id: i64,
    adapter: &'static Adapter,
    path: &Path,
    old: Option<&FileMeta>,
    source: &Source,
    deadline: Option<Instant>,
) -> Result<Option<Batch>> {
    let mut known = None;
    let mut transcript = Transcript::new(
        adapter,
        State {
            session_id: Label::new(
                &(adapter.session)(path)
                    .unwrap_or_default()
                    .to_string_lossy(),
            ),
            ..State::default()
        },
    );
    let mut cursor = Cursor::default();
    let mut stored = Vec::new();
    let (transcript_id, mut reader) = if let Some(old) = old {
        let mut log = Known::read(tx, file_id)?;
        let version = RootKind::Agent(adapter).version();
        let Some(start) = log.start(tx, old, version, source, deadline)? else {
            return Ok(None);
        };
        if start.resumes {
            transcript = Transcript::resume(adapter, &log.state)?;
            cursor = std::mem::take(&mut log.cursor);
        }
        stored = start.stored;
        (known.insert(log).transcript_id, start.reader)
    } else {
        tx.prepare_cached("INSERT INTO transcripts(file_id,path,agent,session_id,session_kind) VALUES (?,?,?,'','unknown')")?
            .execute(params![file_id, path.to_string_lossy(), adapter.name])?;
        (tx.last_insert_rowid(), source.records_from(0)?)
    };
    let mut reading = Reading::new(tx, transcript_id, transcript, stored);
    let end = read_lines(
        &mut *reader,
        source.compressed,
        &mut cursor,
        deadline,
        |line, bytes, place| reading.record(line, bytes, place),
    )?;
    let compared = reading.stored.len() == 0;
    if !compared && end.coverage == FileCoverage::BudgetExhausted {
        // No row has changed, and the part that was read need not state yet
        // what the transcript's row says.
        tx.prepare_cached("UPDATE transcripts SET parse_errors=? WHERE id=?")?
            .execute(params![cursor.errors, transcript_id])?;
    } else {
        if !compared {
            delete_from(tx, transcript_id, cursor.line + 1)?;
        }
        reading.finish(
            known
                .as_ref()
                .map(|k| (k.session_id.as_str(), &k.started_at)),
            cursor.errors,
        )?;
    }
    Ok(Some(Batch {
        cursor: Cursor {
            errors: end.undecodable.into(),
            ..cursor
        },
        coverage: end.coverage,
        state: reading.transcript.save()?,
        records: reading.records,
    }))
}

/// Reads a shell log on from where its rows end, or anew when it did not just
/// grow. Its row keeps the place of its last line, as `records` does for an
/// agent's log.
fn index_typed(
    tx: &Transaction,
    file_id: i64,
    old: Option<&FileMeta>,
    source: &Source,
    deadline: Option<Instant>,
) -> Result<Batch> {
    let mut cursor = Cursor::default();
    let mut last: Option<Place> = None;
    if let Some(old) = old {
        let (known, state): (Cursor, String) = tx.query_row(
            "SELECT bytes_indexed,records_indexed,parse_errors,state_json FROM files WHERE id=?",
            [file_id],
            |r| {
                let cursor = Cursor {
                    offset: r.get(0)?,
                    line: r.get(1)?,
                    errors: r.get(2)?,
                };
                Ok((cursor, r.get(3)?))
            },
        )?;
        let place: Option<Place> = serde_json::from_str(&state)?;
        if old.parser == RootKind::Shell.version() && old.goes_on(source, place.as_slice()) {
            (cursor, last) = (known, place);
        } else {
            tx.execute("DELETE FROM typed_rows WHERE file_id=?", [file_id])?;
        }
    }
    let first = cursor.line;
    let mut reader = source.records_from(cursor.offset)?;
    let end = read_lines(
        &mut *reader,
        source.compressed,
        &mut cursor,
        deadline,
        |line, bytes, place| {
            last = Some(place);
            let Some(c) = bytes.and_then(adapters::typed::parse) else {
                return Ok(false);
            };
            tx.prepare_cached("INSERT INTO typed_rows(file_id,line_no,day,command,subcommand,exit_code,dir) VALUES (?,?,?,?,?,?,?)")?
                .execute(params![file_id, line, c.day, c.command, c.subcommand, c.exit_code, c.dir])?;
            Ok(true)
        },
    )?;
    Ok(Batch {
        records: (cursor.line - first) as usize,
        cursor,
        coverage: end.coverage,
        state: serde_json::to_string(&last)?,
    })
}

/// How reading a file ended.
struct End {
    coverage: FileCoverage,
    /// Whether the rest of a compressed file could not be decoded. Rule:
    /// docs/formats.md `invalid_zstd`.
    undecodable: bool,
}

/// Reads complete lines from `cursor` until the end or the deadline, advancing
/// it past each once `record` has taken in its number, its bytes and its place
/// and returned whether it parsed. A line over [`MAX_RECORD`] comes without its
/// bytes.
fn read_lines(
    reader: &mut dyn BufRead,
    compressed: bool,
    cursor: &mut Cursor,
    deadline: Option<Instant>,
    mut record: impl FnMut(u64, Option<&[u8]>, Place) -> Result<bool>,
) -> Result<End> {
    let end = |coverage| End {
        coverage,
        undecodable: false,
    };
    let mut buffer = Vec::new();
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(end(FileCoverage::BudgetExhausted));
        }
        let (length, complete) = match read_record(reader, &mut buffer) {
            Ok(read) => read,
            // zstd reports undecodable content as an error without an OS
            // code; records decoded before it stay indexed.
            Err(e) if compressed && e.raw_os_error().is_none() => {
                return Ok(End {
                    coverage: FileCoverage::Ready,
                    undecodable: true,
                });
            }
            Err(e) => return Err(e.into()),
        };
        if !complete {
            return Ok(end(if length > 0 {
                FileCoverage::DeferredTail
            } else {
                FileCoverage::Ready
            }));
        }
        let place = Place {
            offset: Some(cursor.offset),
            length,
            digest: sha256(&buffer),
        };
        let bytes = (length <= MAX_RECORD as u64).then_some(&buffer[..]);
        if !record(cursor.line + 1, bytes, place)? {
            cursor.errors += 1;
        }
        cursor.line += 1;
        cursor.offset += length;
    }
}

/// Reads the next line into `buffer`, up to [`MAX_RECORD`] bytes of it, and
/// returns its length and whether it ended.
fn read_record(reader: &mut dyn BufRead, buffer: &mut Vec<u8>) -> io::Result<(u64, bool)> {
    buffer.clear();
    let mut length = 0;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((length, false));
        }
        let count = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |n| n + 1);
        let complete = available[count - 1] == b'\n';
        let room = MAX_RECORD - buffer.len();
        buffer.extend_from_slice(&available[..count.min(room)]);
        length += count as u64;
        reader.consume(count);
        if complete {
            return Ok((length, true));
        }
    }
}
