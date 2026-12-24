#[cfg(test)]
mod tests;

use crate::{
    adapters::{self, Find},
    archive::{Reader, Table},
    clone::{self, Refused},
    normalize::sha256,
    redaction::redact_value,
    store::{Look, open_known},
};
use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::Value as Json;
use std::{
    collections::HashMap,
    fs::Metadata,
    io::{self, Read},
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

/// The sources of a page that hold many sessions: a private snapshot per
/// database and the frame table of each pack, each made once, also when that
/// fails, and the pack that [`Shared::read_packed`] read last.
pub(super) struct Shared {
    index: String,
    deadline: Instant,
    opened: HashMap<String, Result<Connection, String>>,
    packs: HashMap<i64, (PathBuf, Look)>,
    known: HashMap<i64, Result<KnownPack, String>>,
    reader: Option<Opened>,
}

/// A pack that the index was made from, and where its frames lie. Only a
/// [`reader`](Self::reader) has its file open, so that the open files of a page
/// do not grow with the packs. Rule: docs/formats.md `packed_frames`.
#[derive(Clone)]
pub(super) struct KnownPack {
    pub path: PathBuf,
    look: Look,
    pub table: Table,
}

/// A pack with room for one decoded frame, or why it could not be opened.
pub(super) type Opened = (i64, Result<Reader, String>);

impl KnownPack {
    fn read(path: &Path, look: &Look) -> Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            look: look.clone(),
            table: Table::read(&open_known(path, look)?)?,
        })
    }

    pub fn reader(&self) -> Result<Reader, String> {
        let file = open_known(&self.path, &self.look).map_err(|e| format!("{e:#}"))?;
        Ok(self.table.reader(file))
    }
}

/// Why a record could not be read when the cause is the whole source, which the
/// answer then names. It stays the type of the error until
/// [`super::Coverage::unavailable`] takes it. Rule: docs/formats.md
/// `source_read`.
#[derive(Debug)]
pub(super) struct Unreadable {
    pub file: PathBuf,
    pub reason: String,
    /// What the record says, with what to do.
    message: String,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Unreadable {}

/// Where a log lies in a pack: the pack, and its offset in it once decoded.
pub(super) type Packed = (i64, u64);

impl Shared {
    pub fn new(index: &Connection, deadline: Instant) -> Result<Self> {
        let packs = index
            .prepare_cached("SELECT id,path,dev,inode,size,stamp FROM packs")?
            .query_map([], |r| {
                let path = PathBuf::from(r.get::<_, String>(1)?);
                Ok((r.get(0)?, (path, Look::read(r, 2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            index: index.path().unwrap_or_default().to_owned(),
            deadline,
            opened: HashMap::new(),
            packs,
            known: HashMap::new(),
            reader: None,
        })
    }

    pub fn known(&mut self, pack: i64) -> Result<&KnownPack> {
        let (path, look) = self.packs.get(&pack).context("unknown pack")?;
        let known = self
            .known
            .entry(pack)
            .or_insert_with(|| KnownPack::read(path, look).map_err(|e| format!("{e:#}")));
        match known {
            Ok(known) => Ok(known),
            Err(reason) => Err(unreadable_pack(path, reason.clone())),
        }
    }

    /// Reads and verifies one record of a log in a pack. Rule: docs/formats.md
    /// `packed_log`.
    pub fn read_packed(
        &mut self,
        (pack, start): Packed,
        offset: u64,
        length: u64,
        digest: [u8; 8],
    ) -> Result<Vec<u8>> {
        // One of another pack is dropped first, so that two frames are never held.
        let held = self.reader.take().filter(|(id, _)| *id == pack);
        let known = self.known(pack)?;
        let path = known.path.clone();
        let held = held.unwrap_or_else(|| (pack, known.reader()));
        let reader = match self.reader.insert(held) {
            (_, Ok(reader)) => reader,
            (_, Err(reason)) => return Err(unreadable_pack(&path, reason.clone())),
        };
        let mut bytes = Vec::new();
        (reader.range(start + offset, length))
            .read_to_end(&mut bytes)
            .map_err(|e| damaged_pack(&path, &e))?;
        intact(&path, &bytes, digest)?;
        Ok(bytes)
    }

    pub fn read(
        &mut self,
        agent: &str,
        path: &str,
        line: i64,
        length: u64,
        digest: [u8; 8],
    ) -> Result<Vec<u8>> {
        let (file, session) = path
            .rsplit_once('#')
            .context("expected a database and session ID")?;
        let Find::Database(source) = adapters::named(agent).context("unknown agent")?.find else {
            anyhow::bail!("expected a database")
        };
        let opened = self.opened.entry(file.to_owned()).or_insert_with(|| {
            clone::open(
                Path::new(file),
                Path::new(&self.index),
                source.tables,
                Some(self.deadline),
            )
            .map(|(db, _)| db)
            .map_err(|error| match error {
                Refused::Gone => "source removed".into(),
                Refused::Busy(e) | Refused::Unreadable(e) | Refused::Lacks { what: e, .. } => e,
            })
        });
        let read = || -> Result<Vec<u8>> {
            let db = opened.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut stmt = db.prepare_cached(source.records)?;
            let mut rows = stmt.query((session, line))?;
            let row = rows.next()?.context("record removed; run sessidx index")?;
            anyhow::ensure!(
                row.get::<_, i64>(0)? == line,
                "record removed; run sessidx index"
            );
            let bytes = row.get_ref(1)?.as_bytes_or_null()?.unwrap_or_default();
            anyhow::ensure!(
                bytes.len() as u64 == length,
                "record changed; run sessidx index"
            );
            verify(bytes, digest)?;
            Ok(bytes.to_vec())
        };
        match read() {
            Err(e) if opened.is_err() || e.is::<rusqlite::Error>() => {
                let reason = format!("{e:#}");
                Err(Unreadable {
                    file: file.into(),
                    message: format!(
                        "unreadable database {file}: {reason}. Make it readable and run sessidx index"
                    ),
                    reason,
                }
                .into())
            }
            result => result,
        }
    }
}

pub(super) fn unreadable_pack(path: &Path, reason: String) -> anyhow::Error {
    let name = path.display();
    Unreadable {
        file: path.to_owned(),
        message: format!(
            "cannot read the pack {name}: {reason}; put it back, or put a sound copy in its place, and run this again"
        ),
        reason,
    }
    .into()
}

fn damaged_pack(path: &Path, error: &io::Error) -> anyhow::Error {
    unreadable_pack(path, format!("it is damaged where a record lies ({error})"))
}

/// What the frame that `pack` holds has of the record that lies in `range`.
/// Rule: docs/formats.md `source_read`.
pub(super) fn held<'a>(
    path: &Path,
    pack: &'a Result<Reader, String>,
    range: Range<u64>,
) -> Result<&'a [u8]> {
    match pack {
        Ok(pack) => pack.held(range).map_err(|e| damaged_pack(path, &e)),
        Err(reason) => Err(unreadable_pack(path, reason.clone())),
    }
}

/// Checks a whole record of a pack against its digest. The frames it lies in
/// were decoded to the checksums at their ends, so what differs is the index.
/// Rule: docs/formats.md `source_read`.
pub(super) fn intact(path: &Path, bytes: &[u8], digest: [u8; 8]) -> Result<()> {
    verify(bytes, digest).map_err(|_| {
        anyhow::anyhow!(
            "cannot read the pack {}: it does not hold the record where the index says; run sessidx index --full",
            path.display()
        )
    })
}

/// The last opened file, as its path named it at the last [`Log::check`].
pub(super) struct CachedSource {
    identity: (u64, u64),
    stamp: Stamp,
    length: u64,
    ranges: crate::source::Ranges,
}

type Stamp = (i64, i64, i64, i64);

fn meta_stamp(meta: &Metadata) -> Stamp {
    (
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

/// When to look at a file whose records are read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Checks {
    /// Before the first and after the last.
    Around,
    Each,
}

/// An agent's own file, of which the index knows the device and inode.
///
/// A record is read right after a [`check`](Self::check), or among others in
/// [`steady`](Self::steady), so that a replacement, truncation, or rewrite in
/// place is never answered from an old descriptor or from buffered bytes. Rule:
/// docs/formats.md `grep_source_check`.
pub(super) struct Log<'a> {
    pub path: &'a str,
    pub expected: (u64, u64),
    pub source: &'a mut Option<CachedSource>,
}

impl Log<'_> {
    /// Compares what the path names now with the index, and opens it unless it
    /// is open.
    pub fn check(&mut self) -> Result<()> {
        let path = Path::new(self.path);
        let named =
            crate::source::metadata(path).context("source unreadable; run sessidx index")?;
        let named_id = (named.dev(), named.ino());
        anyhow::ensure!(
            named_id == self.expected,
            "source replaced; run sessidx index"
        );
        let cached = match self.source {
            Some(cached) if cached.identity == named_id => cached,
            _ => {
                let opened = crate::source::open(path)
                    .context("source unreadable; run sessidx index")?
                    .context("source removed; run sessidx index")?;
                let identity = (opened.meta.dev(), opened.meta.ino());
                anyhow::ensure!(
                    identity == self.expected,
                    "source replaced; run sessidx index"
                );
                self.source.insert(CachedSource {
                    identity,
                    stamp: meta_stamp(&opened.meta),
                    length: 0,
                    ranges: opened.ranges(),
                })
            }
        };
        cached.length = named.len();
        let stamp = meta_stamp(&named);
        if cached.stamp != stamp {
            cached.ranges.invalidate_plain_buf();
            cached.stamp = stamp;
        }
        Ok(())
    }

    /// Has `read` read some of the file with one look at it before and one
    /// after. Unless both see the same, it is asked again, and then to look
    /// before each record, which finds the records that are still there.
    pub fn steady<T>(&mut self, mut read: impl FnMut(&mut Self, Checks) -> T) -> T {
        if self.check().is_ok() {
            let value = read(self, Checks::Around);
            if self.unchanged() {
                return value;
            }
        }
        read(self, Checks::Each)
    }

    /// Whether the path names the file as it was at the last check.
    fn unchanged(&self) -> bool {
        crate::source::metadata(Path::new(self.path)).is_ok_and(|now| {
            self.source.as_ref().is_some_and(|then| {
                (then.identity, then.stamp, then.length)
                    == ((now.dev(), now.ino()), meta_stamp(&now), now.len())
            })
        })
    }

    /// Reads one record's range into `buf` and verifies its `digest`.
    pub fn read(
        &mut self,
        offset: u64,
        length: u64,
        digest: [u8; 8],
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        let source = self.source.as_mut().context("the log was not opened")?;
        anyhow::ensure!(
            source.ranges.is_compressed()
                || offset
                    .checked_add(length)
                    .is_some_and(|end| end <= source.length),
            "source truncated; run sessidx index"
        );
        buf.resize(length as usize, 0);
        source
            .ranges
            .read_exact_at(buf, offset)
            .context("source truncated; run sessidx index")?;
        verify(buf, digest)
    }
}

fn verify(buf: &[u8], digest: [u8; 8]) -> Result<()> {
    anyhow::ensure!(
        sha256(buf) == digest,
        "source range changed; run sessidx index"
    );
    Ok(())
}

/// The redacted record in its verified `bytes`, or `None` for one that did not
/// parse when it was indexed, which `show` and `grep` pass over and
/// `parse_errors` counts. An adapter leaves out blocks it has no use for, so a
/// record that was indexed can still not parse whole. Rule: docs/formats.md
/// `record_rows`.
pub(super) fn display_range(agent: &str, bytes: &[u8]) -> Result<Option<Json>> {
    match serde_json::from_slice(bytes) {
        Ok(mut value) => {
            redact_value(&mut value);
            Ok(Some(value))
        }
        Err(_) if adapters::named(agent).is_some_and(|a| (a.record)(bytes).is_err()) => Ok(None),
        Err(e) => Err(e).context(
            "source record does not parse whole; show without --raw prints its indexed text",
        ),
    }
}
