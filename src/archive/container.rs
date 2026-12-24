//! The container of a pack: a pax `tar` cut into independent zstd frames, with
//! the frame table of zstd's seekable format behind them, so that `zstd -dc
//! PACK | tar -x` restores it and one member can be read without the rest.
//! Rule: docs/formats.md `archive_pack`.
#[cfg(test)]
mod tests;

use super::{Digest, MANIFEST, Manifest, Member};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use serde::Deserialize;
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    mem,
    ops::Range,
    os::unix::fs::FileExt,
    path::Path,
    sync::Arc,
    thread::{self, JoinHandle},
};
use tar::{EntryType, Header};
use zstd::bulk::Compressor;

/// The decoded size of a frame, which is what reading one record of an
/// archived session costs. `docs/decisions.md` has the sizes measured.
pub const FRAME: usize = 128 << 20;
const _: () = assert!(FRAME <= 1 << 27, "`zstd -d` refuses a wider window");
const LEVEL: i32 = 12;
/// A match may lie anywhere in the frame before it. `zstd -d` decodes up to 27
/// without being told to use more memory.
const WINDOW_LOG: u32 = FRAME.ilog2();

/// The most a reader decodes at once. A writer may cut larger frames than
/// [`FRAME`], but not larger than this.
const LARGEST: u32 = 256 << 20;

/// The magic numbers and sizes of zstd's `contrib/seekable_format`.
const SKIPPABLE: u32 = 0x184D_2A5E;
const SEEKABLE: u32 = 0x8F92_EAB1;
const FOOTER: usize = 9;

fn compressor() -> io::Result<Compressor<'static>> {
    let mut compressor = Compressor::new(LEVEL)?;
    compressor.window_log(WINDOW_LOG)?;
    compressor.long_distance_matching(true)?;
    compressor.include_checksum(true)?;
    Ok(compressor)
}

/// How many threads compress frames, and how many read logs before and after
/// that: half of the processors, since a pack is written beside other work, and
/// at most four, since each can hold a frame and one thread, which builds the
/// `tar`, fills no more.
pub fn threads() -> usize {
    let processors = thread::available_parallelism().map_or(1, usize::from);
    (processors / 2).clamp(1, 4)
}

/// A compressed frame, with the compressor and the data it was made from,
/// whose memory the next frame uses.
struct Done {
    frame: Vec<u8>,
    compressor: Compressor<'static>,
    data: Vec<u8>,
}

fn compress(mut compressor: Compressor<'static>, data: Vec<u8>) -> io::Result<Done> {
    let frame = compressor.compress(&data)?;
    Ok(Done {
        frame,
        compressor,
        data,
    })
}

/// A thread for each frame that is not written yet, in the order of the pack.
#[derive(Default)]
struct Running(VecDeque<JoinHandle<io::Result<Done>>>);

/// A run that failed may write the next pack at once, and the threads of both
/// would hold twice the memory.
impl Drop for Running {
    fn drop(&mut self) {
        for thread in self.0.drain(..) {
            let _ = thread.join();
        }
    }
}

struct Frames<W> {
    out: W,
    size: usize,
    open: Vec<u8>,
    running: Running,
    threads: usize,
    /// The compressed and decoded size of each frame written.
    table: Vec<(u32, u32)>,
    /// Decoded bytes taken so far.
    position: u64,
}

impl<W: Write> Frames<W> {
    fn new(out: W, size: usize) -> Self {
        Self {
            out,
            size,
            open: Vec::new(),
            running: Running::default(),
            threads: threads(),
            table: Vec::new(),
            position: 0,
        }
    }

    fn cut(&mut self) -> io::Result<()> {
        if self.open.is_empty() {
            return Ok(());
        }
        let used = if self.running.0.len() >= self.threads {
            self.put_first()?
        } else {
            None
        };
        let (compressor, next) = match used {
            Some(used) => used,
            None => (compressor()?, Vec::new()),
        };
        let data = mem::replace(&mut self.open, next);
        let thread = thread::Builder::new().spawn(|| compress(compressor, data))?;
        self.running.0.push_back(thread);
        Ok(())
    }

    /// Waits for the first of the running threads and writes its frame.
    /// Returns its compressor and its buffer, emptied.
    fn put_first(&mut self) -> io::Result<Option<(Compressor<'static>, Vec<u8>)>> {
        let Some(thread) = self.running.0.pop_front() else {
            return Ok(None);
        };
        let panicked = |_| Err(io::Error::other("compressing a frame panicked"));
        let Done {
            frame,
            compressor,
            mut data,
        } = thread.join().unwrap_or_else(panicked)?;
        self.put(&frame, data.len())?;
        data.clear();
        Ok(Some((compressor, data)))
    }

    fn put(&mut self, frame: &[u8], decoded: usize) -> io::Result<()> {
        let size = |n: usize| u32::try_from(n).map_err(io::Error::other);
        self.table.push((size(frame.len())?, size(decoded)?));
        self.out.write_all(frame)
    }

    /// Writes what is left and the frame table.
    fn finish(mut self) -> io::Result<W> {
        self.cut()?;
        for _ in 0..self.running.0.len() {
            self.put_first()?;
        }
        let mut table = Vec::new();
        for (compressed, decoded) in &self.table {
            table.extend(compressed.to_le_bytes());
            table.extend(decoded.to_le_bytes());
        }
        table.extend((self.table.len() as u32).to_le_bytes());
        table.push(0); // No checksums here: each frame ends in its own.
        table.extend(SEEKABLE.to_le_bytes());
        self.out.write_all(&SKIPPABLE.to_le_bytes())?;
        self.out.write_all(&(table.len() as u32).to_le_bytes())?;
        self.out.write_all(&table)?;
        Ok(self.out)
    }
}

impl<W: Write> Write for Frames<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.open.is_empty() {
            // At once, as a frame is decoded: macOS keeps freed memory of this
            // size and gives it out again only for the same size.
            self.open.reserve_exact(self.size.min(FRAME));
        }
        let taken = data.len().min(self.size - self.open.len());
        self.open.extend_from_slice(&data[..taken]);
        self.position += taken as u64;
        if self.open.len() == self.size {
            self.cut()?;
        }
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Writer<W: Write> {
    tar: tar::Builder<Frames<W>>,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W, frame: usize) -> Self {
        Self {
            tar: tar::Builder::new(Frames::new(out, frame)),
        }
    }

    /// Appends the `length` bytes of `data` and returns the offset where they
    /// start in the decoded pack.
    pub fn append(
        &mut self,
        path: &str,
        length: u64,
        modified: Timestamp,
        data: impl Read,
    ) -> io::Result<u64> {
        let mut header = Header::new_ustar();
        // A reader takes the path from the pax record; the header holds one
        // only where it fits.
        if header.set_path(path).is_err() {
            header.set_path("path-in-pax-header")?;
        }
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o600);
        header.set_size(length);
        let modified = modified.max(Timestamp::UNIX_EPOCH);
        header.set_mtime(modified.as_second() as u64);
        header.set_cksum();
        let mtime = format!(
            "{}.{:09}",
            modified.as_second(),
            modified.subsec_nanosecond()
        );
        let size = length.to_string();
        self.tar.append_pax_extensions([
            ("path", path.as_bytes()),
            ("mtime", mtime.as_bytes()),
            ("size", size.as_bytes()),
        ])?;
        let offset = self.tar.get_ref().position + header.as_bytes().len() as u64;
        self.tar.append(&header, data)?;
        Ok(offset)
    }

    /// Appends the manifest in a frame of its own, the last one, which is how a
    /// reader finds it.
    pub fn finish(mut self, manifest: &Manifest) -> Result<W> {
        let text = serde_json::to_vec(manifest)?;
        let frames = self.tar.get_mut();
        frames.cut()?;
        frames.size = usize::MAX;
        self.append(
            MANIFEST,
            text.len() as u64,
            manifest.sealed_at,
            text.as_slice(),
        )?;
        Ok(self.tar.into_inner()?.finish()?)
    }
}

struct Frame {
    at: u64,
    compressed: u32,
    start: u64,
    decoded: u32,
}

impl Frame {
    fn end(&self) -> u64 {
        self.start + u64::from(self.decoded)
    }
}

/// What this Sessidx cannot read of a pack because a newer one wrote it, which
/// nothing but an upgrade changes.
#[derive(Debug)]
pub struct Newer(pub String);

impl std::fmt::Display for Newer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a newer Sessidx wrote it, with {}; update Sessidx",
            self.0
        )
    }
}

impl std::error::Error for Newer {}

pub struct Pack {
    file: Arc<File>,
    frames: Arc<[Frame]>,
    pub manifest: Manifest,
}

#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

impl Pack {
    pub fn open(path: &Path) -> Result<Self> {
        Self::read(path).map_err(|e| {
            let what = if e.is::<Newer>() {
                "cannot be read"
            } else {
                "is not a whole pack"
            };
            e.context(format!("{} {what}", path.display()))
        })
    }

    fn read(path: &Path) -> Result<Self> {
        let file = Arc::new(File::open(path)?);
        let frames = frames(&file)?;
        let last = frames.last().context("it holds no frame")?;
        let mut decoder = Decoder::new(std::slice::from_ref(last));
        decoder.decode(&file, last)?;
        let mut tar = tar::Archive::new(decoder.data.as_slice());
        let mut entry = tar.entries()?.next().context("its last frame is empty")??;
        ensure!(
            entry.path_bytes() == MANIFEST.as_bytes(),
            "its last member is not {MANIFEST}"
        );
        let mut text = Vec::new();
        entry.read_to_end(&mut text)?;
        // Alone, since another version can have other fields.
        let Versioned { version } = serde_json::from_slice(&text)?;
        ensure!(
            version == super::VERSION,
            Newer(format!("version {version} of the manifest"))
        );
        let manifest = serde_json::from_slice(&text)?;
        Ok(Self {
            file,
            frames,
            manifest,
        })
    }

    pub fn reader(&self) -> Reader {
        Reader::new(self.file.clone(), self.frames.clone())
    }

    /// Reads the whole pack as `tar` does and compares it with its manifest.
    pub fn check(&self) -> Result<()> {
        let mut tar = tar::Archive::new(self.reader());
        let mut entries = tar.entries()?;
        for member in &self.manifest.members {
            let path = &member.path;
            let mut entry = entries
                .next()
                .with_context(|| format!("{path} is missing"))??;
            ensure!(
                *entry.path_bytes() == *path.as_bytes()
                    && entry.raw_file_position() == member.offset,
                "{path} is not where the manifest says"
            );
            ensure!(
                digest(&mut entry)? == member.digest,
                "{path} differs from the manifest"
            );
        }
        let last = entries.next().context("the manifest is missing")??;
        ensure!(
            *last.path_bytes() == *MANIFEST.as_bytes() && entries.next().is_none(),
            "it holds files that the manifest does not list"
        );
        Ok(())
    }
}

fn frames(file: &File) -> Result<Arc<[Frame]>> {
    let length = file.metadata()?.len();
    let tail = |size: usize| -> Result<Vec<u8>> {
        let at = length.checked_sub(size as u64).context("it is cut short")?;
        let mut bytes = vec![0; size];
        file.read_exact_at(&mut bytes, at)?;
        Ok(bytes)
    };
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().expect("four bytes"));
    let footer = tail(FOOTER)?;
    ensure!(
        word(&footer[5..]) == SEEKABLE && footer[4] == 0,
        "it does not end in a frame table"
    );
    let entries = word(&footer[..4]) as usize * 8;
    let table = tail(8 + entries + FOOTER)?;
    ensure!(
        word(&table[..4]) == SKIPPABLE && word(&table[4..8]) as usize == entries + FOOTER,
        "its frame table is damaged"
    );
    let (mut at, mut start) = (0, 0);
    let frames: Arc<[Frame]> = table[8..8 + entries]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|entry| {
            let frame = Frame {
                at,
                compressed: word(&entry[..4]),
                start,
                decoded: word(&entry[4..]),
            };
            at += u64::from(frame.compressed);
            start = frame.end();
            frame
        })
        .collect();
    ensure!(
        at + table.len() as u64 == length,
        "its frames do not fill the file"
    );
    ensure!(
        frames.iter().all(|frame| frame.decoded <= LARGEST),
        Newer("larger frames".into())
    );
    Ok(frames)
}

/// Decodes one frame after another into the same memory, allocated once for the
/// largest. A new buffer for each would add up: macOS keeps a freed one of this
/// size and hands it out again only for the same size.
struct Decoder {
    zstd: zstd::bulk::Decompressor<'static>,
    compressed: Vec<u8>,
    data: Vec<u8>,
}

impl Decoder {
    fn new(frames: &[Frame]) -> Self {
        let largest = |size: fn(&Frame) -> u32| {
            Vec::with_capacity(frames.iter().map(size).max().unwrap_or(0) as usize)
        };
        Self {
            zstd: Default::default(),
            compressed: largest(|frame| frame.compressed),
            data: largest(|frame| frame.decoded),
        }
    }

    /// Replaces `data` with what `frame` holds.
    fn decode(&mut self, file: &File, frame: &Frame) -> io::Result<()> {
        self.compressed.resize(frame.compressed as usize, 0);
        file.read_exact_at(&mut self.compressed, frame.at)?;
        self.data.clear();
        self.zstd
            .decompress_to_buffer(&self.compressed, &mut self.data)?;
        if self.data.len() != frame.decoded as usize {
            return Err(io::Error::other("a frame is not as long as its table says"));
        }
        Ok(())
    }
}

/// Where the frames of a pack lie, for a caller that knows where in it to read.
/// It keeps no file open. Rule: docs/formats.md `packed_frames`.
#[derive(Clone)]
pub struct Table {
    frames: Arc<[Frame]>,
}

impl Table {
    pub fn read(file: &File) -> Result<Self> {
        let frames = frames(file)?;
        Ok(Self { frames })
    }

    /// Reads `file`, which has to be the one that the table was read from.
    pub fn reader(&self, file: File) -> Reader {
        Reader::new(Arc::new(file), self.frames.clone())
    }

    /// The frame that holds the byte at `offset`, or the number of frames when
    /// none does.
    pub fn frame(&self, offset: u64) -> usize {
        frame_at(&self.frames, offset)
    }

    /// What a frame holds of the decoded pack.
    pub fn range(&self, frame: usize) -> Range<u64> {
        self.frames.get(frame).map_or(0..0, |f| f.start..f.end())
    }
}

fn frame_at(frames: &[Frame], offset: u64) -> usize {
    frames.partition_point(|frame| frame.end() <= offset)
}

/// Reads the decoded pack, holding one frame of it at a time.
pub struct Reader {
    file: Arc<File>,
    frames: Arc<[Frame]>,
    position: u64,
    decoder: Decoder,
    /// The index of the frame decoded last, and why it does not decode if so,
    /// so that a damaged one is not decoded again for each of its records.
    decoded: Option<(usize, Result<(), String>)>,
    /// How many frames were decoded whole.
    pub decodes: usize,
}

impl Reader {
    fn new(file: Arc<File>, frames: Arc<[Frame]>) -> Self {
        Self {
            decoder: Decoder::new(&frames),
            file,
            frames,
            position: 0,
            decoded: None,
            decodes: 0,
        }
    }

    /// Decodes the frame that holds the byte at `offset`, unless it is the one
    /// decoded last.
    pub fn hold(&mut self, offset: u64) {
        let index = frame_at(&self.frames, offset);
        if let Some(frame) = self.frames.get(index)
            && self.decoded.as_ref().is_none_or(|(i, _)| *i != index)
        {
            self.decodes += 1;
            let decoded = self.decoder.decode(&self.file, frame);
            self.decoded = Some((index, decoded.map_err(|e| e.to_string())));
        }
    }

    /// What the frame that is held has of `range`, which can begin before it and
    /// go on behind it. Rule: docs/formats.md `packed_frames`.
    pub fn held(&self, range: Range<u64>) -> io::Result<&[u8]> {
        let (index, decoded) = (self.decoded.as_ref()).ok_or(io::ErrorKind::UnexpectedEof)?;
        if let Err(e) = decoded {
            return Err(io::Error::other(e.clone()));
        }
        let frame = &self.frames[*index];
        let (from, to) = (range.start.max(frame.start), range.end.min(frame.end()));
        if from >= to {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(&self.decoder.data[(from - frame.start) as usize..(to - frame.start) as usize])
    }

    /// The bytes of one member, for which only the frames that hold them are
    /// decoded.
    pub fn member(&mut self, member: &Member) -> impl Read {
        self.range(member.offset, member.digest.length)
    }

    pub fn range(&mut self, offset: u64, length: u64) -> impl Read {
        self.position = offset;
        self.take(length)
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if frame_at(&self.frames, self.position) == self.frames.len() {
            return Ok(0);
        }
        self.hold(self.position);
        let read = self.held(self.position..u64::MAX)?.read(buf)?;
        self.position += read as u64;
        Ok(read)
    }
}

pub fn copy(data: impl Read, mut out: impl Write) -> io::Result<Digest> {
    let mut data = Hashing::new(data);
    io::copy(&mut data, &mut out)?;
    Ok(data.finish().1)
}

pub fn digest(data: impl Read) -> io::Result<Digest> {
    copy(data, io::sink())
}

pub struct Hashing<R> {
    data: R,
    hash: sha2::Sha256,
    length: u64,
}

impl<R: Read> Hashing<R> {
    pub fn new(data: R) -> Self {
        Self {
            data,
            hash: sha2::Digest::new(),
            length: 0,
        }
    }

    pub fn finish(self) -> (R, Digest) {
        let digest = Digest {
            length: self.length,
            sha256: hex::encode(sha2::Digest::finalize(self.hash)),
        };
        (self.data, digest)
    }
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.data.read(buf)?;
        sha2::Digest::update(&mut self.hash, &buf[..read]);
        self.length += read as u64;
        Ok(read)
    }
}
