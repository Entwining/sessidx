//! A seekable zstd stream of a pax archive, recoverable with `zstd -dc PACK | tar -x`.
//! New packs keep transcript lines together. A v1 reader must also handle
//! records split across frames (`archive_earlier`).
#[cfg(test)]
mod tests;

use super::{Digest, MANIFEST, Manifest};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use serde::Deserialize;
use sha2::Digest as _;
use std::{
    fs::File,
    io::{self, BufRead, Read, Seek, SeekFrom, Take, Write},
    mem,
    ops::Range,
    os::unix::fs::{FileExt, OpenOptionsExt},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::Mutex,
};
use tar::{EntryType, Header};
use zstd::{
    bulk::Compressor,
    zstd_safe::{DCtx, DParameter, InBuffer, OutBuffer},
};

/// Writer target in decoded bytes. A single line can exceed it.
pub const FRAME: usize = 128 << 20;
const LEVEL: i32 = 12;
/// Largest window that stock `zstd -d` accepts without a memory override.
const WINDOW_LOG: u32 = 27;
/// Reader limit independent of the writer's target.
const LARGEST: u32 = 1 << 30;

/// The magic numbers and sizes of zstd's `contrib/seekable_format`.
const SKIPPABLE: u32 = 0x184D_2A5E;
const SEEKABLE: u32 = 0x8F92_EAB1;
const FOOTER: usize = 9;

/// Reuse large allocations because macOS can keep freed buffers resident.
#[derive(Default)]
struct Buffers {
    packed: Vec<u8>,
    data: Vec<u8>,
    line: Vec<u8>,
}

static BUFFERS: Mutex<Vec<Buffers>> = Mutex::new(Vec::new());

impl Buffers {
    fn take() -> Self {
        let kept = BUFFERS.lock().expect("no panic while it is held").pop();
        let mut buffers = kept.unwrap_or_default();
        buffers.packed.clear();
        buffers.data.clear();
        buffers
    }

    fn for_frame(frame: usize) -> Self {
        let mut buffers = Self::take();
        // Leave room for the header and final block of a file.
        buffers.data.reserve_exact(frame + (1 << 16));
        buffers
    }

    fn give(self) {
        let mut kept = BUFFERS.lock().expect("no panic while it is held");
        kept.push(self);
    }
}

/// Reserve a compressed header until the length is known. A skippable
/// frame fills the unused space.
const HEAD: usize = 32 << 10;

fn compressor() -> io::Result<Compressor<'static>> {
    let mut compressor = Compressor::new(LEVEL)?;
    compressor.window_log(WINDOW_LOG)?;
    compressor.long_distance_matching(true)?;
    compressor.include_checksum(true)?;
    Ok(compressor)
}

pub struct Writer<W> {
    out: W,
    frame: usize,
    compressor: Compressor<'static>,
    buffers: Buffers,
    width: usize,
    helpers: Vec<Compressor<'static>>,
    pending: Vec<Buffers>,
    /// Header offset in the decoded buffer until the file spans frames.
    file: usize,
    /// Reserved header offset in the compressed pack once it spans frames.
    head: Option<u64>,
    table: Vec<u8>,
    /// Decoded bytes in the frames written.
    position: u64,
}

impl<W: Write + Seek> Writer<W> {
    pub fn new(out: W, frame: usize, width: usize) -> io::Result<Self> {
        Ok(Self {
            out,
            frame,
            compressor: compressor()?,
            buffers: Buffers::for_frame(frame),
            width,
            helpers: Vec::new(),
            pending: Vec::new(),
            file: 0,
            head: None,
            table: Vec::new(),
            position: 0,
        })
    }

    /// Return the member's offset and length in the decoded pack.
    pub fn append(
        &mut self,
        path: &str,
        modified: Timestamp,
        mut next: impl FnMut(&mut Vec<u8>) -> bool,
    ) -> Result<(u64, u64)> {
        self.file = self.buffers.data.len();
        let head = header(path, modified, 0)?;
        self.buffers.data.extend_from_slice(&head);
        // Cutting frames only moves bytes from the buffer to the pack.
        let waiting: u64 = self.pending.iter().map(|b| b.data.len() as u64).sum();
        let start = self.position + waiting + self.buffers.data.len() as u64;
        let mut length = 0u64;
        let mut line = mem::take(&mut self.buffers.line);
        while next(&mut line) {
            length += line.len() as u64;
            self.make_room(line.len(), head.len())?;
            self.buffers.data.extend_from_slice(&line);
        }
        self.buffers.line = line;
        let padding = [0; 512];
        let padding = &padding[..length.next_multiple_of(512) as usize - length as usize];
        self.buffers.data.extend_from_slice(padding);
        let head = header(path, modified, length)?;
        if let Some(at) = self.head.take() {
            self.flush(self.buffers.data.len())?;
            let mut head = self.compressor.compress(&head)?;
            let left = HEAD
                .checked_sub(head.len() + 8)
                .context("the path is too long")?;
            head.extend(SKIPPABLE.to_le_bytes());
            head.extend((left as u32).to_le_bytes());
            self.out.seek(SeekFrom::Start(at))?;
            self.out.write_all(&head)?;
            self.out.seek(SeekFrom::End(0))?;
        } else {
            self.buffers.data[self.file..][..head.len()].copy_from_slice(&head);
        }
        Ok((start, length))
    }

    /// Related logs compress better together, so prefer session boundaries.
    pub fn end_session(&mut self) -> io::Result<()> {
        if self.buffers.data.len() >= self.frame / 2 {
            self.cut(self.buffers.data.len())?;
        }
        Ok(())
    }

    /// Try a fresh frame for the whole file before splitting it between lines.
    fn make_room(&mut self, more: usize, head: usize) -> io::Result<()> {
        let full = |writer: &Self| writer.buffers.data.len() + more > writer.frame;
        if full(self) && self.head.is_none() {
            let before = mem::take(&mut self.file);
            self.cut(before)?;
            if full(self) {
                self.buffers.data.drain(..head);
                self.flush(0)?;
                self.head = Some(self.out.stream_position()?);
                self.put(&[0; HEAD], head)?;
            }
        }
        if full(self) {
            self.cut(self.buffers.data.len())?;
        }
        Ok(())
    }

    fn cut(&mut self, length: usize) -> io::Result<()> {
        if length == 0 {
            return Ok(());
        }
        if self.pending.len() + 1 == self.width {
            return self.flush(length);
        }
        if self.helpers.len() == self.pending.len() {
            self.helpers.push(compressor()?);
        }
        let mut next = Buffers::for_frame(self.frame);
        next.data.extend(self.buffers.data.drain(length..));
        self.pending.push(mem::replace(&mut self.buffers, next));
        Ok(())
    }

    /// Compress ready frames together, in order on disk before any seek.
    fn flush(&mut self, length: usize) -> io::Result<()> {
        let mut pending = mem::take(&mut self.pending);
        let has_current = length > 0;
        let frame = self.frame;
        let compress = |b: &mut Buffers, size: usize, compressor: &mut Compressor<'_>| {
            b.packed.clear();
            b.packed
                .reserve(zstd::zstd_safe::compress_bound(size.max(frame)));
            compressor.compress_to_buffer(&b.data[..size], &mut b.packed)
        };
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for (b, compressor) in pending.iter_mut().zip(&mut self.helpers) {
                let size = b.data.len();
                workers.push(scope.spawn(move || compress(b, size, compressor)));
            }
            let current = has_current.then(|| {
                catch_unwind(AssertUnwindSafe(|| {
                    compress(&mut self.buffers, length, &mut self.compressor)
                }))
            });
            let others: Vec<_> = workers.into_iter().map(|w| w.join()).collect();
            for result in others.into_iter().chain(current) {
                result.map_err(|_| io::Error::other("compressing a frame panicked"))??;
            }
            Ok::<_, io::Error>(())
        })?;
        for buffers in pending {
            self.put(&buffers.packed, buffers.data.len())?;
            buffers.give();
        }
        if has_current {
            let frame = mem::take(&mut self.buffers.packed);
            self.buffers.data.drain(..length);
            self.put(&frame, length)?;
            self.buffers.packed = frame;
        }
        Ok(())
    }

    fn put(&mut self, frame: &[u8], decoded: usize) -> io::Result<()> {
        for size in [frame.len(), decoded] {
            let size = u32::try_from(size).map_err(io::Error::other)?;
            self.table.extend(size.to_le_bytes());
        }
        self.position += decoded as u64;
        self.out.write_all(frame)
    }

    /// Readers locate the manifest by decoding the last frame alone.
    pub fn finish(mut self, manifest: &Manifest) -> Result<W> {
        self.flush(self.buffers.data.len())?;
        let text = serde_json::to_vec(manifest)?;
        let mut last = header(MANIFEST, manifest.sealed_at, text.len() as u64)?;
        last.extend(&text);
        // A tar archive ends with two empty blocks.
        last.resize(last.len().next_multiple_of(512) + 1024, 0);
        let frame = self.compressor.compress(&last)?;
        self.put(&frame, last.len())?;
        let entries = self.table.len() as u32 / 8;
        self.table.extend(entries.to_le_bytes());
        self.table.push(0); // No checksums here: each frame ends in its own.
        self.table.extend(SEEKABLE.to_le_bytes());
        self.out.write_all(&SKIPPABLE.to_le_bytes())?;
        let length = self.table.len() as u32;
        self.out.write_all(&length.to_le_bytes())?;
        self.out.write_all(&self.table)?;
        self.buffers.give();
        Ok(self.out)
    }
}

/// The final header must occupy the same space as the zero-length placeholder.
fn header(path: &str, modified: Timestamp, length: u64) -> io::Result<Vec<u8>> {
    let mut header = Header::new_ustar();
    // The pax record carries paths too long for the ustar header.
    if header.set_path(path).is_err() {
        header.set_path("path-in-pax-header")?;
    }
    header.set_entry_type(EntryType::Regular);
    header.set_mode(0o600);
    header.set_size(length);
    let modified = modified.max(Timestamp::UNIX_EPOCH);
    header.set_mtime(modified.as_second() as u64);
    header.set_cksum();
    let (seconds, nanoseconds) = (modified.as_second(), modified.subsec_nanosecond());
    let mtime = format!("{seconds}.{nanoseconds:09}");
    let mut tar = tar::Builder::new(Vec::new());
    tar.append_pax_extensions([("path", path.as_bytes()), ("mtime", mtime.as_bytes())])?;
    let mut bytes = mem::take(tar.get_mut());
    bytes.extend(header.as_bytes());
    Ok(bytes)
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
    pub reader: Reader,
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
        let mut reader = Reader::open(path)?;
        let (start, bytes) = reader.manifest_frame()?;
        let mut tar = tar::Archive::new(bytes);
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
        let manifest: Manifest = serde_json::from_slice(&text)?;
        let end = manifest.members.last().map_or(Some(0), |last| {
            last.offset
                .checked_add(last.digest.length)?
                .checked_next_multiple_of(512)
        });
        ensure!(
            end == Some(start),
            "its frame table and manifest disagree on the length of the members"
        );
        drop(entry);
        Ok(Self { reader, manifest })
    }

    /// Reads the whole pack as `tar` does and compares it with its manifest.
    pub fn check(mut self) -> Result<()> {
        let mut tar = tar::Archive::new(self.reader.at(0, u64::MAX));
        let mut entries = tar.entries()?;
        for member in &self.manifest.members {
            let path = &member.path;
            let entry = entries
                .next()
                .with_context(|| format!("{path} is missing"))??;
            ensure!(
                *entry.path_bytes() == *path.as_bytes()
                    && entry.raw_file_position() == member.offset,
                "{path} is not where the manifest says"
            );
            ensure!(
                digest(entry)? == member.digest,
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

fn open_frames(path: &Path) -> Result<(File, Vec<Frame>)> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "not a regular file");
    let length = meta.len();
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
    let frames: Vec<Frame> = (table[8..8 + entries].as_chunks::<8>().0.iter())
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
    Ok((file, frames))
}

/// Read only the seek table so planning a scan needs no frame buffer.
pub fn ends(path: &Path) -> Result<Vec<u64>> {
    let (_, frames) = open_frames(path)?;
    Ok(frames.iter().map(Frame::end).collect())
}

pub struct Reader {
    file: File,
    frames: Vec<Frame>,
    buffers: Buffers,
    /// Cache failures too, or every record retries the same damaged frame.
    held: Option<(usize, Result<(), String>)>,
    position: u64,
    pub decodes: usize,
}

impl Drop for Reader {
    fn drop(&mut self) {
        mem::take(&mut self.buffers).give();
    }
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        let (file, frames) = open_frames(path)?;
        Ok(Self {
            frames,
            file,
            buffers: Buffers::take(),
            held: None,
            position: 0,
            decodes: 0,
        })
    }

    fn manifest_frame(&mut self) -> Result<(u64, &[u8])> {
        self.position = self.frames.last().context("it holds no frame")?.start;
        Ok((self.position, self.fill_buf()?))
    }

    /// The same open file must supply both the manifest and the logs.
    pub fn manifest_hash(&self) -> Result<[u8; 32]> {
        let frame = self.frames.last().context("it holds no frame")?;
        let mut manifest;
        let bytes = match self.held {
            Some((index, Ok(()))) if index + 1 == self.frames.len() => &self.buffers.data,
            _ => {
                // A suspect record must not evict its frame from the scan.
                manifest = Vec::with_capacity(frame.decoded as usize + (1 << 16));
                Self::decode(&self.file, frame, &mut manifest)
                    .map_err(|e| io::Error::other(format!("it is damaged ({e})")))?;
                &manifest
            }
        };
        Ok(sha2::Sha256::new_with_prefix(frame.start.to_le_bytes())
            .chain_update(bytes)
            .finalize()
            .into())
    }

    fn hold(&mut self, offset: u64) -> io::Result<Range<u64>> {
        let index = self.frames.partition_point(|frame| frame.end() <= offset);
        if index == self.frames.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if self.held.as_ref().is_none_or(|(i, _)| *i != index) {
            self.decodes += 1;
            let frame = &self.frames[index];
            let data = &mut self.buffers.data;
            data.clear();
            data.reserve_exact(FRAME.max(frame.decoded as usize) + (1 << 16));
            let decoded = Self::decode(&self.file, frame, data);
            let decoded = decoded.map_err(|e| format!("it is damaged ({e})"));
            self.held = Some((index, decoded));
        }
        match &self.held {
            Some((_, Err(e))) => Err(io::Error::other(e.clone())),
            _ => Ok(self.frames[index].start..self.frames[index].end()),
        }
    }

    fn decode(file: &File, frame: &Frame, data: &mut Vec<u8>) -> io::Result<()> {
        let mut context = DCtx::create();
        let failed = |code| io::Error::other(zstd::zstd_safe::get_error_name(code));
        context
            .set_parameter(DParameter::WindowLogMax(WINDOW_LOG))
            .map_err(failed)?;
        // So it decodes in place, without a window of its own.
        context
            .set_parameter(DParameter::StableOutBuffer(true))
            .map_err(failed)?;
        let mut out = OutBuffer::around(data);
        let mut part = vec![0; DCtx::in_size()];
        let (mut at, end) = (frame.at, frame.at + u64::from(frame.compressed));
        let mut more = 1;
        while at < end {
            let length = part.len().min((end - at) as usize);
            file.read_exact_at(&mut part[..length], at)?;
            at += length as u64;
            let mut read = InBuffer::around(&part[..length]);
            while read.pos() < length {
                more = context
                    .decompress_stream(&mut out, &mut read)
                    .map_err(failed)?;
            }
        }
        if more != 0 || data.len() != frame.decoded as usize {
            return Err(io::Error::other("a frame is not as long as its table says"));
        }
        Ok(())
    }

    /// The shared borrow lets callers check the manifest while holding the record.
    pub fn slice(&mut self, range: Range<u64>) -> (&Self, io::Result<&[u8]>) {
        let record = match self.hold(range.start) {
            Err(e) => Err(e),
            Ok(frame) if range.end > frame.end => {
                let mut line = mem::take(&mut self.buffers.line);
                line.resize((range.end - range.start) as usize, 0);
                let read = self.at(range.start, u64::MAX).read_exact(&mut line);
                self.buffers.line = line;
                read.map(|()| &*self.buffers.line)
            }
            Ok(frame) => {
                let range =
                    (range.start - frame.start) as usize..(range.end - frame.start) as usize;
                Ok(&self.buffers.data[range])
            }
        };
        (self, record)
    }

    /// Check whole frames even when only a record's last byte lies in one.
    pub fn sound(&mut self, offset: u64, length: u64) -> io::Result<()> {
        let mut at = offset;
        while at < offset + length {
            at = self.hold(at)?.end;
        }
        Ok(())
    }

    pub fn at(&mut self, offset: u64, length: u64) -> Take<&mut Self> {
        self.position = offset;
        self.take(length)
    }
}

impl BufRead for Reader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.frames.last().is_none_or(|f| f.end() <= self.position) {
            return Ok(&[]);
        }
        let start = self.hold(self.position)?.start;
        Ok(&self.buffers.data[(self.position - start) as usize..])
    }

    fn consume(&mut self, read: usize) {
        self.position += read as u64;
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.fill_buf()?.read(buf)?;
        self.consume(read);
        Ok(read)
    }
}

pub fn digest(mut data: impl Read) -> io::Result<Digest> {
    let mut hash = Hashing::default();
    io::copy(&mut data, &mut hash)?;
    Ok(hash.digest())
}

#[derive(Clone, Default)]
pub struct Hashing {
    hash: sha2::Sha256,
    length: u64,
}

impl Hashing {
    pub fn digest(self) -> Digest {
        Digest {
            length: self.length,
            sha256: hex::encode(sha2::Digest::finalize(self.hash)),
        }
    }
}

impl Write for Hashing {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        sha2::Digest::update(&mut self.hash, data);
        self.length += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
