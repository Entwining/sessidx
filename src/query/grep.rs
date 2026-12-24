use super::{
    Filters, IN_FLIGHT_LOOKUP, Role,
    page::{Coverage, Cut, Hit, RECORDS, record, record_columns},
    ranges::{CachedSource, Packed, Shared, display_range, read_verified_into},
    resume::{Continuation, Reach},
    search::{EXCERPT_BYTES, match_window},
    session_transcripts, with_deadline,
};
use crate::{model::name, output::Room, store::MAX_RECORD};
use anyhow::{Context, Result};
use regex::Regex;
use rusqlite::{Connection, params_from_iter, types::Value};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

/// Rows scanned serially before switching to bounded parallel chunks, so early
/// hits (`--limit 1`, narrow matches) stop on the first rows with zero
/// prefetching.
const SERIAL_PREFIX_ROWS: usize = 64;

const GREP_WORKERS: usize = 4;

/// How long a scan that ran out of time may count what it left.
const COUNT_BUDGET: Duration = Duration::from_millis(250);

/// Upper bound on rows and logical source bytes loaded into one parallel chunk,
/// keeping SQLite reads bounded and cursor progress moving under the deadline.
/// The byte limit is checked before adding the next row, so a chunk stays
/// within `CHUNK_BYTES` unless one record alone exceeds it, in which case that
/// record runs alone in its own chunk.
const CHUNK_ROWS: usize = 256;
const CHUNK_BYTES: u64 = 2 * 1024 * 1024;

/// The file of a selected transcript, and the last line to read of it.
#[derive(Clone)]
struct SelectedFile {
    transcript_id: i64,
    path: String,
    agent: String,
    dev: u64,
    inode: u64,
    pack: Option<Packed>,
    last: i64,
    compressed: Option<bool>,
}

impl SelectedFile {
    fn is_compressed(&mut self) -> bool {
        let compressed = self
            .compressed
            .unwrap_or_else(|| !self.shared() && !Path::new(&self.path).exists());
        *self.compressed.insert(compressed)
    }

    /// Whether its records are read from a source it shares with other
    /// sessions, on the one thread that has it open.
    fn shared(&self) -> bool {
        self.pack.is_some()
            || crate::adapters::named(&self.agent)
                .is_some_and(|a| matches!(a.find, crate::adapters::Find::Database(_)))
    }
}

struct RangeRow {
    line: i64,
    byte_off: Option<u64>,
    text: Option<Result<Vec<u8>>>,
    byte_len: u64,
    digest: [u8; 8],
}

impl RangeRow {
    fn load(&mut self, file: &SelectedFile, shared: &mut Shared) {
        self.text = Some(match (file.pack, self.byte_off) {
            (Some(pack), Some(offset)) => {
                shared.read_packed(pack, offset, self.byte_len, self.digest)
            }
            (None, Some(_)) => return,
            (_, None) => shared.read(
                &file.agent,
                &file.path,
                self.line,
                self.byte_len,
                self.digest,
            ),
        });
    }

    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            line: row.get(0)?,
            byte_off: row.get(1)?,
            text: None,
            byte_len: row.get(2)?,
            digest: row.get(3)?,
        })
    }
}

/// A transcript and the first line in it that is still to be read, or
/// `i64::MAX` once it was read to its end.
type Place = (i64, i64);

struct WorkChunk {
    file: SelectedFile,
    rows: Vec<RangeRow>,
    file_done: bool,
    source: Option<CachedSource>,
}

struct RowOutcome {
    line: i64,
    /// How many bytes were read, or why the range is unavailable.
    bytes: Result<u64>,
    hit: Option<Excerpt>,
}

/// What a hit shows of its record's redacted JSON text.
struct Excerpt {
    text: String,
    cut: Vec<Cut>,
    /// Whether the match stands in the redacted text.
    located: bool,
}

struct ChunkOutcome {
    transcript_id: i64,
    file_done: bool,
    rows: Vec<RowOutcome>,
    stopped_early: bool,
    error: Option<anyhow::Error>,
    source: Option<CachedSource>,
}

struct ScanState {
    shared: Shared,
    next: Place,
    hits: Vec<Hit>,
    coverage: Coverage,
    used: usize,
    limit: usize,
    room: Room,
    /// `--limit` or the page ended the scan, and not the time.
    full: bool,
}

/// Matches `pattern` against the source ranges of the selected records from
/// `from` on, each transcript in line order, until `limit` hits or `budget`.
/// Scans an initial prefix serially so early hits stop with minimal work,
/// then scans bounded chunks in parallel while committing coverage and cursors
/// in exact order. Rule: docs/formats.md `grep_traversal`.
pub fn scan(
    db: &mut Connection,
    pattern: &str,
    filters: &Filters,
    limit: usize,
    from: Option<&Continuation>,
    room: Room,
    budget: Duration,
) -> Result<(Vec<Hit>, Coverage)> {
    let deadline = Instant::now() + budget;
    let session = match &filters.session {
        Some(selector) => {
            let selected = session_transcripts(db, selector)?;
            Some(from.map_or(selected, Continuation::session))
        }
        None => None,
    };
    let reach = Reach::new(db, from)?;
    let mut state = ScanState {
        shared: Shared::new(db, deadline)?,
        next: match (from, &session) {
            (Some(from), _) => from.at,
            (None, Some(session)) => (session[0], 0),
            (None, None) => (0, 0),
        },
        hits: Vec::new(),
        coverage: Coverage::default(),
        used: 0,
        limit,
        room,
        full: false,
    };
    let stopped = with_deadline(db, deadline, |db| -> Result<bool> {
        let pattern = Regex::new(pattern).context("invalid grep regex")?;
        let mut files = selected_files(db, filters, session.as_deref(), state.next.0, &reach)?;
        let (records, record_args) = record_sql(filters);
        let mut stmt = db.prepare(&format!(
            "SELECT e.line_no,e.byte_off,e.byte_len,e.digest FROM records e
             WHERE e.transcript_id=? AND e.line_no>=? AND e.line_no<=? AND e.byte_len<={MAX_RECORD}
              AND {records} AND NOT {IN_FLIGHT_LOOKUP}
             ORDER BY e.line_no"
        ))?;
        // Only matches need display metadata. Both statements share the
        // caller's snapshot. Rule: docs/formats.md `grep_traversal`.
        let mut display = db.prepare(&format!(
            "SELECT {} FROM {RECORDS} WHERE r.transcript_id=? AND r.line_no=?",
            record_columns()
        ))?;
        scan_files(
            &mut stmt,
            &mut display,
            &mut files,
            &record_args,
            &pattern,
            deadline,
            &mut state,
        )
    })?
    .unwrap_or(true);
    if stopped {
        state.coverage.incomplete = true;
        if !state.full {
            state.coverage.out_of_time = true;
            let stop = Instant::now() + COUNT_BUDGET;
            state.coverage.records_left = with_deadline(db, stop, |db| {
                records_left(db, filters, session.as_deref(), state.next, &reach)
            })?;
        }
        state.coverage.continuation = Some(reach.go_on(session.as_deref(), state.next));
    }
    Ok((state.hits, state.coverage))
}

/// How many records of the selected transcripts stand from `next` on, among
/// them those that a time or a role leaves out. Rule: docs/formats.md
/// `grep_records_left`.
fn records_left(
    db: &Connection,
    filters: &Filters,
    session: Option<&[i64]>,
    next: Place,
    reach: &Reach,
) -> Result<usize> {
    // OpenCode 2 numbers records from 0, the other agents from 1.
    let mut count = db.prepare(
        "SELECT (SELECT max(line_no) FROM records WHERE transcript_id=?1 AND line_no<=?3)
           -(SELECT min(line_no) FROM records WHERE transcript_id=?1 AND line_no>=?2)+1",
    )?;
    let place = |id: i64| match session {
        Some(session) => session.iter().position(|t| *t == id).map(|n| n as i64),
        None => Some(id),
    };
    let mut left = 0;
    for file in selected_files(db, filters, session, next.0, reach)? {
        if place(file.transcript_id) < place(next.0) {
            continue;
        }
        let first = if file.transcript_id == next.0 {
            next.1
        } else {
            0
        };
        let records: Option<i64> =
            count.query_row([file.transcript_id, first, file.last], |row| row.get(0))?;
        left += usize::try_from(records.unwrap_or(0)).unwrap_or(0);
    }
    Ok(left)
}

fn scan_files(
    stmt: &mut rusqlite::Statement<'_>,
    display: &mut rusqlite::Statement<'_>,
    files: &mut [SelectedFile],
    record_args: &[Value],
    pattern: &Regex,
    deadline: Instant,
    state: &mut ScanState,
) -> Result<bool> {
    let mut file_idx = 0;
    let mut read_pos = state.next;
    let mut serial_left = SERIAL_PREFIX_ROWS;
    let mut source: Option<CachedSource> = None;
    let mut buf = Vec::new();

    'serial: while file_idx < files.len() {
        let file = &files[file_idx];
        let mut rows = file.ranges(stmt, read_pos, record_args)?;
        loop {
            if Instant::now() >= deadline {
                return Ok(true);
            }
            let Some(row) = rows.next()? else {
                state.next = (file.transcript_id, i64::MAX);
                read_pos = state.next;
                file_idx += 1;
                break;
            };
            serial_left -= 1;
            let mut row = RangeRow::read(row)?;
            row.load(file, &mut state.shared);
            read_pos = (file.transcript_id, row.line + 1);
            let outcome = eval_row(file, row, pattern, &mut source, &mut buf)?;
            if commit_row(file.transcript_id, outcome, state, display)? {
                return Ok(true);
            }
            if serial_left == 0 {
                break 'serial;
            }
        }
    }

    if file_idx >= files.len() {
        return Ok(false);
    }

    // Carry any open compressed decoder into the chunked parallel phase so a
    // `.jsonl.zst` file never restarts decompression from byte 0.
    let mut compressed_sources: HashMap<i64, CachedSource> = HashMap::new();
    if let Some(cached) = source
        && files[file_idx].is_compressed()
    {
        compressed_sources.insert(files[file_idx].transcript_id, cached);
    }

    while file_idx < files.len() {
        if Instant::now() >= deadline {
            return Ok(true);
        }
        let mut batch = load_chunk_batch(
            stmt,
            files,
            &mut file_idx,
            &mut read_pos,
            record_args,
            &mut compressed_sources,
            deadline,
        )?;
        if batch.is_empty() {
            return Ok(true);
        }
        for chunk in &mut batch {
            if !chunk.file.shared() {
                continue;
            }
            for row in &mut chunk.rows {
                if Instant::now() >= deadline {
                    return Ok(true);
                }
                row.load(&chunk.file, &mut state.shared);
            }
        }
        let outcomes = run_chunk_batch(batch, pattern, deadline)?;
        for outcome in outcomes {
            if let Some(src) = outcome.source
                && !outcome.file_done
            {
                compressed_sources.insert(outcome.transcript_id, src);
            }
            for row in outcome.rows {
                if commit_row(outcome.transcript_id, row, state, display)? {
                    return Ok(true);
                }
            }
            if let Some(err) = outcome.error {
                return Err(err);
            }
            if outcome.stopped_early {
                return Ok(true);
            }
            if outcome.file_done {
                state.next = (outcome.transcript_id, i64::MAX);
            }
        }
    }
    Ok(false)
}

/// Whether `batch` already holds a chunk of `transcript_id`. A compressed file
/// gets one chunk per batch, because its decoder only reads forward.
fn decoder_busy(batch: &[WorkChunk], transcript_id: i64) -> bool {
    batch.iter().any(|c| c.file.transcript_id == transcript_id)
}

/// Pulls up to [`GREP_WORKERS`] bounded chunks from the ordered file stream.
/// A compressed file contributes at most one chunk per batch so its forward
/// zstd decoder stays sequential; plain files can contribute multiple bounded
/// chunks when one large transcript spans several MiB.
fn load_chunk_batch(
    stmt: &mut rusqlite::Statement<'_>,
    files: &mut [SelectedFile],
    file_idx: &mut usize,
    read_pos: &mut Place,
    record_args: &[Value],
    compressed_sources: &mut HashMap<i64, CachedSource>,
    deadline: Instant,
) -> Result<Vec<WorkChunk>> {
    let mut batch = Vec::with_capacity(GREP_WORKERS);
    while *file_idx < files.len() {
        if Instant::now() >= deadline {
            break;
        }
        let file = &mut files[*file_idx];
        let compressed = file.is_compressed();
        if batch.len() >= GREP_WORKERS || (compressed && decoder_busy(&batch, file.transcript_id)) {
            break;
        }
        let mut rows = file.ranges(stmt, *read_pos, record_args)?;
        let mut chunk_rows = Vec::new();
        let mut chunk_bytes = 0u64;
        let mut more_in_file = false;
        while let Some(row) = rows.next()? {
            if chunk_rows.len() >= CHUNK_ROWS {
                more_in_file = true;
                break;
            }
            let item = RangeRow::read(row)?;
            if !chunk_rows.is_empty() && chunk_bytes.saturating_add(item.byte_len) > CHUNK_BYTES {
                more_in_file = true;
                break;
            }
            chunk_bytes = chunk_bytes.saturating_add(item.byte_len);
            *read_pos = (file.transcript_id, item.line + 1);
            chunk_rows.push(item);
        }
        let file_done = !more_in_file;
        if file_done {
            *read_pos = (file.transcript_id, i64::MAX);
            *file_idx += 1;
        }
        let source = if compressed {
            compressed_sources.remove(&file.transcript_id)
        } else {
            None
        };
        batch.push(WorkChunk {
            file: file.clone(),
            rows: chunk_rows,
            file_done,
            source,
        });
    }
    Ok(batch)
}

fn run_chunk_batch(
    batch: Vec<WorkChunk>,
    pattern: &Regex,
    deadline: Instant,
) -> Result<Vec<ChunkOutcome>> {
    if batch.len() == 1 {
        let chunk = batch.into_iter().next().expect("batch has one chunk");
        return Ok(vec![scan_chunk(chunk, pattern, deadline)]);
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = batch
            .into_iter()
            .map(|chunk| scope.spawn(move || scan_chunk(chunk, pattern, deadline)))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .map_err(|_| anyhow::anyhow!("grep worker panicked"))
            })
            .collect()
    })
}

fn scan_chunk(chunk: WorkChunk, pattern: &Regex, deadline: Instant) -> ChunkOutcome {
    let mut source = chunk.source;
    let mut buf = Vec::new();
    let mut rows = Vec::with_capacity(chunk.rows.len());
    let mut stopped_early = false;
    let mut error = None;
    for row in chunk.rows {
        if Instant::now() >= deadline {
            stopped_early = true;
            break;
        }
        match eval_row(&chunk.file, row, pattern, &mut source, &mut buf) {
            Ok(outcome) => rows.push(outcome),
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    ChunkOutcome {
        transcript_id: chunk.file.transcript_id,
        file_done: chunk.file_done,
        rows,
        stopped_early,
        error,
        source: if chunk.file.compressed == Some(true) {
            source
        } else {
            None
        },
    }
}

/// Evaluates one indexed range against its verified source file and `pattern`.
/// Shared by both serial and chunked paths so verification and `display_range`
/// error propagation are identical. A record that did not parse is no hit.
/// Rule: docs/formats.md `record_rows`.
fn eval_row(
    file: &SelectedFile,
    row: RangeRow,
    pattern: &Regex,
    source: &mut Option<CachedSource>,
    buf: &mut Vec<u8>,
) -> Result<RowOutcome> {
    let read = if file.shared() {
        match row.text {
            Some(Ok(text)) => {
                *buf = text;
                Ok(buf.as_slice())
            }
            Some(Err(e)) => Err(e),
            None => Err(anyhow::anyhow!("the record was not read")),
        }
    } else {
        read_verified_into(
            &file.path,
            (file.dev, file.inode),
            row.digest,
            row.byte_off.context("a log's record has no offset")?,
            row.byte_len,
            source,
            buf,
        )
        .map(|()| buf.as_slice())
    };
    let hit = if let Ok(bytes) = read
        && matches_bytes(pattern, bytes)
    {
        display_range(&file.agent, bytes)
            .with_context(|| format!("cannot print {}:{}", file.path, row.line))?
            .map(|record| excerpt(record.to_string(), pattern))
    } else {
        None
    };
    Ok(RowOutcome {
        line: row.line,
        bytes: read.map(|bytes| bytes.len() as u64),
        hit,
    })
}

/// Commits one evaluated row into `state`, returning `true` when the page is
/// full or `limit` has been reached.
fn commit_row(
    transcript_id: i64,
    outcome: RowOutcome,
    state: &mut ScanState,
    display: &mut rusqlite::Statement<'_>,
) -> Result<bool> {
    let RowOutcome { line, bytes, hit } = outcome;
    if let Some(excerpt) = hit {
        let mut item = display.query_row([transcript_id, line], record)?;
        item.text = excerpt.text;
        item.cut = excerpt.cut;
        item.match_located = excerpt.located;
        let size = state.room.len(&item);
        if !state.hits.is_empty() && state.used + size > state.room.bytes {
            state.full = true;
            return Ok(true);
        }
        state.used += size;
        state.hits.push(item);
    }
    state.next = (transcript_id, line + 1);
    state.coverage.records += 1;
    match bytes {
        Ok(bytes) => state.coverage.bytes += bytes,
        Err(e) => state.coverage.unavailable(&e),
    }
    state.full = state.hits.len() >= state.limit;
    Ok(state.full)
}

fn matches_bytes(pattern: &Regex, bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(text) => pattern.is_match(text),
        Err(_) => pattern.is_match(&String::from_utf8_lossy(bytes)),
    }
}

/// Returns the redacted record text `display`, whole when it fits
/// [`EXCERPT_BYTES`], and otherwise the window around the first match of
/// `pattern` in it, or its prefix when redaction or re-serialization left no
/// match there. Rule: docs/formats.md `grep_excerpt`.
fn excerpt(display: String, pattern: &Regex) -> Excerpt {
    let mut cut = Vec::new();
    let found = pattern.find(&display).map(|m| m.range());
    let located = found.is_some();
    let text = if display.len() <= EXCERPT_BYTES {
        display
    } else {
        let window = found.map_or(0..display.floor_char_boundary(EXCERPT_BYTES), |m| {
            match_window(&display, m)
        });
        cut = vec![Cut {
            field: "/text".to_owned(),
            bytes: display.len(),
            offset: window.start,
            kept: window.len(),
        }];
        display[window].to_owned()
    };
    Excerpt { text, cut, located }
}

impl SelectedFile {
    /// The ranges to read of this file, all or from the place reading stands
    /// at in it.
    fn ranges<'s>(
        &self,
        stmt: &'s mut rusqlite::Statement<'_>,
        read_pos: Place,
        record_args: &[Value],
    ) -> Result<rusqlite::Rows<'s>> {
        let first = if self.transcript_id == read_pos.0 {
            read_pos.1
        } else {
            0
        };
        let range = [self.transcript_id, first, self.last].map(Value::Integer);
        Ok(stmt.query(params_from_iter(
            range.into_iter().chain(record_args.iter().cloned()),
        ))?)
    }
}

/// The filters on records `e` themselves: time, and role, where a record has
/// that of each of its events and is the assistant's when it states a request.
/// Rule: docs/formats.md `record_role`.
fn record_sql(filters: &Filters) -> (String, Vec<Value>) {
    let mut conditions = vec!["1=1".to_owned()];
    let mut args = Vec::new();
    for (op, time) in [(">=", filters.since), ("<", filters.until)] {
        if let Some(time) = time {
            conditions.push(format!("e.ts_ms{op}?"));
            args.push(Value::Integer(time.as_millisecond()));
        }
    }
    if let Some(role) = filters.role {
        let on_line = "x.transcript_id=e.transcript_id AND x.line_no=e.line_no";
        let mut has = format!("EXISTS(SELECT 1 FROM event_rows x WHERE {on_line} AND x.role=?)");
        if role == Role::Assistant {
            has = format!("({has} OR EXISTS(SELECT 1 FROM request_rows x WHERE {on_line}))");
        }
        conditions.push(has);
        args.push(Value::Text(name(role)));
    }
    (conditions.join(" AND "), args)
}

/// The transcripts `filters` selects, in the order of `session` or, without
/// one, by ID from `first` on, with their indexed device and inode so each
/// range verifies source identity without a per-row lookup.
fn selected_files(
    db: &Connection,
    filters: &Filters,
    session: Option<&[i64]>,
    first: i64,
    reach: &Reach,
) -> Result<Vec<SelectedFile>> {
    let (sessions, mut args) = filters.session_sql(db)?;
    let mut conditions = vec![sessions];
    match session {
        Some(session) => {
            conditions.push(format!("s.id IN ({})", vec!["?"; session.len()].join(",")));
            args.extend(session.iter().map(|id| Value::Integer(*id)));
        }
        None => {
            conditions.push("s.id>=?".into());
            args.push(Value::Integer(first));
        }
    }
    // A transcript outside the window holds no record the time filter keeps.
    if let Some(since) = filters.since() {
        conditions.push("s.max_ts>=?".into());
        args.push(Value::Text(since));
    }
    if let Some(until) = filters.until() {
        conditions.push("s.min_ts<?".into());
        args.push(Value::Text(until));
    }
    let mut files = db
        .prepare(&format!(
            "SELECT s.id,s.path,s.agent,f.dev,f.inode,m.pack_id,m.byte_off FROM transcripts s JOIN files f ON f.id=s.file_id LEFT JOIN pack_members m ON m.path=s.path AND m.pack_id=f.pack_id WHERE {} ORDER BY s.id",
            conditions.join(" AND ")
        ))?
        .query_map(params_from_iter(args), |r| {
            let transcript_id = r.get(0)?;
            Ok(SelectedFile {
                transcript_id,
                path: r.get(1)?,
                agent: r.get(2)?,
                dev: r.get(3)?,
                inode: r.get(4)?,
                pack: r.get::<_, Option<i64>>(5)?.zip(r.get(6)?),
                last: reach.of(transcript_id),
                compressed: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(session) = session {
        files.sort_by_key(|file| session.iter().position(|id| *id == file.transcript_id));
    }
    Ok(files)
}
