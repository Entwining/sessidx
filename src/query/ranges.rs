use super::page::Hit;
use crate::store::MAX_RECORD;
use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::{fs::Metadata, os::unix::fs::MetadataExt, path::Path};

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

/// Reads and verifies one indexed range into `buf` against `expected`
/// `(dev, inode)` and `raw_hash`, checking current path metadata on every call.
pub(super) fn read_verified_into(
    path: &str,
    expected: (u64, u64),
    raw_hash: &[u8; 32],
    byte_off: u64,
    byte_len: u64,
    source: &mut Option<CachedSource>,
    buf: &mut Vec<u8>,
) -> Result<()> {
    anyhow::ensure!(
        byte_len <= MAX_RECORD as u64,
        "source record exceeds display limit"
    );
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
    anyhow::ensure!(
        Sha256::digest(&*buf)[..] == *raw_hash,
        "source range changed; run sessidx index"
    );
    Ok(())
}

pub(super) fn read_range(
    db: &Connection,
    item: &Hit,
    source: &mut Option<CachedSource>,
) -> Result<Vec<u8>> {
    let expected: (u64, u64, [u8; 32]) = db
        .prepare_cached(
            "SELECT f.dev,f.inode,r.raw_hash FROM event_rows r JOIN files f ON f.id=r.file_id WHERE r.id=?",
        )?
        .query_row([item.event_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let mut bytes = Vec::with_capacity(item.byte_len.min(MAX_RECORD as u64) as usize);
    read_verified_into(
        &item.path,
        (expected.0, expected.1),
        &expected.2,
        item.byte_off,
        item.byte_len,
        source,
        &mut bytes,
    )?;
    Ok(bytes)
}

pub(super) fn display_range(bytes: &[u8]) -> Result<Json> {
    let mut value: Json =
        serde_json::from_slice(bytes).context("source range changed; run sessidx index")?;
    crate::redaction::redact_value(&mut value);
    Ok(value)
}
