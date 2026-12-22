use super::{
    Role,
    page::{
        Body, COLUMNS, CURSOR_MISMATCH, Coverage, Hit, PAGE_BYTES, Position, Window, hit, line_len,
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
    mut within: Option<usize>,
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
    let mut rows = stmt.query([file, line, ordinal, last, high_water, (limit + 1) as i64])?;
    let mut hits: Vec<Hit> = Vec::new();
    let mut coverage = Coverage {
        window,
        ..Coverage::default()
    };
    let mut source = None;
    let mut used = 0;
    let mut bytes = Vec::new();
    while let Some(row) = rows.next()? {
        if hits.len() == limit {
            coverage.incomplete = true;
            coverage.continuation = hits.last().map(|h| h.position);
            break;
        }
        let mut item = hit(row)?;
        let mut read = 0;
        let unavailable = match read_verified_into(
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
            Ok(record) => {
                item.body = Body::Record { record };
                false
            }
            Err(e) => {
                item.body = Body::Unavailable {
                    unavailable: redact(&format!("{e:#}")),
                };
                true
            }
        };
        let offset = within.take();
        if offset.is_some() || used + line_len(&item, "record") > PAGE_BYTES {
            // A record that does not fit after others starts the next page;
            // one that fills a page alone continues inside it.
            if !hits.is_empty() {
                coverage.incomplete = true;
                coverage.continuation = hits.last().map(|h| h.position);
                break;
            }
            coverage.within = item.fit("record", offset.unwrap_or(0))?;
        }
        coverage.records += 1;
        coverage.bytes += read;
        if unavailable {
            coverage.unavailable_ranges += 1;
            coverage.incomplete = true;
        }
        used += line_len(&item, "record");
        let position = item.position;
        hits.push(item);
        if coverage.within.is_some() {
            coverage.incomplete = true;
            coverage.continuation = Some(position);
            break;
        }
    }
    Ok((hits, coverage))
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
    mut within: Option<usize>,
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
         AND e.id<=? AND e.kind='message' AND {role_clause} AND (t.text<>'' OR t.truncated)
         ORDER BY e.line_no,e.ordinal LIMIT ?"
    ))?;
    let mut rows = stmt.query(params_from_iter(args))?;
    let mut hits: Vec<Hit> = Vec::new();
    let mut coverage = Coverage {
        window,
        ..Coverage::default()
    };
    let mut used = 0;
    while let Some(row) = rows.next()? {
        if hits.len() == limit {
            coverage.incomplete = true;
            coverage.continuation = hits.last().map(|h| h.position);
            break;
        }
        let mut item = hit(row)?;
        let text: String = row.get(12)?;
        let truncated: bool = row.get(13)?;
        item.body = Body::Message { text, truncated };
        let offset = within.take();
        if offset.is_some() || used + line_len(&item, "message") > PAGE_BYTES {
            if !hits.is_empty() {
                coverage.incomplete = true;
                coverage.continuation = hits.last().map(|h| h.position);
                break;
            }
            coverage.within = item.fit("message", offset.unwrap_or(0))?;
        }
        let delivered = match &item.body {
            Body::Message { text, .. } => text.len() as u64,
            Body::Part { part, .. } => part.len() as u64,
            _ => 0,
        };
        coverage.records += 1;
        coverage.bytes += delivered;
        used += line_len(&item, "message");
        let position = item.position;
        hits.push(item);
        if coverage.within.is_some() {
            coverage.incomplete = true;
            coverage.continuation = Some(position);
            break;
        }
    }
    Ok((hits, coverage))
}
