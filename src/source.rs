//! Opening a session log by the plain `.jsonl` path it is indexed under. Codex can
//! replace a cold rollout with a byte-identical `.jsonl.zst` sibling and restore
//! the plain file when the thread resumes; offsets always address decoded bytes.
use std::{
    ffi::OsString,
    fs::{File, Metadata},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub struct Source {
    pub file: File,
    pub meta: Metadata,
    pub compressed: bool,
}

/// The plain path a discovered file is indexed under, or `None` for a file that
/// is not a session log. Codex's temporary files end in `.tmp` and never match.
pub fn plain_path(path: &Path) -> Option<PathBuf> {
    match path.extension()?.to_str()? {
        "jsonl" => Some(path.to_path_buf()),
        "zst" if path.file_stem().map(Path::new)?.extension()? == "jsonl" => {
            Some(path.with_extension(""))
        }
        _ => None,
    }
}

fn compressed_path(plain: &Path) -> PathBuf {
    let mut path = OsString::from(plain);
    path.push(".zst");
    path.into()
}

/// The plain file, else its compressed sibling, or `None` when neither exists, as
/// when an agent deletes or archives the log after discovery listed it.
pub fn open(plain: &Path) -> io::Result<Option<Source>> {
    open_with(plain, |path| File::open(path))
}

/// [`open`] with the call that opens each candidate supplied, so a test can
/// change the files between attempts as an agent can.
pub fn open_with(
    plain: &Path,
    mut open_file: impl FnMut(&Path) -> io::Result<File>,
) -> io::Result<Option<Source>> {
    for (path, compressed) in attempts(plain) {
        match open_file(&path) {
            Ok(file) => {
                let meta = file.metadata()?;
                return Ok(Some(Source {
                    file,
                    meta,
                    compressed,
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// Metadata of the file currently behind a plain path, in the same order as [`open`].
pub fn metadata(plain: &Path) -> io::Result<Metadata> {
    let [(first, _), rest @ ..] = attempts(plain);
    rest.into_iter()
        .fold(std::fs::metadata(first), |result, (path, _)| match result {
            Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::metadata(path),
            result => result,
        })
}

/// Rule: docs/formats.md `rollout_form_race`. The plain retry holds only while
/// Codex publishes a rollout's new form before removing the old one.
fn attempts(plain: &Path) -> [(PathBuf, bool); 3] {
    [
        (plain.to_path_buf(), false),
        (compressed_path(plain), true),
        (plain.to_path_buf(), false),
    ]
}

impl Source {
    /// Decoded bytes from `offset`. A plain file is bounded to the length seen at
    /// open because its writer may still be appending; a compressed file is not
    /// written again, so it is read to its end, across any number of frames.
    pub fn records_from(&self, offset: u64) -> io::Result<Box<dyn BufRead + '_>> {
        let mut file = &self.file;
        if !self.compressed {
            file.seek(SeekFrom::Start(offset))?;
            let len = self.meta.len() - offset;
            return Ok(Box::new(BufReader::new(file.take(len))));
        }
        file.seek(SeekFrom::Start(0))?;
        let mut decoded = BufReader::new(zstd::stream::read::Decoder::new(file)?);
        skip(&mut decoded, offset)?;
        Ok(Box::new(decoded))
    }

    pub fn ranges(self) -> Ranges {
        let reader = if self.compressed {
            RangeReader::Compressed {
                file: self.file,
                decoder: None,
            }
        } else {
            RangeReader::Plain {
                reader: BufReader::with_capacity(PLAIN_READ_BUF, self.file),
                pos: None,
            }
        };
        Ranges { reader }
    }
}

type Decoder = BufReader<zstd::stream::read::Decoder<'static, BufReader<File>>>;

const PLAIN_READ_BUF: usize = 64 * 1024;

enum RangeReader {
    Plain {
        reader: BufReader<File>,
        pos: Option<u64>,
    },
    Compressed {
        file: File,
        decoder: Option<(u64, Decoder)>,
    },
}

/// Reads record ranges of one source. A compressed source is decoded forward
/// once for ranges in increasing order; a range behind the decoder restarts it
/// from the first frame. A plain source uses a 64 KiB `BufReader` so
/// sequential reads reuse buffered bytes and `read_exact` handles short reads
/// and `Interrupted` retries.
pub struct Ranges {
    reader: RangeReader,
}

impl Ranges {
    pub fn is_compressed(&self) -> bool {
        matches!(self.reader, RangeReader::Compressed { .. })
    }

    pub fn invalidate_plain_buf(&mut self) {
        if let RangeReader::Plain { pos, .. } = &mut self.reader {
            *pos = None;
        }
    }

    pub fn read_exact_at(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        match &mut self.reader {
            RangeReader::Plain { reader, pos } => {
                // Clear `pos` before seeking or reading so an I/O error leaves
                // no cached offset; `SeekFrom::Start` discards `BufReader`'s
                // buffer unconditionally when invalidated or after an error.
                match pos.take() {
                    Some(cur) => reader.seek_relative(offset as i64 - cur as i64)?,
                    None => {
                        reader.seek(SeekFrom::Start(offset))?;
                    }
                }
                reader.read_exact(buf)?;
                *pos = Some(offset + buf.len() as u64);
                Ok(())
            }
            RangeReader::Compressed { file, decoder } => {
                let (position, mut dec) = match decoder.take() {
                    Some((position, dec)) if position <= offset => (position, dec),
                    _ => {
                        let mut cloned = file.try_clone()?;
                        cloned.seek(SeekFrom::Start(0))?;
                        (0, BufReader::new(zstd::stream::read::Decoder::new(cloned)?))
                    }
                };
                skip(&mut dec, offset - position)?;
                dec.read_exact(buf)?;
                *decoder = Some((offset + buf.len() as u64, dec));
                Ok(())
            }
        }
    }
}

fn skip(reader: &mut impl Read, count: u64) -> io::Result<()> {
    let skipped = io::copy(&mut reader.take(count), &mut io::sink())?;
    if skipped < count {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}
