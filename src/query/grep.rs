use super::{
    Filters, IN_FLIGHT_LOOKUP,
    page::{Body, COLUMNS, Coverage, Cut, Hit, Incomplete, PAGE_BYTES, Position, hit, line_len},
    ranges::{CachedSource, display_range, read_verified_into},
    search::{EXCERPT_BYTES, match_window},
    with_deadline,
};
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

/// Upper bound on rows and logical source bytes loaded into one parallel chunk,
/// keeping SQLite reads bounded and cursor progress moving under the deadline.
/// The byte limit is checked before adding the next row, so a chunk stays
/// within `CHUNK_BYTES` unless one record alone exceeds it, in which case that
/// record runs alone in its own chunk.
const CHUNK_ROWS: usize = 256;
const CHUNK_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
struct SelectedFile {
    file_id: i64,
    path: String,
    dev: u64,
    inode: u64,
    compressed: Option<bool>,
}

impl SelectedFile {
    fn is_compressed(&mut self) -> bool {
        *self
            .compressed
            .get_or_insert_with(|| !Path::new(&self.path).exists())
    }
}

struct RangeRow {
    position: Position,
    event_id: i64,
    byte_off: u64,
    byte_len: u64,
    raw_hash: [u8; 32],
}

impl RangeRow {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            position: (row.get(0)?, row.get(1)?, row.get(2)?),
            event_id: row.get(3)?,
            byte_off: row.get(4)?,
            byte_len: row.get(5)?,
            raw_hash: row.get(6)?,
        })
    }
}

struct WorkChunk {
    file: SelectedFile,
    rows: Vec<RangeRow>,
    file_done: bool,
    source: Option<CachedSource>,
}

enum RowOutcome {
    Hit {
        event_id: i64,
        body: Body,
        cut: Vec<Cut>,
        bytes: u64,
    },
    Miss {
        position: Position,
        bytes: u64,
    },
    Unavailable {
        position: Position,
    },
}

struct ChunkOutcome {
    file_id: i64,
    file_done: bool,
    rows: Vec<RowOutcome>,
    stopped_early: bool,
    error: Option<anyhow::Error>,
    source: Option<CachedSource>,
}

struct ScanState {
    cursor: Position,
    hits: Vec<Hit>,
    coverage: Coverage,
    used: usize,
    limit: usize,
}

/// Matches `pattern` against the source ranges of the selected sessions'
/// events after `after`, in file ID and line order, until `limit` hits or
/// `budget`. Scans an initial prefix serially so early hits stop with minimal
/// work, then scans bounded chunks in parallel while committing coverage and
/// cursors in exact order. Rule: docs/formats.md `grep_traversal`.
pub fn scan(
    db: &mut Connection,
    pattern: &str,
    filters: &Filters,
    limit: usize,
    after: Option<Position>,
    budget: Duration,
) -> Result<(Vec<Hit>, Coverage)> {
    anyhow::ensure!(
        filters.narrowed(),
        "grep requires a narrowing filter: add --since, --until, --cwd, --session, or --agent"
    );
    let deadline = Instant::now() + budget;
    let mut state = ScanState {
        cursor: after.unwrap_or((0, 0, 0)),
        hits: Vec::new(),
        coverage: Coverage::default(),
        used: 0,
        limit,
    };
    let stopped = with_deadline(db, deadline, |db| {
        let pattern = Regex::new(pattern).context("invalid grep regex")?;
        let mut files = selected_files(db, filters, state.cursor.0)?;
        let (events, event_args) = filters.event_sql();
        // Rule: docs/formats.md `line_role_record`.
        let mut stmt = db.prepare(&format!(
            "SELECT e.file_id,e.line_no,e.ordinal,e.id,e.byte_off,e.byte_len,e.raw_hash FROM event_rows e
             WHERE e.file_id=? AND (e.line_no,e.ordinal)>(?,?) AND e.line_role_first=1 AND {events}
              AND NOT {IN_FLIGHT_LOOKUP}
             ORDER BY e.line_no,e.ordinal"
        ))?;
        // Only matches need display metadata. Both statements share the
        // caller's snapshot. Rule: docs/formats.md `grep_traversal`.
        let mut display = db.prepare(&format!(
            "SELECT {COLUMNS} FROM event_rows e JOIN sessions s ON s.file_id=e.file_id WHERE e.id=?"
        ))?;
        scan_files(
            &mut stmt,
            &mut display,
            &mut files,
            &event_args,
            &pattern,
            deadline,
            &mut state,
        )
    })?
    .unwrap_or(Some(Incomplete::Deadline));
    if let Some(reason) = stopped {
        state.coverage.incomplete.insert(reason);
        state.coverage.continuation = Some(state.cursor);
    }
    Ok((state.hits, state.coverage))
}

fn scan_files(
    stmt: &mut rusqlite::Statement<'_>,
    display: &mut rusqlite::Statement<'_>,
    files: &mut [SelectedFile],
    event_args: &[Value],
    pattern: &Regex,
    deadline: Instant,
    state: &mut ScanState,
) -> Result<Option<Incomplete>> {
    let mut file_idx = 0;
    let mut read_pos = state.cursor;
    let mut serial_left = SERIAL_PREFIX_ROWS;
    let mut source: Option<CachedSource> = None;
    let mut buf = Vec::new();

    'serial: while file_idx < files.len() {
        let file = &files[file_idx];
        let (line, ordinal) = if file.file_id == read_pos.0 {
            (read_pos.1, read_pos.2)
        } else {
            (0, 0)
        };
        let mut rows = stmt.query(params_from_iter(
            [file.file_id, line, ordinal]
                .map(Value::Integer)
                .into_iter()
                .chain(event_args.iter().cloned()),
        ))?;
        loop {
            if Instant::now() >= deadline {
                return Ok(Some(Incomplete::Deadline));
            }
            let Some(row) = rows.next()? else {
                state.cursor = (file.file_id, i64::MAX, i64::MAX);
                read_pos = state.cursor;
                file_idx += 1;
                break;
            };
            serial_left -= 1;
            let row = RangeRow::read(row)?;
            read_pos = row.position;
            let outcome = eval_row(file, row, pattern, &mut source, &mut buf)?;
            if let Some(reason) = commit_row(outcome, state, display)? {
                return Ok(Some(reason));
            }
            if serial_left == 0 {
                break 'serial;
            }
        }
    }

    if file_idx >= files.len() {
        return Ok(None);
    }

    // Carry any open compressed decoder into the chunked parallel phase so a
    // `.jsonl.zst` file never restarts decompression from byte 0.
    let mut compressed_sources: HashMap<i64, CachedSource> = HashMap::new();
    if let Some(cached) = source
        && files[file_idx].is_compressed()
    {
        compressed_sources.insert(files[file_idx].file_id, cached);
    }

    while file_idx < files.len() {
        if Instant::now() >= deadline {
            return Ok(Some(Incomplete::Deadline));
        }
        let batch = load_chunk_batch(
            stmt,
            files,
            &mut file_idx,
            &mut read_pos,
            event_args,
            &mut compressed_sources,
            deadline,
        )?;
        if batch.is_empty() {
            return Ok(Some(Incomplete::Deadline));
        }
        let outcomes = run_chunk_batch(batch, pattern, deadline)?;
        for outcome in outcomes {
            if let Some(src) = outcome.source
                && !outcome.file_done
            {
                compressed_sources.insert(outcome.file_id, src);
            }
            for row in outcome.rows {
                if let Some(reason) = commit_row(row, state, display)? {
                    return Ok(Some(reason));
                }
            }
            if let Some(err) = outcome.error {
                return Err(err);
            }
            if outcome.stopped_early {
                return Ok(Some(Incomplete::Deadline));
            }
            if outcome.file_done {
                state.cursor = (outcome.file_id, i64::MAX, i64::MAX);
            }
        }
    }
    Ok(None)
}

/// Whether `batch` already holds a chunk of `file_id`. A compressed file gets
/// one chunk per batch, because its decoder only reads forward.
fn decoder_busy(batch: &[WorkChunk], file_id: i64) -> bool {
    batch.iter().any(|c| c.file.file_id == file_id)
}

/// Pulls up to [`GREP_WORKERS`] bounded chunks from the ordered file stream.
/// A compressed file contributes at most one chunk per batch so its forward
/// zstd decoder stays sequential; plain files can contribute multiple bounded
/// chunks when one large transcript spans several MiB.
fn load_chunk_batch(
    stmt: &mut rusqlite::Statement<'_>,
    files: &mut [SelectedFile],
    file_idx: &mut usize,
    read_pos: &mut Position,
    event_args: &[Value],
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
        if batch.len() >= GREP_WORKERS || (compressed && decoder_busy(&batch, file.file_id)) {
            break;
        }
        let (line, ordinal) = if file.file_id == read_pos.0 {
            (read_pos.1, read_pos.2)
        } else {
            (0, 0)
        };
        let mut rows = stmt.query(params_from_iter(
            [file.file_id, line, ordinal]
                .map(Value::Integer)
                .into_iter()
                .chain(event_args.iter().cloned()),
        ))?;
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
            *read_pos = item.position;
            chunk_rows.push(item);
        }
        let file_done = !more_in_file;
        if file_done {
            *read_pos = (file.file_id, i64::MAX, i64::MAX);
            *file_idx += 1;
        }
        let source = if compressed {
            compressed_sources.remove(&file.file_id)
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
        file_id: chunk.file.file_id,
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
/// error propagation are identical.
fn eval_row(
    file: &SelectedFile,
    row: RangeRow,
    pattern: &Regex,
    source: &mut Option<CachedSource>,
    buf: &mut Vec<u8>,
) -> Result<RowOutcome> {
    let position = row.position;
    match read_verified_into(
        &file.path,
        (file.dev, file.inode),
        &row.raw_hash,
        row.byte_off,
        row.byte_len,
        source,
        buf,
    ) {
        Ok(()) => {
            let bytes = buf.len() as u64;
            if matches_bytes(pattern, buf) {
                let (body, cut) = excerpt(display_range(buf)?.to_string(), pattern);
                Ok(RowOutcome::Hit {
                    event_id: row.event_id,
                    body,
                    cut,
                    bytes,
                })
            } else {
                Ok(RowOutcome::Miss { position, bytes })
            }
        }
        Err(_) => Ok(RowOutcome::Unavailable { position }),
    }
}

fn commit_row(
    outcome: RowOutcome,
    state: &mut ScanState,
    display: &mut rusqlite::Statement<'_>,
) -> Result<Option<Incomplete>> {
    Ok(match outcome {
        RowOutcome::Hit {
            event_id,
            body,
            cut,
            bytes,
        } => {
            if state.hits.len() >= state.limit {
                return Ok(Some(Incomplete::Limit));
            }
            let mut item = display.query_row([event_id], hit)?;
            item.body = body;
            item.cut = cut;
            let size = line_len(&item, "hit");
            if !state.hits.is_empty() && state.used + size > PAGE_BYTES {
                return Ok(Some(Incomplete::PageSize));
            }
            state.cursor = item.position;
            state.coverage.records += 1;
            state.coverage.bytes += bytes;
            state.used += size;
            state.hits.push(item);
            (state.hits.len() == state.limit).then_some(Incomplete::Limit)
        }
        RowOutcome::Miss { position, bytes } => {
            state.cursor = position;
            state.coverage.records += 1;
            state.coverage.bytes += bytes;
            None
        }
        RowOutcome::Unavailable { position } => {
            state.cursor = position;
            state.coverage.records += 1;
            state.coverage.unavailable_ranges += 1;
            state.coverage.incomplete.insert(Incomplete::Unavailable);
            None
        }
    })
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
fn excerpt(display: String, pattern: &Regex) -> (Body, Vec<Cut>) {
    let mut cut = Vec::new();
    let found = pattern.find(&display).map(|m| m.range());
    let match_located = found.is_some();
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
    (
        Body::Excerpt {
            text,
            match_located,
        },
        cut,
    )
}

/// The transcripts `filters` selects, from `first` on, in file ID order,
/// with their indexed device and inode so each range verifies source identity
/// without a per-row lookup.
fn selected_files(db: &Connection, filters: &Filters, first: i64) -> Result<Vec<SelectedFile>> {
    let (sessions, mut args) = filters.session_sql(db)?;
    let mut conditions = vec![sessions, "s.file_id>=?".to_owned()];
    args.push(Value::Integer(first));
    // A transcript outside the window holds no event the time filter keeps.
    if let Some(since) = filters.since() {
        conditions.push("s.max_ts>=?".into());
        args.push(Value::Text(since));
    }
    if let Some(until) = filters.until() {
        conditions.push("s.min_ts<?".into());
        args.push(Value::Text(until));
    }
    Ok(db
        .prepare(&format!(
            "SELECT s.file_id,s.path,f.dev,f.inode FROM sessions s JOIN files f ON f.id=s.file_id WHERE {} ORDER BY s.file_id",
            conditions.join(" AND ")
        ))?
        .query_map(params_from_iter(args), |r| {
            Ok(SelectedFile {
                file_id: r.get(0)?,
                path: r.get(1)?,
                dev: r.get(2)?,
                inode: r.get(3)?,
                compressed: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
