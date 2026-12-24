use crate::{
    adapters::{self, Find},
    archive::Reader,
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
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

/// The sources of a page that hold many sessions, each opened once, also when
/// that fails: a private snapshot per database, and the pack read last with
/// one frame of it decoded.
pub(super) struct Shared {
    index: String,
    deadline: Instant,
    opened: HashMap<String, Result<Connection, String>>,
    packs: HashMap<i64, (PathBuf, Look)>,
    pack: Option<(i64, Result<Reader, String>)>,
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
            pack: None,
        })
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
        let (path, look) = self.packs.get(&pack).context("unknown pack")?;
        if self.pack.as_ref().is_none_or(|(id, _)| *id != pack) {
            // Dropped first, so that two frames are never held.
            self.pack = None;
            let opened = open_known(path, look).map_err(|e| format!("{e:#}"));
            self.pack = Some((pack, opened));
        }
        let (_, reader) = self.pack.as_mut().expect("opened above");
        let mut bytes = Vec::new();
        let read = match reader {
            Ok(reader) => reader
                .range(start + offset, length)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("it is damaged where a record lies ({e})")),
            Err(e) => Err(e.clone()),
        };
        let name = path.display();
        if let Err(reason) = read {
            return Err(Unreadable {
                file: path.clone(),
                message: format!(
                    "cannot read the pack {name}: {reason}; put it back, or put a sound copy in its place, and run this again"
                ),
                reason,
            }
            .into());
        }
        verify(&bytes, digest).map_err(|_| {
            anyhow::anyhow!(
                "cannot read the pack {name}: it does not hold the record where the index says; run sessidx index --full"
            )
        })?;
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

/// Keeps the last opened file with its device, inode, and modification stamp:
/// consecutive rows usually share it. Verified against current path metadata on
/// every range so a mid-query replacement, truncation, or in-place rewrite is
/// never served from stale descriptors or buffered bytes.
pub(super) struct CachedSource {
    identity: (u64, u64),
    stamp: (i64, i64, i64, i64),
    ranges: crate::source::Ranges,
}

fn meta_stamp(meta: &Metadata) -> (i64, i64, i64, i64) {
    (
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

/// Reads and verifies one record's range into `buf` against `expected`
/// `(dev, inode)` and `digest`, checking current path metadata on every call.
pub(super) fn read_verified_into(
    path: &str,
    expected: (u64, u64),
    digest: [u8; 8],
    byte_off: u64,
    byte_len: u64,
    source: &mut Option<CachedSource>,
    buf: &mut Vec<u8>,
) -> Result<()> {
    let named =
        crate::source::metadata(Path::new(path)).context("source unreadable; run sessidx index")?;
    let named_id = (named.dev(), named.ino());
    anyhow::ensure!(named_id == expected, "source replaced; run sessidx index");
    let named_stamp = meta_stamp(&named);
    let cached = match source {
        Some(cached) if cached.identity == named_id => cached,
        _ => {
            let opened = crate::source::open(Path::new(path))
                .context("source unreadable; run sessidx index")?
                .context("source removed; run sessidx index")?;
            let identity = (opened.meta.dev(), opened.meta.ino());
            anyhow::ensure!(identity == expected, "source replaced; run sessidx index");
            let stamp = meta_stamp(&opened.meta);
            source.insert(CachedSource {
                identity,
                stamp,
                ranges: opened.ranges(),
            })
        }
    };
    if !cached.ranges.is_compressed() {
        anyhow::ensure!(
            byte_off
                .checked_add(byte_len)
                .is_some_and(|end| end <= named.len()),
            "source truncated; run sessidx index"
        );
        if cached.stamp != named_stamp {
            cached.ranges.invalidate_plain_buf();
            cached.stamp = named_stamp;
        }
    }
    buf.resize(byte_len as usize, 0);
    cached
        .ranges
        .read_exact_at(buf, byte_off)
        .context("source truncated; run sessidx index")?;
    verify(buf, digest)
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
