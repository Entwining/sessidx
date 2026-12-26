//! Which records a scan reads next, and which of them together.
#[cfg(test)]
mod tests;

use super::{
    super::{
        interrupted,
        ranges::{Packed, Shared},
    },
    Ready, SelectedFile,
    read::{Job, Key, Part, Piece, Row, Source},
};
use crate::{archive, query::ranges::CachedSource};
use anyhow::{Context, Result};
use rusqlite::{Statement, params_from_iter, types::Value};
use std::{collections::HashMap, mem, sync::Arc, time::Instant};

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

/// Goes through the selected files in order, a [`step`](Self::step) at a time.
/// An agent's own file is read in chunks, those of a compressed one after
/// another, because it decodes only from its start. Pack jobs group pieces by
/// their starting frame. A record can span frames, so a job can decode more
/// than one. Rules: docs/formats.md `packed_frames`, `grep_index_steps`.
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
    /// File indices until the scan first reaches each pack.
    packs: HashMap<i64, Vec<usize>>,
    /// Decoded frame ends for packs the scan has reached.
    ends: HashMap<i64, Vec<u64>>,
    /// Pending parts and their starting lines, grouped by frame and by file.
    frames: HashMap<Frame, Vec<(Key, i64)>>,
    next: HashMap<usize, Frame>,
    /// A line resumes the last piece when it took more than one index step.
    filling: Option<(Frame, Job, Option<i64>)>,
    /// The time ran out while rows were read.
    late: bool,
}

/// A pack, and the number of a frame in it.
type Frame = (i64, usize);

enum End {
    /// No row is left in the file.
    File,
    Chunk(i64),
    /// Next line and the frame where its record starts.
    Frame(i64, usize),
    Time,
}

impl End {
    fn next(self) -> Option<i64> {
        match self {
            Self::Chunk(line) => Some(line),
            Self::File | Self::Frame(..) | Self::Time => None,
        }
    }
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
        let mut packs = HashMap::<_, Vec<_>>::new();
        for (index, file) in files.iter().enumerate() {
            if let Some((pack, _)) = file.pack {
                packs.entry(pack).or_default().push(index);
            }
        }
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
            packs,
            ends: HashMap::new(),
            frames: HashMap::new(),
            next: HashMap::new(),
            filling: None,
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
        let in_time = !self.late;
        if in_time {
            match file.pack {
                Some(place) => self.pack(place)?,
                None => self.chunk(&file, ready)?,
            }
        }
        // Even a partial job must deliver the first record for the cursor to advance.
        if self.late
            && let Some((_, job, _)) = self.filling.take()
            && job.pieces.iter().any(|piece| piece.first)
        {
            self.planned = Some(job);
            return Ok(true);
        }
        Ok(in_time)
    }

    fn pack(&mut self, (pack, _): Packed) -> Result<()> {
        if let Some(logs) = self.packs.remove(&pack) {
            // Leave open failures to the reader so each affected record counts.
            let (path, _) = self.shared.pack(pack)?;
            let ends = archive::ends(path).unwrap_or_else(|_| vec![u64::MAX]);
            for index in logs {
                let (_, start) = self.files[index].pack.context("a log in a pack")?;
                let frame = ends.partition_point(|end| *end <= start);
                let line = if index == self.at.0 { self.line } else { 0 };
                self.put((pack, frame), (index, 0), line);
            }
            self.ends.insert(pack, ends);
        }
        let (frame, mut job, line) = match (self.filling.take(), self.next.get(&self.at.0)) {
            (Some(filling), _) => filling,
            (None, Some(&frame)) => {
                let parts = self.frames.entry(frame).or_default();
                // Continuations arrive after file starts. Pop in scan order.
                parts.sort_unstable_by(|a, b| b.cmp(a));
                (self.at, _) = *parts.last().context("a part begins in the frame")?;
                let source = Source::Pack(self.shared.pack(pack)?.clone());
                let job = Job {
                    key: self.at,
                    pieces: Vec::new(),
                    source,
                };
                (frame, job, None)
            }
            // A job for an earlier log already covers this one.
            (None, None) => {
                self.leave_file();
                return Ok(());
            }
        };
        let ended = if let (Some(line), Some(piece)) = (line, job.pieces.last_mut()) {
            let (more, ended) = self.piece(piece.key, line, STEP)?;
            piece.rows.extend(more.rows);
            (piece.last, piece.cut) = (more.last, more.cut);
            ended
        } else if let Some((key, line)) = self.frames.get_mut(&frame).and_then(Vec::pop) {
            self.next.remove(&key.0);
            let (piece, ended) = self.piece(key, line, STEP)?;
            job.pieces.push(piece);
            ended
        } else {
            self.planned = Some(job);
            return Ok(());
        };
        if let (End::Frame(line, later), Some(piece)) = (&ended, job.pieces.last()) {
            self.put((pack, *later), (piece.key.0, piece.key.1 + 1), *line);
        }
        self.filling = Some((frame, job, ended.next()));
        Ok(())
    }

    fn put(&mut self, frame: Frame, part: Key, line: i64) {
        self.frames.entry(frame).or_default().push((part, line));
        self.next.insert(part.0, frame);
    }

    pub fn leave_file(&mut self) {
        self.at = (self.at.0 + 1, 0);
        self.line = 0;
        self.source = None;
    }

    /// Plans the next chunk of an agent's own file, or of a shared source.
    fn chunk(&mut self, file: &SelectedFile, ready: &mut Ready) -> Result<()> {
        let source = self.source.take();
        let (mut piece, ended) = self.piece(self.at, self.line, CHUNK)?;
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
        match ended.next() {
            Some(line) if file.compressed() => {
                self.open.insert(self.at.0, (self.at.1 + 1, line));
                self.leave_file();
            }
            Some(line) => (self.at.1, self.line) = (self.at.1 + 1, line),
            None => self.leave_file(),
        }
        self.planned = Some(Job {
            key: piece.key,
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
        let (piece, ended) = self.piece((index, n), line, growing(n))?;
        if let Some(line) = ended.next() {
            self.open.insert(index, (n + 1, line));
        }
        let left = !piece.rows.is_empty();
        Ok(left.then(|| Job {
            key: piece.key,
            pieces: vec![piece],
            source: Source::Log(source),
        }))
    }

    fn piece(&mut self, key: Key, line: i64, most: (usize, u64)) -> Result<(Piece, End)> {
        let file = self.files[key.0].clone();
        let (rows, ended) = self.read(&file, line, most)?;
        let piece = Piece {
            key,
            file,
            first: !rows.is_empty() && mem::take(&mut self.first),
            rows,
            last: matches!(ended, End::File),
            cut: matches!(ended, End::Time),
        };
        Ok((piece, ended))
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
        let (mut length, mut next) = (0, line);
        let mut frame = None;
        let ends = file.pack.map(|(pack, start)| (start, &self.ends[&pack]));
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
            if let (Some((start, ends)), Some(offset)) = (ends, row.offset) {
                let now = ends.partition_point(|end| *end <= start + offset);
                if *frame.get_or_insert(now) != now {
                    return Ok((read, End::Frame(next, now)));
                }
            }
            if read.len() >= most || !read.is_empty() && length > bytes {
                return Ok((read, End::Chunk(next)));
            }
            next = row.line + 1;
            read.push(row);
        }
    }
}
