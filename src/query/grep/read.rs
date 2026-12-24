//! What the threads of a scan do: read records, check them, and match them.

use super::{super::ranges::Packed, SelectedFile, excerpt, matches_bytes};
use crate::{
    archive::Reader,
    output::clean,
    query::{
        page::Cut,
        ranges::{
            CachedSource, Checks, KnownPack, Log, Opened, Unreadable, display_range, held, intact,
        },
    },
};
use anyhow::{Context, Result};
use regex::Regex;
use std::{
    mem,
    ops::Range,
    panic::resume_unwind,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

/// How many threads check and match the records of one decoded frame.
const FRAME_THREADS: usize = 2;

/// What every thread of a scan knows.
pub(super) struct Search {
    pub pattern: Regex,
    pub deadline: Instant,
    pub limit: usize,
    /// How many bytes the page has for its hits.
    pub room: usize,
    /// The page is made, and no job matters any more.
    pub over: AtomicBool,
}

impl Search {
    fn over(&self) -> bool {
        self.over.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }
}

/// Where the index says that a record lies.
pub(super) struct Row {
    pub line: i64,
    pub offset: Option<u64>,
    pub length: u64,
    pub digest: [u8; 8],
}

/// The bytes of rows that the main thread read, one after another. An error
/// keeps its type until the page takes it. Rule: docs/formats.md `source_read`.
pub(super) type Texts = std::vec::IntoIter<Result<Vec<u8>>>;

/// The place of a part in the order of the scan: its file among the selected
/// ones, and its number in that file.
pub(super) type Key = (usize, usize);

/// Consecutive records of one file.
pub(super) struct Piece {
    pub key: Key,
    pub file: Arc<SelectedFile>,
    pub rows: Vec<Row>,
    /// The file has none behind them.
    pub last: bool,
    /// The time ran out before all of its rows were read from the index.
    pub cut: bool,
    /// Its first record is read however late it is, so that a page gets on once
    /// the index named one. Rule: docs/formats.md `grep_progress`.
    pub first: bool,
}

/// A record that goes on in other frames than the one it begins in. The job of
/// each puts in what lies there, and the last to do so reads the record, so that
/// no frame is decoded for it apart. Rule: docs/formats.md `packed_frames`.
pub(super) struct Split {
    /// Its one row.
    pub piece: Piece,
    /// Where it lies in the decoded pack.
    range: Range<u64>,
    joined: Mutex<Joined>,
}

struct Joined {
    bytes: Vec<u8>,
    /// How many frames are missing.
    left: usize,
    error: Option<anyhow::Error>,
}

impl Split {
    pub fn new(piece: Piece, range: Range<u64>, frames: usize) -> Self {
        let joined = Mutex::new(Joined {
            bytes: vec![0; (range.end - range.start) as usize],
            left: frames,
            error: None,
        });
        Self {
            piece,
            range,
            joined,
        }
    }

    /// Puts in what the frame that `pack` holds, and that starts at `start`,
    /// has of the record, and reads the record unless a frame is missing.
    fn read(
        &self,
        path: &Path,
        pack: &Result<Reader, String>,
        start: u64,
        search: &Search,
    ) -> Option<(Key, Part)> {
        let whole = {
            let mut joined = self.joined.lock().unwrap_or_else(PoisonError::into_inner);
            match held(path, pack, self.range.clone()) {
                Ok(bytes) => {
                    let from = start.saturating_sub(self.range.start) as usize;
                    joined.bytes[from..from + bytes.len()].copy_from_slice(bytes);
                }
                Err(e) => {
                    joined.error.get_or_insert(e);
                }
            }
            joined.left -= 1;
            if joined.left > 0 {
                return None;
            }
            match joined.error.take() {
                Some(e) => Err(e),
                None => Ok(mem::take(&mut joined.bytes)),
            }
        };
        let digest = self.piece.rows[0].digest;
        let whole = whole.and_then(|bytes| intact(path, &bytes, digest).map(|()| bytes));
        let mut bytes = Bytes::Held {
            texts: vec![whole].into_iter(),
            buf: &mut Vec::new(),
        };
        let part = Turn::new(search).read(&self.piece, &mut bytes);
        Some((self.piece.key, part))
    }
}

/// A pack to read a frame of, and a reader, which may be of another one.
pub(super) struct Frame {
    pub pack: i64,
    pub known: KnownPack,
    /// Where the frame starts in the decoded pack.
    pub start: u64,
    pub splits: Vec<Arc<Split>>,
    pub slot: Slot,
}

/// Room for one decoded frame, which goes from job to job.
pub(super) type Slot = Option<Opened>;

pub(super) enum Source {
    Log(Option<CachedSource>),
    Frame(Frame),
    Held(Texts),
}

/// Pieces in the order of the scan that one thread reads from one source.
pub(super) struct Job {
    pub key: JobKey,
    pub pieces: Vec<Piece>,
    pub source: Source,
}

/// The first part that a job reads, and its frame, since a record can be the
/// first of several frames.
pub(super) type JobKey = (Key, usize);

pub(super) struct Done {
    pub parts: Vec<(Key, Part)>,
    pub slot: Option<Slot>,
    /// The part of a log that was gone through whole, also when its records
    /// could not be read, and the log if it is open.
    pub log: Option<(Key, Option<CachedSource>)>,
    pub decodes: usize,
}

/// What became of a piece.
pub(super) struct Part {
    pub steps: Vec<Step>,
    /// Why the record after the last step cannot be printed.
    pub error: Option<anyhow::Error>,
    /// Every row was read.
    pub whole: bool,
    pub last: bool,
}

pub(super) enum Step {
    Passed(Passed),
    Hit {
        line: i64,
        bytes: u64,
        excerpt: Excerpt,
    },
}

/// Records without a match, one after another.
pub(super) struct Passed {
    /// The line behind the last of them.
    pub next: i64,
    pub records: usize,
    pub bytes: u64,
    /// How many of them could not be read, and why the first could not.
    pub unavailable: Option<(usize, anyhow::Error)>,
}

/// What a hit shows of its record's redacted JSON text.
pub(super) struct Excerpt {
    pub text: String,
    pub cut: Vec<Cut>,
    /// Whether the match stands in the redacted text.
    pub located: bool,
}

impl Part {
    pub fn new(piece: &Piece) -> Self {
        Self {
            steps: Vec::new(),
            error: None,
            whole: !piece.cut,
            last: piece.last,
        }
    }

    pub fn hits(&self) -> usize {
        let hit = |step: &&Step| matches!(step, Step::Hit { .. });
        self.steps.iter().filter(hit).count()
    }

    fn pass(&mut self, line: i64, read: Result<u64>) {
        // An error that names its source is not lost behind one that does not.
        let names = |e: &anyhow::Error| e.is::<Unreadable>();
        let named = read.as_ref().err().is_some_and(names);
        let goes_on = match self.steps.last() {
            Some(Step::Passed(run)) => {
                !named || run.unavailable.as_ref().is_none_or(|(_, e)| names(e))
            }
            _ => false,
        };
        if !goes_on {
            self.steps.push(Step::Passed(Passed {
                next: 0,
                records: 0,
                bytes: 0,
                unavailable: None,
            }));
        }
        let Some(Step::Passed(run)) = self.steps.last_mut() else {
            return;
        };
        run.next = line + 1;
        run.records += 1;
        match (read, &mut run.unavailable) {
            (Ok(bytes), _) => run.bytes += bytes,
            (Err(_), Some((count, _))) => *count += 1,
            (Err(e), none) => *none = Some((1, e)),
        }
    }
}

/// Where the bytes of a row come from.
pub(super) enum Bytes<'a, 'b> {
    Log {
        log: &'a mut Log<'b>,
        checks: Checks,
        buf: &'a mut Vec<u8>,
    },
    Pack {
        path: &'a Path,
        reader: &'a Result<Reader, String>,
        start: u64,
    },
    Held {
        texts: Texts,
        buf: &'a mut Vec<u8>,
    },
}

impl Bytes<'_, '_> {
    fn read<'r>(&'r mut self, row: &Row) -> Result<&'r [u8]> {
        let offset = row.offset.context("a log's record has no offset");
        match self {
            Self::Log { log, checks, buf } => {
                if *checks == Checks::Each {
                    log.check()?;
                }
                log.read(offset?, row.length, row.digest, buf)?;
                Ok(buf)
            }
            Self::Pack {
                path,
                reader,
                start,
            } => {
                let at = *start + offset?;
                let bytes = held(path, reader, at..at + row.length)?;
                intact(path, bytes, row.digest)?;
                Ok(bytes)
            }
            Self::Held { texts, buf } => {
                **buf = texts.next().context("the record was not read")??;
                Ok(buf)
            }
        }
    }
}

/// One pass over the pieces of a job.
pub(super) struct Turn<'a> {
    search: &'a Search,
    first: bool,
    hits: usize,
    /// What the texts of these hits take of the page, in either format, at
    /// least.
    bytes: usize,
}

impl<'a> Turn<'a> {
    pub fn new(search: &'a Search) -> Self {
        Self {
            search,
            first: false,
            hits: 0,
            bytes: 0,
        }
    }

    /// Whether to leave the rows that are left. As many hits as a page may
    /// have, or hits that do not fit on it, end it before it comes to a later
    /// record of the job, and they are all that waits in memory for an earlier
    /// job. A page takes its first hit whatever its size.
    fn over(&mut self) -> bool {
        self.hits >= self.search.limit
            || self.hits > 1 && self.bytes > self.search.room
            || !std::mem::take(&mut self.first) && self.search.over()
    }

    pub fn read(&mut self, piece: &Piece, bytes: &mut Bytes) -> Part {
        let mut part = Part::new(piece);
        self.first = piece.first;
        for row in &piece.rows {
            if self.over() {
                part.whole = false;
                break;
            }
            let read = bytes.read(row);
            match self.hit(&piece.file, row.line, &read) {
                Ok(None) => part.pass(row.line, read.map(|bytes| bytes.len() as u64)),
                Ok(Some(excerpt)) => {
                    self.hits += 1;
                    self.bytes += clean(&excerpt.text).trim_end().len();
                    part.steps.push(Step::Hit {
                        line: row.line,
                        bytes: row.length,
                        excerpt,
                    });
                }
                Err(e) => {
                    (part.error, part.whole) = (Some(e), false);
                    break;
                }
            }
        }
        part
    }

    /// What to show of a record that matches. One that did not parse is no
    /// hit. Rule: docs/formats.md `record_rows`.
    fn hit(&self, file: &SelectedFile, line: i64, read: &Result<&[u8]>) -> Result<Option<Excerpt>> {
        let pattern = &self.search.pattern;
        match read {
            Ok(bytes) if matches_bytes(pattern, bytes) => Ok(display_range(&file.agent, bytes)
                .with_context(|| format!("cannot print {}:{line}", file.path))?
                .map(|record| excerpt(record.to_string(), pattern))),
            _ => Ok(None),
        }
    }
}

impl Job {
    pub fn run(self, search: &Search) -> Done {
        let Self { pieces, source, .. } = self;
        let mut buf = Vec::new();
        let mut done = Done {
            parts: Vec::with_capacity(pieces.len()),
            slot: None,
            log: None,
            decodes: 0,
        };
        match source {
            Source::Log(mut source) => {
                for piece in &pieces {
                    let part = read_log(piece, &mut source, search, &mut buf);
                    done.parts.push((piece.key, part));
                }
                let last = done.parts.last().filter(|(_, part)| part.whole);
                done.log = last.map(|(key, _)| (*key, source));
            }
            Source::Held(texts) => {
                let mut bytes = Bytes::Held {
                    texts,
                    buf: &mut buf,
                };
                let mut turn = Turn::new(search);
                let parts = pieces.iter();
                (done.parts).extend(parts.map(|p| (p.key, turn.read(p, &mut bytes))));
            }
            Source::Frame(mut frame) => {
                // One of another pack goes before its successor takes memory.
                let held = frame.slot.take().filter(|(pack, _)| *pack == frame.pack);
                let (pack, mut reader) = held.unwrap_or_else(|| (frame.pack, frame.known.reader()));
                let path = &frame.known.path;
                let splits = frame.splits.iter();
                let first = (pieces.iter())
                    .chain(splits.clone().map(|split| &split.piece))
                    .any(|piece| piece.first);
                if first || !search.over() {
                    if let Ok(reader) = &mut reader {
                        let before = reader.decodes;
                        reader.hold(frame.start);
                        done.decodes = reader.decodes - before;
                    }
                    let read = splits.filter_map(|s| s.read(path, &reader, frame.start, search));
                    done.parts.extend(read);
                }
                done.parts
                    .extend(read_frame(path, &reader, &pieces, search));
                done.slot = Some(Some((pack, reader)));
            }
        }
        done
    }
}

/// Reads the pieces that lie in the frame `reader` holds. Its threads take one
/// after another, so each goes through the frame in the order of the scan.
fn read_frame(
    path: &Path,
    reader: &Result<Reader, String>,
    pieces: &[Piece],
    search: &Search,
) -> Vec<(Key, Part)> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut parts = Vec::new();
        let mut turn = Turn::new(search);
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(piece) = pieces.get(index) else {
                return parts;
            };
            let start = piece.file.pack.map_or(0, |(_, start): Packed| start);
            let mut bytes = Bytes::Pack {
                path,
                reader,
                start,
            };
            parts.push((piece.key, turn.read(piece, &mut bytes)));
        }
    };
    thread::scope(|scope| {
        let others: Vec<_> = (1..FRAME_THREADS).map(|_| scope.spawn(work)).collect();
        let mut parts = work();
        for other in others {
            parts.extend(other.join().unwrap_or_else(|panic| resume_unwind(panic)));
        }
        parts
    })
}

/// Reads a piece of an agent's own file. A second pass starts as the first
/// one did, with its first record and no hit.
fn read_log(
    piece: &Piece,
    source: &mut Option<CachedSource>,
    search: &Search,
    buf: &mut Vec<u8>,
) -> Part {
    piece.file.log(source).steady(|log, checks| {
        let mut bytes = Bytes::Log { log, checks, buf };
        Turn::new(search).read(piece, &mut bytes)
    })
}
