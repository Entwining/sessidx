use super::{
    Role,
    page::{
        Body, COLUMNS, CURSOR_MISMATCH, Coverage, Hit, Incomplete, PAGE_BYTES, Position, Window,
        hit, line_len,
    },
    ranges::{display_range, read_verified_into},
    session_file, unmatched,
};
use crate::{model::name, redaction::redact};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value};

pub fn show(
    db: &Connection,
    target: &str,
    around: usize,
    limit: usize,
    after: Option<Position>,
) -> Result<(Vec<Hit>, Coverage)> {
    show_snapshot(db, target, around, limit, after, None, i64::MAX)
}

struct Target {
    file: i64,
    first: i64,
    last: i64,
    window: Option<Window>,
}

fn resolve_target(db: &Connection, target: &str, around: usize, high_water: i64) -> Result<Target> {
    match target
        .rsplit_once(':')
        .filter(|(_, l)| l.parse::<u64>().is_ok())
    {
        Some((path, line)) => {
            let line = line.parse::<u64>()?;
            let file = db
                .prepare_cached("SELECT file_id FROM sessions WHERE path=?")?
                .query_row([path], |r| r.get::<_, i64>(0))
                .optional()?
                .ok_or_else(|| unmatched(path))?;
            let first = i64::try_from(line.saturating_sub(around as u64).max(1))?;
            let last = line.saturating_add(around as u64).min(i64::MAX as u64) as i64;
            let adjacent = |order: &str, bound: i64| -> Result<Option<String>> {
                let sql = format!(
                    "SELECT line_no FROM user_lines WHERE file_id=? AND id<=? AND {order} LIMIT 1"
                );
                let row = db
                    .prepare_cached(&sql)?
                    .query_row([file, high_water, bound], |r| r.get::<_, i64>(0))
                    .optional()?;
                Ok(row.map(|n| format!("{path}:{n}")))
            };
            let window = Window {
                first_line: first,
                last_line: last,
                last_event_line: db
                    .prepare_cached(
                        "SELECT max(line_no) FROM event_rows WHERE file_id=? AND id<=?",
                    )?
                    .query_row([file, high_water], |r| r.get(0))?,
                previous_user: adjacent("line_no<? ORDER BY line_no DESC", first)?,
                next_user: adjacent("line_no>? ORDER BY line_no", last)?,
            };
            Ok(Target {
                file,
                first,
                last,
                window: Some(window),
            })
        }
        None => Ok(Target {
            file: session_file(db, target)?,
            first: 1,
            last: i64::MAX,
            window: None,
        }),
    }
}

/// Where a page starts: at the first line, after the cursor, or at it when
/// `within` continues a record split across pages. Rule: docs/formats.md
/// `show_seek`.
fn start(
    file: i64,
    first: i64,
    after: Option<Position>,
    within: bool,
) -> Result<(i64, i64, &'static str)> {
    match after {
        Some((after_file, line, ordinal)) => {
            anyhow::ensure!(after_file == file, CURSOR_MISMATCH);
            Ok((line, ordinal, if within { ">=" } else { ">" }))
        }
        None => Ok((first, 0, ">=")),
    }
}

/// The records of one transcript, or of the lines around `path:line`, after
/// `after`, among events up to `high_water`.
pub fn show_snapshot(
    db: &Connection,
    target: &str,
    around: usize,
    limit: usize,
    after: Option<Position>,
    within: Option<usize>,
    high_water: i64,
) -> Result<(Vec<Hit>, Coverage)> {
    let Target {
        file,
        first,
        last,
        window,
    } = resolve_target(db, target, around, high_water)?;
    let (line, ordinal, resume) = start(file, first, after, within.is_some())?;
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {COLUMNS},f.dev,f.inode,e.raw_hash FROM event_rows e
             JOIN sessions s ON s.file_id=e.file_id JOIN files f ON f.id=e.file_id
             WHERE e.file_id=? AND (e.line_no,e.ordinal){resume}(?,?) AND e.line_no<=?
             AND e.id<=? AND e.line_role_first=1 ORDER BY e.line_no,e.ordinal LIMIT ?"
    ))?;
    let rows = stmt.query([file, line, ordinal, last, high_water, (limit + 1) as i64])?;
    let mut source = None;
    let mut bytes = Vec::new();
    page_rows(rows, "record", limit, window, within, |row, item| {
        let mut read = 0;
        item.body = match read_verified_into(
            &item.path,
            (row.get(12)?, row.get(13)?),
            &row.get(14)?,
            item.byte_off,
            item.byte_len,
            &mut source,
            &mut bytes,
        )
        .and_then(|()| {
            read = bytes.len() as u64;
            display_range(&bytes)
        }) {
            Ok(record) => Body::Record { record },
            Err(e) => Body::Unavailable {
                unavailable: redact(&format!("{e:#}")),
            },
        };
        Ok(Some(read))
    })
}

/// The stored redacted messages of one transcript, or of the lines around
/// `path:line`, after `after`, among events up to `high_water`. Reads only
/// indexed `event_texts`, avoiding raw disk reads and `.jsonl.zst` decoding.
/// Rule: docs/formats.md `show_messages`.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors show_snapshot parameters plus the optional role filter"
)]
pub fn show_messages_snapshot(
    db: &Connection,
    target: &str,
    around: usize,
    role: Option<Role>,
    limit: usize,
    after: Option<Position>,
    within: Option<usize>,
    high_water: i64,
) -> Result<(Vec<Hit>, Coverage)> {
    let Target {
        file,
        first,
        last,
        window,
    } = resolve_target(db, target, around, high_water)?;
    let (line, ordinal, resume) = start(file, first, after, within.is_some())?;
    let mut args: Vec<Value> = vec![
        Value::Integer(file),
        Value::Integer(line),
        Value::Integer(ordinal),
        Value::Integer(last),
        Value::Integer(high_water),
    ];
    let role_clause = match role {
        Some(role) => {
            args.push(Value::Text(name(role)));
            "e.role=?"
        }
        None => "e.role IN ('user','assistant')",
    };
    args.push(Value::Integer((limit + 1) as i64));
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {COLUMNS},t.text,t.truncated FROM event_rows e
         JOIN sessions s ON s.file_id=e.file_id
         JOIN event_texts t ON t.event_id=e.id
         WHERE e.file_id=? AND (e.line_no,e.ordinal){resume}(?,?) AND e.line_no<=?
         AND e.id<=? AND e.kind='message' AND {role_clause} AND t.text<>''
         ORDER BY e.line_no,e.ordinal LIMIT ?"
    ))?;
    let rows = stmt.query(params_from_iter(args))?;
    page_rows(rows, "message", limit, window, within, |row, item| {
        item.body = Body::Message {
            text: row.get(12)?,
            truncated: row.get(13)?,
        };
        Ok(None)
    })
}

fn page_rows(
    mut rows: rusqlite::Rows<'_>,
    kind: &str,
    limit: usize,
    window: Option<Window>,
    mut within: Option<usize>,
    mut load: impl FnMut(&rusqlite::Row<'_>, &mut Hit) -> Result<Option<u64>>,
) -> Result<(Vec<Hit>, Coverage)> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut coverage = Coverage {
        window,
        ..Coverage::default()
    };
    let mut used = 0;
    let stopped = loop {
        let Some(row) = rows.next()? else { break None };
        if hits.len() == limit {
            break Some(Incomplete::Limit);
        }
        let mut item = hit(row)?;
        let raw_bytes = load(row, &mut item)?;
        let size = if let Some(offset) = within.take() {
            coverage.within = item.fit(kind, offset)?;
            line_len(&item, kind)
        } else {
            let size = line_len(&item, kind);
            if used + size <= PAGE_BYTES {
                size
            } else if !hits.is_empty() {
                break Some(Incomplete::PageSize);
            } else {
                coverage.within = item.fit(kind, 0)?;
                line_len(&item, kind)
            }
        };
        // Raw reads count the full range. Indexed messages count only the piece displayed.
        coverage.bytes += raw_bytes.unwrap_or(match &item.body {
            Body::Message { text, .. } => text.len() as u64,
            Body::Part { part, .. } => part.len() as u64,
            _ => 0,
        });
        if matches!(item.body, Body::Unavailable { .. }) {
            coverage.unavailable_ranges += 1;
            coverage.incomplete.insert(Incomplete::Unavailable);
        }
        used += size;
        hits.push(item);
        if coverage.within.is_some() {
            break Some(Incomplete::PageSize);
        }
    };
    if let Some(reason) = stopped {
        coverage.incomplete.insert(reason);
        coverage.continuation = hits.last().map(|h| h.position);
    }
    coverage.records = hits.len();
    Ok((hits, coverage))
}
