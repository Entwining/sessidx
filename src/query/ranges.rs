#[cfg(test)]
mod tests;

use crate::{
    adapters::{self, Find},
    archive::{REPLACED, Reader},
    clone::{self, Refused},
    normalize::sha256,
    redaction::redact_value,
    sources::Status,
};
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::Value as Json;
use std::{
    collections::HashMap,
    fs::Metadata,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

/// Cache database failures too, so a page never retries a failed snapshot.
pub(super) struct Shared {
    index: String,
    deadline: Instant,
    opened: HashMap<String, Result<Connection, String>>,
    packs: HashMap<i64, IndexedPack>,
    held: Option<(i64, Files)>,
}

pub(super) type IndexedPack = (PathBuf, [u8; 32]);

pub(super) struct Files {
    pack: IndexedPack,
    reader: Result<Reader, String>,
    manifest: Option<Result<[u8; 32]>>,
}

impl Files {
    pub fn open(pack: IndexedPack) -> Self {
        Self {
            reader: Reader::open(&pack.0).map_err(|e| e.root_cause().to_string()),
            pack,
            manifest: None,
        }
    }

    pub fn decodes(&self) -> usize {
        self.reader.as_ref().map_or(0, |reader| reader.decodes)
    }

    /// Rule: docs/formats.md `source_read`.
    pub fn record(&mut self, start: u64, length: u64, digest: [u8; 8]) -> Result<&[u8]> {
        let (path, expected) = &self.pack;
        let damaged = |reason| unreadable_pack(path, Status::Unreadable, reason);
        let reader = self.reader.as_mut().map_err(|e| damaged(e.clone()))?;
        let (reader, record) = reader.slice(start..start + length);
        let short = match record {
            Ok(record) if sha256(record) == digest => return Ok(record),
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Some(e),
            Err(e) => return Err(damaged(e.to_string())),
        };
        let hash = self.manifest.get_or_insert_with(|| reader.manifest_hash());
        let hash = hash.as_ref().map_err(|e| damaged(e.to_string()))?;
        if hash != expected {
            return Err(unreadable_pack(path, Status::Missing, REPLACED.into()));
        }
        if let Some(e) = short {
            return Err(damaged(e.to_string()));
        }
        bail!(
            "cannot read the pack {}: it does not hold the record where the index says; run sessidx index --full",
            path.display()
        )
    }
}

/// Why a record could not be read when the cause is the whole source, which the
/// answer then names. It stays the type of the error until
/// [`super::Coverage::unavailable`] takes it. Rule: docs/formats.md
/// `source_read`.
#[derive(Debug)]
pub(super) struct Unreadable {
    pub file: PathBuf,
    pub status: Status,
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

pub(super) fn unreadable_pack(path: &Path, status: Status, reason: String) -> anyhow::Error {
    let message = format!(
        "cannot read the pack {}: {reason}; put it back, or put a sound copy in its place, and run this again",
        path.display()
    );
    let file = path.to_owned();
    anyhow::Error::from(Unreadable {
        file,
        status,
        reason,
        message,
    })
}

/// Where a log lies in a pack: the pack, and its offset in it once decoded.
pub(super) type Packed = (i64, u64);

impl Shared {
    pub fn new(index: &Connection, deadline: Instant) -> Result<Self> {
        let packs = index
            .prepare_cached("SELECT id,path,manifest_hash FROM packs")?
            .query_map([], |r| {
                let path = r.get::<_, String>(1)?.into();
                Ok((r.get(0)?, (path, r.get(2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            index: index.path().unwrap_or_default().to_owned(),
            deadline,
            opened: HashMap::new(),
            packs,
            held: None,
        })
    }

    pub fn pack(&self, pack: i64) -> Result<&IndexedPack> {
        self.packs.get(&pack).context("unknown pack")
    }

    pub fn read_packed(
        &mut self,
        (pack, start): Packed,
        offset: u64,
        length: u64,
        digest: [u8; 8],
    ) -> Result<Vec<u8>> {
        if self.held.as_ref().is_none_or(|(id, _)| *id != pack) {
            // Release the frame buffer before opening the next pack.
            self.held = None;
            self.held = Some((pack, Files::open(self.pack(pack)?.clone())));
        }
        let (_, files) = self.held.as_mut().context("just read")?;
        Ok(files.record(start + offset, length, digest)?.to_vec())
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
                    status: Status::Unreadable,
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

/// The last opened file, as its path named it at the last [`Log::check`].
pub(super) struct CachedSource {
    path: String,
    disk: PathBuf,
    identity: (u64, u64),
    stamp: Stamp,
    length: u64,
    ranges: crate::source::Ranges,
}

impl CachedSource {
    fn metadata(&self, roots: &[crate::discovery::Root]) -> std::io::Result<Metadata> {
        let meta = self.disk.symlink_metadata()?;
        if meta.is_symlink() && roots.iter().any(|root| root.path == self.disk) {
            return self.disk.metadata();
        }
        Ok(meta)
    }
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
    pub roots: &'a [crate::discovery::Root],
    pub path: &'a str,
    pub expected: (u64, u64),
    pub source: &'a mut Option<CachedSource>,
}

impl Log<'_> {
    /// Compares what the path names now with the index, and opens it unless it
    /// is open.
    pub fn check(&mut self) -> Result<()> {
        let path = Path::new(self.path);
        if let Some(cached) = self.source
            && (cached.path.as_str(), cached.identity) == (self.path, self.expected)
            && let Ok(named) = cached.metadata(self.roots)
            && (named.dev(), named.ino()) == self.expected
        {
            cached.length = named.len();
            let stamp = meta_stamp(&named);
            if cached.stamp != stamp {
                cached.ranges.invalidate_plain_buf();
                cached.stamp = stamp;
            }
            return Ok(());
        }
        let (opened, disk) = crate::discovery::open_log(path, self.roots)
            .and_then(|source| source.ok_or(std::io::ErrorKind::NotFound.into()))
            .context("source unreadable; run sessidx index")?;
        let identity = (opened.meta.dev(), opened.meta.ino());
        anyhow::ensure!(
            identity == self.expected,
            "source replaced; run sessidx index"
        );
        *self.source = Some(CachedSource {
            path: self.path.to_owned(),
            disk,
            identity,
            stamp: meta_stamp(&opened.meta),
            length: opened.meta.len(),
            ranges: opened.ranges(),
        });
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
        self.source.as_ref().is_some_and(|then| {
            then.metadata(self.roots).is_ok_and(|now| {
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
