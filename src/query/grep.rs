mod plan;
mod pool;
mod read;
#[cfg(test)]
mod tests;

use super::{
    Filters, IN_FLIGHT_LOOKUP, Role,
    page::{Coverage, Cut, Hit, RECORDS, record, record_columns},
    ranges::{CachedSource, Checks, Log, Packed, Shared},
    resume::{Continuation, Reach},
    search::{EXCERPT_BYTES, match_window},
    session_transcripts, with_deadline,
};
use crate::{model::name, output::Room, store::MAX_RECORD};
use anyhow::{Context, Result};
use plan::Planner;
use pool::Pool;
use read::{
    Bytes, Done, Excerpt, Job, JobKey, Key, Part, Passed, Piece, Row, Search, Slot, Source, Step,
    Turn,
};
use regex::Regex;
use rusqlite::{Connection, params_from_iter, types::Value};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Records read and ends of transcripts reached one after another before the
/// threads start, so that an early hit (`--limit 1`, a common word) reads
/// nothing behind it. A file in a pack ends them, since its frame is decoded in
/// any case.
const SERIAL_ROWS: usize = 64;

const THREADS: usize = 4;
/// Jobs sent ahead, so that no thread waits for the statement that reads the
/// next records of the index.
const JOBS: usize = 2 * THREADS;
/// How many frames of a pack are decoded at once, each of which takes its
/// decoded and its compressed size. `docs/decisions.md` has the figures.
const FRAMES: usize = 2;

/// How long a scan that ran out of time may count what it left.
const COUNT_BUDGET: Duration = Duration::from_millis(250);

/// The file of a selected transcript, and the last line to read of it.
struct SelectedFile {
    transcript_id: i64,
    path: String,
    agent: String,
    dev: u64,
    inode: u64,
    pack: Option<Packed>,
    /// How many bytes the pack holds of it.
    length: u64,
    last: i64,
}

impl SelectedFile {
    /// Whether its records are read from a source it shares with other
    /// sessions, on the one thread that has it open.
    fn shared(&self) -> bool {
        self.pack.is_some()
            || crate::adapters::named(&self.agent)
                .is_some_and(|a| matches!(a.find, crate::adapters::Find::Database(_)))
    }

    /// Whether its jobs follow one another, because it decodes only from its
    /// start.
    fn compressed(&self) -> bool {
        !self.shared() && !Path::new(&self.path).exists()
    }

    fn load(&self, row: &Row, shared: &mut Shared) -> Result<Vec<u8>> {
        match (self.pack, row.offset) {
            (Some(pack), Some(offset)) => shared.read_packed(pack, offset, row.length, row.digest),
            _ => shared.read(&self.agent, &self.path, row.line, row.length, row.digest),
        }
    }

    fn log<'a>(&'a self, source: &'a mut Option<CachedSource>) -> Log<'a> {
        Log {
            path: &self.path,
            expected: (self.dev, self.inode),
            source,
        }
    }
}

impl Row {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            line: row.get(0)?,
            offset: row.get(1)?,
            length: row.get(2)?,
            digest: row.get(3)?,
        })
    }
}

/// A transcript and the first line in it that is still to be read, or
/// `i64::MAX` once it was read to its end.
type Place = (i64, i64);

struct ScanState {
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
/// Threads read and match ahead; what they found counts, for the page, its
/// coverage and its cursor alike, only once all before it does. Rule:
/// docs/formats.md `grep_traversal`.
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
    let mut shared = Shared::new(db, deadline)?;
    let mut state = ScanState {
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
        let search = Search {
            pattern: Regex::new(pattern).context("invalid grep regex")?,
            deadline,
            limit,
            room: room.bytes,
            over: AtomicBool::new(false),
        };
        let files = selected_files(db, filters, session.as_deref(), state.next.0, &reach)?;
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
        let line = match files.first() {
            Some(file) if file.transcript_id == state.next.0 => state.next.1,
            _ => 0,
        };
        let files = files.into_iter().map(Arc::new).collect();
        let mut plan = Planner::new(&mut stmt, &record_args, &mut shared, files, line, deadline);
        if let Some(stopped) = scan_start(&mut plan, &mut display, &search, &mut state)? {
            return Ok(stopped);
        }
        plan.first = state.coverage.records == 0;
        thread::scope(|scope| {
            let search = &search;
            let mut threads = Pool::start(scope, THREADS, |job: Job| job.run(search));
            let stopped = scan_rest(&mut plan, &mut threads, &mut display, &mut state);
            search.over.store(true, Ordering::Relaxed);
            stopped
        })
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

/// Reads the first records on this thread. Returns whether the scan stopped
/// before its end, or `None` when it goes on.
fn scan_start(
    plan: &mut Planner<'_, '_>,
    display: &mut rusqlite::Statement<'_>,
    search: &Search,
    state: &mut ScanState,
) -> Result<Option<bool>> {
    let mut left = SERIAL_ROWS;
    let mut buf = Vec::new();
    while let Some(file) = plan.files.get(plan.at.0).cloned() {
        if file.pack.is_some() {
            return Ok(None);
        }
        let range = [file.transcript_id, plan.line, file.last].map(Value::Integer);
        let args = range.into_iter().chain(plan.args.iter().cloned());
        let mut rows = plan.rows.query(params_from_iter(args))?;
        loop {
            if Instant::now() >= search.deadline {
                return Ok(Some(true));
            }
            if left == 0 {
                return Ok(None);
            }
            left -= 1;
            let Some(row) = rows.next()? else {
                break;
            };
            let row = Row::read(row)?;
            plan.line = row.line + 1;
            let mut log = file.log(&mut plan.source);
            let mut bytes = if file.shared() {
                let text = file.load(&row, plan.shared);
                Bytes::Held {
                    texts: vec![text].into_iter(),
                    buf: &mut buf,
                }
            } else {
                Bytes::Log {
                    log: &mut log,
                    checks: Checks::Each,
                    buf: &mut buf,
                }
            };
            let piece = Piece {
                key: plan.at,
                file: file.clone(),
                rows: vec![row],
                last: false,
                cut: false,
                first: true,
            };
            let part = Turn::new(search).read(&piece, &mut bytes);
            if state.commit(file.transcript_id, part, display)? {
                return Ok(Some(true));
            }
        }
        state.next = (file.transcript_id, i64::MAX);
        drop(rows);
        plan.leave_file();
    }
    Ok(Some(false))
}

/// What was read but not yet what is before it.
#[derive(Default)]
struct Ready {
    parts: BTreeMap<Key, Part>,
    /// How many hits the parts before `counted` have.
    hits: usize,
    counted: Key,
}

impl Ready {
    fn insert(&mut self, key: Key, part: Part) {
        if key < self.counted {
            self.hits += part.hits();
        }
        self.parts.insert(key, part);
    }

    fn take(&mut self, key: Key) -> Option<Part> {
        let part = self.parts.remove(&key)?;
        if key < self.counted {
            self.hits -= part.hits();
        }
        Some(part)
    }

    /// How many hits a file has in the parts up to `key`.
    fn hits_in_file(&self, key: Key) -> usize {
        let parts = self.parts.range((key.0, 0)..=key);
        parts.map(|(_, part)| part.hits()).sum()
    }

    /// Counts the hits up to `key`, which only goes on.
    fn count_to(&mut self, key: Key) {
        let passed = self.parts.range(self.counted..key);
        self.hits += passed.map(|(_, part)| part.hits()).sum::<usize>();
        self.counted = key;
    }
}

/// Reads the rest on `threads`. Returns whether the scan stopped before its
/// end.
fn scan_rest(
    plan: &mut Planner<'_, '_>,
    threads: &mut Pool<JobKey, Job, Done>,
    display: &mut rusqlite::Statement<'_>,
    state: &mut ScanState,
) -> Result<bool> {
    let mut ready = Ready::default();
    let mut head = plan.at;
    // Only one until the first frame was read, whose hits often fill the page.
    // Rule: docs/formats.md `packed_frames`.
    let mut slots = vec![None];
    let mut later = FRAMES - 1;
    // The part of a log that was read last, and the log.
    let mut read = None;
    loop {
        while let Some(part) = ready.take(head) {
            let last = part.last;
            if state.commit(plan.files[head.0].transcript_id, part, display)? {
                return Ok(true);
            }
            head = if last {
                state.next = (plan.files[head.0].transcript_id, i64::MAX);
                (head.0 + 1, 0)
            } else {
                (head.0, head.1 + 1)
            };
        }
        if head.0 == plan.files.len() {
            return Ok(false);
        }
        if let Some((key, source)) = read.take()
            && !state.filled_by(ready.hits_in_file(key))
            && let Some(job) = plan.go_on(key.0, source)?
        {
            threads.send(job.key, job)?;
        }
        // What was read can end the page, so it comes before each step ahead.
        // Rule: docs/formats.md `grep_index_steps`.
        let done = match threads.ended()? {
            Some(done) => done,
            None if threads.running < JOBS
                && read_ahead(plan, threads, &mut slots, &mut ready, state)? =>
            {
                continue;
            }
            None if threads.running == 0 => return Ok(true),
            None => threads.wait()?,
        };
        state.coverage.decoded_frames += done.decodes;
        if let Some(slot) = done.slot {
            slots.push(slot);
            slots.extend((0..std::mem::take(&mut later)).map(|_| None));
        }
        for (key, part) in done.parts {
            ready.insert(key, part);
        }
        read = done.log;
    }
}

/// Takes one step ahead: in the index, unless a job is planned, and then sends
/// the job if there is one and room for its frame. Returns whether to go on.
fn read_ahead(
    plan: &mut Planner<'_, '_>,
    threads: &mut Pool<JobKey, Job, Done>,
    slots: &mut Vec<Slot>,
    ready: &mut Ready,
    state: &ScanState,
) -> Result<bool> {
    if plan.planned.is_none() {
        if state.filled_by(ready.hits) {
            return Ok(false);
        }
        let went = plan.step(ready)?;
        ready.count_to(plan.at);
        if plan.planned.is_none() {
            return Ok(went);
        }
    }
    let room = |job: &mut Job| !matches!(job.source, Source::Frame(_)) || !slots.is_empty();
    let Some(mut job) = plan.planned.take_if(room) else {
        return Ok(false);
    };
    if let Source::Frame(frame) = &mut job.source {
        frame.slot = slots.pop().flatten();
    }
    threads.send(job.key, job)?;
    Ok(true)
}

impl ScanState {
    /// Whether the hits that wait for their turn end the page before anything
    /// that would be read next. Rule: docs/formats.md `grep_waiting`.
    fn filled_by(&self, waiting: usize) -> bool {
        self.hits.len() + waiting >= self.limit
    }

    /// Takes what was found in a part whose predecessors were all taken.
    /// Returns whether the scan ends here: the page is full, or the part was
    /// not read to its end.
    fn commit(
        &mut self,
        transcript_id: i64,
        part: Part,
        display: &mut rusqlite::Statement<'_>,
    ) -> Result<bool> {
        for step in part.steps {
            match step {
                Step::Passed(Passed {
                    next,
                    records,
                    bytes,
                    unavailable,
                }) => {
                    self.next = (transcript_id, next);
                    self.coverage.records += records;
                    self.coverage.bytes += bytes;
                    if let Some((count, reason)) = unavailable {
                        self.coverage.unavailable(count, &reason);
                    }
                }
                Step::Hit {
                    line,
                    bytes,
                    excerpt,
                } => {
                    let mut item = display.query_row([transcript_id, line], record)?;
                    item.text = excerpt.text;
                    item.cut = excerpt.cut;
                    item.match_located = excerpt.located;
                    let size = self.room.len(&item);
                    if !self.hits.is_empty() && self.used + size > self.room.bytes {
                        self.full = true;
                        return Ok(true);
                    }
                    self.used += size;
                    self.hits.push(item);
                    self.next = (transcript_id, line + 1);
                    self.coverage.records += 1;
                    self.coverage.bytes += bytes;
                    self.full = self.hits.len() >= self.limit;
                    if self.full {
                        return Ok(true);
                    }
                }
            }
        }
        match part.error {
            Some(error) => Err(error),
            None => Ok(!part.whole),
        }
    }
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
            match_window(&display, m, EXCERPT_BYTES)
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
            "SELECT s.id,s.path,s.agent,f.dev,f.inode,m.pack_id,m.byte_off,coalesce(m.byte_len,0) FROM transcripts s JOIN files f ON f.id=s.file_id LEFT JOIN pack_members m ON m.path=s.path AND m.pack_id=f.pack_id WHERE {} ORDER BY s.id",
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
                length: r.get(7)?,
                last: reach.of(transcript_id),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(session) = session {
        files.sort_by_key(|file| session.iter().position(|id| *id == file.transcript_id));
    }
    Ok(files)
}
