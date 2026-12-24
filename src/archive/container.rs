//! The container of a pack: a pax `tar` cut into independent zstd frames, with
//! the frame table of zstd's seekable format behind them, so that `zstd -dc
//! PACK | tar -x` restores it and one member can be read without the rest.
//! Rule: docs/formats.md `archive_pack`.
#[cfg(test)]
mod tests;

use super::{Digest, MANIFEST, Manifest, Member};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
};
use tar::{EntryType, Header};

/// The decoded size of a frame, which is what reading one record of an
/// archived session costs. `docs/decisions.md` has the sizes measured.
pub const FRAME: usize = 64 << 20;
const LEVEL: i32 = 19;
/// A match may lie anywhere in the frame before it. `zstd -d` decodes up to 27
/// without being told to use more memory.
const WINDOW_LOG: u32 = FRAME.ilog2();

/// The magic numbers and sizes of zstd's `contrib/seekable_format`.
const SKIPPABLE: u32 = 0x184D_2A5E;
const SEEKABLE: u32 = 0x8F92_EAB1;
const FOOTER: usize = 9;

fn compress(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut compressor = zstd::bulk::Compressor::new(LEVEL)?;
    compressor.window_log(WINDOW_LOG)?;
    compressor.long_distance_matching(true)?;
    compressor.include_checksum(true)?;
    compressor.compress(data)
}

struct Frames<W> {
    out: W,
    size: usize,
    open: Vec<u8>,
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
            table: Vec::new(),
            position: 0,
        }
    }

    fn cut(&mut self) -> io::Result<()> {
        if !self.open.is_empty() {
            let frame = compress(&self.open)?;
            self.put(&frame, self.open.len())?;
            self.open.clear();
        }
        Ok(())
    }

    fn put(&mut self, frame: &[u8], decoded: usize) -> io::Result<()> {
        let size = |n: usize| u32::try_from(n).map_err(io::Error::other);
        self.table.push((size(frame.len())?, size(decoded)?));
        self.out.write_all(frame)
    }

    /// Writes what is left and the frame table.
    fn finish(mut self) -> io::Result<W> {
        self.cut()?;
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

pub struct Pack {
    file: File,
    frames: Vec<Frame>,
    pub manifest: Manifest,
}

impl Pack {
    pub fn open(path: &Path) -> Result<Self> {
        Self::read(path).with_context(|| format!("{} is not a whole pack", path.display()))
    }

    fn read(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let frames = frames(&file)?;
        let last = frames.last().context("it holds no frame")?;
        let bytes = decode(&file, last)?;
        let mut tar = tar::Archive::new(bytes.as_slice());
        let entry = tar.entries()?.next().context("its last frame is empty")??;
        ensure!(
            entry.path_bytes() == MANIFEST.as_bytes(),
            "its last member is not {MANIFEST}"
        );
        let manifest: Manifest = serde_json::from_reader(entry)?;
        ensure!(
            manifest.version == super::VERSION,
            "its manifest has version {}, which this Sessidx does not read; update Sessidx",
            manifest.version
        );
        Ok(Self {
            file,
            frames,
            manifest,
        })
    }

    pub fn reader(&self) -> Reader<'_> {
        Reader {
            pack: self,
            position: 0,
            frame: None,
        }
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

fn frames(file: &File) -> Result<Vec<Frame>> {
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
    let frames = table[8..8 + entries]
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
    Ok(frames)
}

fn decode(file: &File, frame: &Frame) -> io::Result<Vec<u8>> {
    let mut compressed = vec![0; frame.compressed as usize];
    file.read_exact_at(&mut compressed, frame.at)?;
    let data = zstd::bulk::decompress(&compressed, frame.decoded as usize)?;
    if data.len() != frame.decoded as usize {
        return Err(io::Error::other("a frame is not as long as its table says"));
    }
    Ok(data)
}

pub struct Reader<'a> {
    pack: &'a Pack,
    position: u64,
    /// The frame decoded last, by its index.
    frame: Option<(usize, Vec<u8>)>,
}

impl Reader<'_> {
    /// The bytes of one member, for which only the frames that hold them are
    /// decoded.
    pub fn member(&mut self, member: &Member) -> impl Read {
        self.position = member.offset;
        self.take(member.digest.length)
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let frames = &self.pack.frames;
        let index = frames.partition_point(|f| f.end() <= self.position);
        let Some(frame) = frames.get(index) else {
            return Ok(0);
        };
        if self.frame.as_ref().is_none_or(|(i, _)| *i != index) {
            // Freed first, so that two frames are never held.
            self.frame = None;
            self.frame = Some((index, decode(&self.pack.file, frame)?));
        }
        let (_, data) = self.frame.as_ref().expect("decoded above");
        let read = (&data[(self.position - frame.start) as usize..]).read(buf)?;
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
