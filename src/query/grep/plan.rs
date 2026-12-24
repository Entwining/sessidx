//! Which records a scan reads next, and which of them together.

#[cfg(test)]
mod tests;

use super::{
    super::{interrupted, ranges::Shared},
    Ready, SelectedFile,
    read::{Frame, Job, Key, Part, Piece, Row, Source, Split},
};
use crate::query::ranges::CachedSource;
use anyhow::{Context, Result};
use rusqlite::{Statement, params_from_iter, types::Value};
use std::{
    collections::{BTreeMap, HashMap},
    mem,
    ops::Range,
    sync::Arc,
    time::Instant,
};

/// How many records and bytes of an agent's own file one job reads, one record
/// at least. A part of the file is printed only when all of it was read, and a
/// change during that time has it read twice.
const CHUNK: (usize, u64) = (256, 2 * 1024 * 1024);

/// How many rows of a file in a pack one step takes from the index.
const STEP: (usize, u64) = (1024, u64::MAX);

/// How much the job with the number `n` of a compressed file reads: four times
/// as much as the one before it, up to 64 times the first. So the index gives
/// few rows behind an early hit, and a long file waits for few answers.
fn growing(n: usize) -> (usize, u64) {
    let times = 1 << (2 * n.min(3));
    (CHUNK.0 * times, CHUNK.1 * times as u64)
}

/// A frame of a pack.
type FrameId = (i64, usize);

/// Goes through the selected files in order, a [`step`](Self::step) at a time.
/// An agent's own file is read in chunks, those of a compressed one after
/// another, because it decodes only from its start. Of a pack a job takes a
/// frame, with every selected record in it and what it has of one that lies in
/// several, so that it is decoded once however the files in it are spread over
/// the order. Rules: docs/formats.md `packed_frames`, `grep_index_steps`.
pub(super) struct Planner<'a, 'db> {
    pub rows: &'a mut Statement<'db>,
    pub args: &'a [Value],
    pub shared: &'a mut Shared,
    pub files: Vec<Arc<SelectedFile>>,
    /// The first part that no step came to yet, and the line it starts at.
    pub at: Key,
    pub line: i64,
    /// The file at `at` as the serial start of the scan opened it.
    pub source: Option<CachedSource>,
    /// The next job, which is to be taken before the next step.
    pub planned: Option<Job>,
    /// The page has no record yet. The piece with its first one takes this.
    /// Rule: docs/formats.md `grep_progress`.
    pub first: bool,
    deadline: Instant,
    /// The number and the line of the next chunk of each compressed file that
    /// a job is reading.
    open: HashMap<usize, (usize, i64)>,
    /// Where each file lies that a pack holds, in the order of the packs, once
    /// a frame is to be planned.
    places: Vec<(i64, Range<u64>, usize)>,
    /// How far the index was read for each file in a pack.
    begun: HashMap<usize, Begun>,
    /// What was read of the index for frames that are in no job yet.
    waiting: HashMap<FrameId, Waiting>,
    /// The frame that is planned next, and the first of `places` whose records
    /// in it may not all be known.
    target: Option<(FrameId, usize)>,
    /// The time ran out while rows were read.
    late: bool,
}

#[derive(Default)]
struct Waiting {
    /// By file.
    pieces: BTreeMap<usize, Piece>,
    splits: Vec<Arc<Split>>,
}

impl Waiting {
    fn all(&self) -> impl Iterator<Item = &Piece> {
        let splits = self.splits.iter().map(|split| &split.piece);
        self.pieces.values().chain(splits)
    }
}

struct Begun {
    /// The frames of its pieces, in their order.
    frames: Vec<FrameId>,
    /// How many pieces it has.
    pieces: usize,
    /// The line to go on from, unless no row is left.
    line: Option<i64>,
    /// The place in the pack before which no record is left to be read.
    to: u64,
}

enum End {
    /// No row is left in the file.
    File,
    Chunk,
    Time,
}

impl<'a, 'db> Planner<'a, 'db> {
    pub fn new(
        rows: &'a mut Statement<'db>,
        args: &'a [Value],
        shared: &'a mut Shared,
        files: Vec<Arc<SelectedFile>>,
        line: i64,
        deadline: Instant,
    ) -> Self {
        Self {
            rows,
            args,
            shared,
            files,
            at: (0, 0),
            line,
            source: None,
            planned: None,
            first: true,
            deadline,
            open: HashMap::new(),
            places: Vec::new(),
            begun: HashMap::new(),
            waiting: HashMap::new(),
            target: None,
            late: false,
        }
    }

    /// Takes some rows of one file from the index, or goes on to the next file.
    /// A part without a record to read needs no job and goes into `ready` at
    /// once. Returns false when nothing is left to do, or no time.
    pub fn step(&mut self, ready: &mut Ready) -> Result<bool> {
        self.late |= Instant::now() >= self.deadline;
        let Some(file) = self.files.get(self.at.0).cloned() else {
            return Ok(false);
        };
        let pack = file.pack.map(|(pack, _)| pack);
        let pack = pack.filter(|pack| self.shared.known(*pack).is_ok());
        let in_time = !self.late;
        if in_time {
            match pack {
                Some(pack) => self.frame(pack, ready)?,
                None => self.chunk(&file, ready)?,
            }
        }
        if self.late
            && let Some(id) = self.first_frame()
        {
            self.plan_frame(id)?;
            return Ok(true);
        }
        Ok(in_time)
    }

    pub fn leave_file(&mut self) {
        self.at = (self.at.0 + 1, 0);
        self.line = 0;
        self.source = None;
    }

    /// Plans the next chunk of an agent's own file, or of a shared source.
    fn chunk(&mut self, file: &SelectedFile, ready: &mut Ready) -> Result<()> {
        let source = self.source.take();
        let (mut piece, next) = self.piece(self.at, self.line, CHUNK)?;
        let source = if file.shared() {
            Source::Held(self.load(&mut piece).into_iter())
        } else {
            Source::Log(source)
        };
        if piece.rows.is_empty() {
            ready.insert(self.at, Part::new(&piece));
            self.leave_file();
            return Ok(());
        }
        match next {
            Some(line) if file.compressed() => {
                self.open.insert(self.at.0, (self.at.1 + 1, line));
                self.leave_file();
            }
            Some(line) => (self.at.1, self.line) = (self.at.1 + 1, line),
            None => self.leave_file(),
        }
        self.planned = Some(Job {
            key: (piece.key, 0),
            pieces: vec![piece],
            source,
        });
        Ok(())
    }

    /// The next chunk of a compressed file, for the decoder that has read the
    /// one before it, or for none when the file could not be opened.
    pub fn go_on(&mut self, index: usize, source: Option<CachedSource>) -> Result<Option<Job>> {
        let Some((n, line)) = self.open.remove(&index) else {
            return Ok(None);
        };
        let (piece, next) = self.piece((index, n), line, growing(n))?;
        if let Some(line) = next {
            self.open.insert(index, (n + 1, line));
        }
        let left = !piece.rows.is_empty();
        Ok(left.then(|| Job {
            key: (piece.key, 0),
            pieces: vec![piece],
            source: Source::Log(source),
        }))
    }

    /// The next records of a file, and the line that others follow from.
    fn piece(&mut self, key: Key, line: i64, most: (usize, u64)) -> Result<(Piece, Option<i64>)> {
        let file = self.files[key.0].clone();
        let (rows, end) = self.read(&file, line, most)?;
        let next = rows.last().map_or(line, |row| row.line + 1);
        let first = !rows.is_empty() && mem::take(&mut self.first);
        let piece = Piece {
            key,
            file,
            rows,
            last: matches!(end, End::File),
            cut: matches!(end, End::Time),
            first,
        };
        let next = (!piece.last).then_some(next);
        Ok((piece, next))
    }

    /// Reads the records of a shared source while there is time, and the first
    /// of a page in any case. Rule: docs/formats.md `grep_progress`.
    fn load(&mut self, piece: &mut Piece) -> Vec<Result<Vec<u8>>> {
        let mut texts = Vec::with_capacity(piece.rows.len());
        for row in &piece.rows {
            if !(piece.first && texts.is_empty()) && Instant::now() >= self.deadline {
                self.late = true;
                (piece.last, piece.cut) = (false, true);
                break;
            }
            texts.push(piece.file.load(row, self.shared));
        }
        piece.rows.truncate(texts.len());
        texts
    }

    /// The first frame of the file at `at` that is in no job yet, as far as its
    /// rows were read.
    fn waiting_frame(&self) -> Option<FrameId> {
        let mut frames = self.begun.get(&self.at.0)?.frames.iter();
        frames.find(|id| self.waiting.contains_key(id)).copied()
    }

    /// The first frame in no job yet that the first record of the page lies in.
    /// It is planned, with what is known by then, even when the time is over.
    fn first_frame(&self) -> Option<FrameId> {
        let frames = self.waiting.iter();
        let first = frames.filter(|(_, waiting)| waiting.all().any(|piece| piece.first));
        first.map(|(id, _)| *id).min()
    }

    /// Goes on with the first frame of the file at `at` that is in no job yet,
    /// and plans it once all that is to be read of it is known.
    fn frame(&mut self, pack: i64, ready: &mut Ready) -> Result<()> {
        let index = self.at.0;
        let Some((id, place)) = self.target else {
            if let Some(id) = self.waiting_frame() {
                let start = self.shared.known(pack)?.table.range(id.1).start;
                let before = |(p, at, _): &(i64, Range<u64>, usize)| (*p, at.end) <= (pack, start);
                if self.places.is_empty() {
                    self.places = places(&self.files);
                }
                self.target = Some((id, self.places.partition_point(before)));
            } else if self.begun.get(&index).is_some_and(|b| b.line.is_none()) {
                self.leave_file();
            } else {
                self.read_on(index, ready)?;
            }
            return Ok(());
        };
        let end = self.shared.known(pack)?.table.range(id.1).end;
        match self.places.get(place) {
            Some((p, at, other)) if (*p, at.start) < (pack, end) => {
                let known = |b: &Begun| b.line.is_none() || b.to >= end;
                if self.begun.get(other).is_some_and(known) {
                    self.target = Some((id, place + 1));
                } else {
                    self.read_on(*other, ready)?;
                }
            }
            _ => {
                self.target = None;
                self.plan_frame(id)?;
            }
        }
        Ok(())
    }

    fn plan_frame(&mut self, id: FrameId) -> Result<()> {
        let waiting = self.waiting.remove(&id).unwrap_or_default();
        let key = waiting.all().map(|piece| piece.key).min();
        let known = self.shared.known(id.0)?.clone();
        self.planned = Some(Job {
            key: (key.unwrap_or(self.at), id.1),
            pieces: waiting.pieces.into_values().collect(),
            source: Source::Frame(Frame {
                pack: id.0,
                start: known.table.range(id.1).start,
                known,
                splits: waiting.splits,
                slot: None,
            }),
        });
        Ok(())
    }

    /// Reads more rows of a file in a pack, one piece for each frame, and one
    /// for each record that lies in several.
    fn read_on(&mut self, index: usize, ready: &mut Ready) -> Result<()> {
        let file = self.files[index].clone();
        let (pack, start) = file.pack.context("the file is in no pack")?;
        let mut begun = self.begun.remove(&index).unwrap_or_else(|| Begun {
            frames: Vec::new(),
            pieces: 0,
            line: Some(if index == self.at.0 { self.line } else { 0 }),
            to: 0,
        });
        let line = begun.line.context("the file was read to its end")?;
        let (rows, end) = self.read(&file, line, STEP)?;
        let place = |row: &Row| {
            let at = start + row.offset?;
            Some(at..at + row.length)
        };
        if let Some(row) = rows.last() {
            begun.to = place(row).map_or(begun.to, |range| range.end);
        }
        let next = rows.last().map_or(line, |row| row.line + 1);
        begun.line = (!matches!(end, End::File)).then_some(next);
        let mut piece = |rows| {
            let key = (index, begun.pieces);
            begun.pieces += 1;
            Piece {
                key,
                file: file.clone(),
                rows,
                last: false,
                cut: false,
                first: mem::take(&mut self.first),
            }
        };
        let table = &self.shared.known(pack)?.table;
        let mut rows = rows.into_iter().peekable();
        while let Some(row) = rows.next() {
            let range = place(&row).context("a log's record has no offset")?;
            // A record has a byte at least, the end of its line.
            let (frame, last) = (table.frame(range.start), table.frame(range.end - 1));
            if frame != last {
                let frames = frame..=last;
                let count = frames.clone().count();
                let split = Arc::new(Split::new(piece(vec![row]), range, count));
                for frame in frames {
                    begun.frames.push((pack, frame));
                    let waiting = self.waiting.entry((pack, frame)).or_default();
                    waiting.splits.push(split.clone());
                }
                continue;
            }
            let held = table.range(frame);
            let inside = |row: &Row| {
                place(row).is_some_and(|at| held.start <= at.start && at.end <= held.end)
            };
            let mut run = vec![row];
            while let Some(row) = rows.next_if(inside) {
                run.push(row);
            }
            let waiting = self.waiting.entry((pack, frame)).or_default();
            if let Some(piece) = waiting.pieces.get_mut(&index) {
                piece.rows.extend(run);
            } else {
                begun.frames.push((pack, frame));
                waiting.pieces.insert(index, piece(run));
            }
        }
        if !matches!(end, End::Chunk) {
            let (last, cut) = (matches!(end, End::File), matches!(end, End::Time));
            let waiting = begun.frames.last().and_then(|id| self.waiting.get_mut(id));
            // The frame of its last piece may be in a job already, and a split
            // record is shared.
            if let Some(piece) = waiting.and_then(|waiting| waiting.pieces.get_mut(&index)) {
                (piece.last, piece.cut) = (last, cut);
            } else {
                let part = Part {
                    steps: Vec::new(),
                    error: None,
                    whole: !cut,
                    last,
                };
                ready.insert((index, begun.pieces), part);
            }
        }
        self.begun.insert(index, begun);
        Ok(())
    }

    /// The rows of a file from `line` on, at most so many, and so many bytes.
    /// Those read before the time ran out are kept, so that a page gets on
    /// however long the rest takes.
    fn read(
        &mut self,
        file: &SelectedFile,
        line: i64,
        (most, bytes): (usize, u64),
    ) -> Result<(Vec<Row>, End)> {
        let range = [file.transcript_id, line, file.last].map(Value::Integer);
        let args = range.into_iter().chain(self.args.iter().cloned());
        let mut rows = self.rows.query(params_from_iter(args))?;
        let mut read = Vec::new();
        let mut length = 0;
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => Row::read(row)?,
                Ok(None) => return Ok((read, End::File)),
                Err(e) if interrupted(&e) => {
                    self.late = true;
                    return Ok((read, End::Time));
                }
                Err(e) => return Err(e.into()),
            };
            length += row.length;
            if read.len() >= most || !read.is_empty() && length > bytes {
                return Ok((read, End::Chunk));
            }
            read.push(row);
        }
    }
}

/// Where each of `files` lies that a pack holds, in the order of the packs.
fn places(files: &[Arc<SelectedFile>]) -> Vec<(i64, Range<u64>, usize)> {
    let place = |(index, file): (usize, &Arc<SelectedFile>)| {
        let (pack, start) = file.pack?;
        Some((pack, start..start + file.length, index))
    };
    let mut places: Vec<_> = files.iter().enumerate().filter_map(place).collect();
    places.sort_unstable_by_key(|(pack, range, _)| (*pack, range.start));
    places
}
