use super::{
    Role,
    page::{
        Body, COLUMNS, Coverage, Hit, PAGE_BYTES, Position, RECORD_COLUMNS, RECORDS, Window, hit,
        line_len, record,
    },
    ranges::{Databases, display_range, read_verified_into},
    resume::{Continuation, Reach},
    session_transcripts, unmatched,
};
use crate::{model::name, redaction::redact, store::MAX_RECORD};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value};

/// What one page of `show` can hold.
struct Target {
    reach: Reach,
    /// The transcripts in reading order, from the one the page starts in.
    transcripts: Vec<i64>,
    /// The line and ordinal the page starts at. Rule: docs/formats.md
    /// `show_seek`.
    start: (i64, i64),
    /// The line that a `path:line` names, and the records around it.
    named: Option<i64>,
    window: Option<Window>,
}

pub(super) fn reference(target: &str) -> Option<(&str, i64)> {
    target.rsplit_once(':').and_then(|(path, line)| {
        let line = line.parse::<u64>().ok()?;
        Some((path, i64::try_from(line).ok()?))
    })
}

impl Target {
    fn resolve(
        db: &Connection,
        target: &str,
        around: usize,
        from: Option<&Continuation>,
    ) -> Result<Self> {
        let named = reference(target);
        let selected = match named {
            Some((path, _)) => vec![
                db.prepare_cached("SELECT id FROM transcripts WHERE path=?")?
                    .query_row([path], |r| r.get(0))
                    .optional()?
                    .ok_or_else(|| unmatched(path))?,
            ],
            None => session_transcripts(db, target)?,
        };
        let reach = Reach::new(db, from)?;
        let transcripts = from.map_or(selected, Continuation::session);
        let window = match named {
            Some((path, line)) => {
                let transcript = transcripts[0];
                let until = reach.of(transcript);
                Some(window(db, (transcript, path, line), around, until)?)
            }
            None => None,
        };
        let start = match from {
            Some(from) => (from.at.1, from.at.2),
            None => (window.as_ref().map_or(0, |w| w.first_line), 0),
        };
        Ok(Self {
            reach,
            transcripts,
            start,
            named: named.map(|(_, line)| line),
            window,
        })
    }

    /// Each transcript to read, with the place to start at and the last line.
    fn ranges(&self) -> impl Iterator<Item = (i64, (i64, i64), i64)> {
        self.transcripts.iter().enumerate().map(|(n, &transcript)| {
            let start = if n == 0 { self.start } else { (0, 0) };
            let last = match &self.window {
                Some(window) => window.last_line,
                None => self.reach.of(transcript),
            };
            (transcript, start, last)
        })
    }
}

/// The `around` records on each side of a named one, up to the line `until`. A
/// number that no record has is an error, because an empty page would read as
/// an empty record. Rule: docs/formats.md `named_record`.
pub(super) fn window(
    db: &Connection,
    (transcript, path, line): (i64, &str, i64),
    around: usize,
    until: i64,
) -> Result<Window> {
    let records = "FROM records WHERE transcript_id=?1";
    let count = i64::try_from(around.saturating_add(1)).unwrap_or(i64::MAX);
    let (length, lowest, highest, first, last) = db
        .prepare_cached(&format!(
            "SELECT (SELECT byte_len {records} AND line_no=?2),
              (SELECT min(line_no) {records}),(SELECT max(line_no) {records} AND line_no<=?3),
              (SELECT min(line_no) FROM (SELECT line_no {records} AND line_no<=?2 ORDER BY line_no DESC LIMIT ?4)),
              (SELECT max(line_no) FROM (SELECT line_no {records} AND line_no BETWEEN ?2 AND ?3 ORDER BY line_no LIMIT ?4))"
        ))?
        .query_row(params![transcript, line, until, count], |r| {
            <(Option<u64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>::try_from(r)
        })?;
    let (Some(length), Some(highest), Some(first_line), Some(last_line)) =
        (length, highest, first, last)
    else {
        let held = lowest
            .zip(highest)
            .map_or("none".to_owned(), |(lowest, highest)| {
                format!("{lowest} to {highest}")
            });
        anyhow::bail!(
            "no record {line} in {path}; it holds {held}; if its log has more, sessidx index takes them in"
        );
    };
    anyhow::ensure!(
        length <= MAX_RECORD as u64,
        "cannot show {path}:{line}: the record has {length} bytes, more than the {MAX_RECORD} that are read of one"
    );
    // Rule: docs/formats.md `user_neighbors`.
    let user = |bound: &str, line: i64| -> Result<Option<String>> {
        let line = db
            .prepare_cached(&format!(
                "SELECT line_no FROM event_rows WHERE transcript_id=? AND role='user' AND synthetic=0 AND line_no<=? AND {bound} LIMIT 1"
            ))?
            .query_row([transcript, until, line], |r| r.get::<_, i64>(0))
            .optional()?;
        Ok(line.map(|line| format!("{path}:{line}")))
    };
    Ok(Window {
        first_line,
        last_line,
        last_event_line: highest,
        previous_user: user("line_no<? ORDER BY line_no DESC", first_line)?,
        next_user: user("line_no>? ORDER BY line_no", last_line)?,
    })
}

/// A page of `show` being filled. Rule: docs/formats.md `display_page`.
struct Page {
    kind: &'static str,
    limit: usize,
    /// How far earlier pages printed the first text.
    offset: Option<usize>,
    /// Where the next page starts, once this one is full: before a record, or
    /// at an offset in its text.
    next: Option<(Position, Option<usize>)>,
    used: usize,
    hits: Vec<Hit>,
    coverage: Coverage,
}

impl Page {
    fn new(kind: &'static str, limit: usize, from: Option<&Continuation>) -> Self {
        Self {
            kind,
            limit,
            offset: from.and_then(|from| Some(from.part.as_ref()?.offset)),
            next: None,
            used: 0,
            hits: Vec::new(),
            coverage: Coverage::default(),
        }
    }

    /// Adds the next record, for which `read` bytes of its source were read,
    /// or the next message. One that does not fit after others starts the next
    /// page; one that fills a page alone continues inside it.
    fn add(&mut self, mut item: Hit, read: Option<u64>) -> Result<()> {
        let offset = self.offset.take();
        let fits = self.used + line_len(&item, self.kind) <= PAGE_BYTES;
        if self.hits.len() == self.limit || !fits && !self.hits.is_empty() {
            self.next = Some((item.position, None));
            return Ok(());
        }
        if offset.is_some() || !fits {
            let rest = item.fit(self.kind, offset.unwrap_or(0))?;
            self.next = rest.map(|offset| (item.position, Some(offset)));
        }
        self.coverage.records += 1;
        self.coverage.bytes += read.unwrap_or(match &item.body {
            Body::Message { text, .. } | Body::Part { part: text, .. } => text.len() as u64,
            _ => 0,
        });
        if matches!(item.body, Body::Unavailable { .. }) {
            self.coverage.unavailable_ranges += 1;
            self.coverage.incomplete = true;
        }
        self.used += line_len(&item, self.kind);
        self.hits.push(item);
        Ok(())
    }

    fn finish(mut self, db: &Connection, target: Target) -> Result<(Vec<Hit>, Coverage)> {
        if let Some((at, offset)) = self.next {
            let session = Some(&target.transcripts[..]);
            self.coverage.continuation = Some(target.reach.go_on(db, session, at, offset)?);
            self.coverage.incomplete = true;
        }
        self.coverage.window = target.window;
        Ok((self.hits, self.coverage))
    }
}

/// The records of a session, or those around `path:line`, from `from` on. The
/// record that a reference names, or whose beginning an earlier page printed,
/// is shown or is an error. Another one that cannot be read is unavailable in
/// its place, and one that never parsed is passed over. Rules:
/// docs/formats.md `named_record`, `record_rows`.
pub fn show(
    db: &Connection,
    target: &str,
    around: usize,
    limit: usize,
    from: Option<&Continuation>,
) -> Result<(Vec<Hit>, Coverage)> {
    let target = Target::resolve(db, target, around, from)?;
    let mut page = Page::new("record", limit, from);
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {RECORD_COLUMNS},f.dev,f.inode,r.digest,r.byte_off,r.byte_len
         FROM {RECORDS} JOIN files f ON f.id=s.file_id
         WHERE r.transcript_id=? AND r.line_no>=? AND r.line_no<=? AND r.byte_len<={MAX_RECORD}
         ORDER BY r.line_no"
    ))?;
    let mut databases = Databases::new(db, std::time::Instant::now() + crate::BUDGET);
    let mut source = None;
    let mut bytes = Vec::new();
    for (transcript, (line, _), last) in target.ranges() {
        let mut rows = stmt.query([transcript, line, last])?;
        while page.next.is_none()
            && let Some(row) = rows.next()?
        {
            let mut item = record(row)?;
            let needed = page.offset.is_some() || target.named == Some(item.position.1);
            let mut read = 0;
            let shown = if let Some(offset) = row.get(14)? {
                read_verified_into(
                    &item.path,
                    (row.get(11)?, row.get(12)?),
                    row.get(13)?,
                    offset,
                    row.get(15)?,
                    &mut source,
                    &mut bytes,
                )
            } else {
                databases
                    .read(
                        &item.agent,
                        &item.path,
                        item.position.1,
                        row.get(15)?,
                        row.get(13)?,
                    )
                    .map(|data| bytes = data)
            }
            .and_then(|()| {
                read = bytes.len() as u64;
                display_range(&item.agent, &bytes)
            });
            item.body = match shown {
                Ok(Some(record)) => Body::Record { record },
                Ok(None) if !needed => continue,
                Ok(None) => anyhow::bail!(
                    "cannot show {}: the record did not parse, so nothing of it is indexed",
                    item.reference
                ),
                Err(e) if needed => {
                    return Err(e.context(format!("cannot show {}", item.reference)));
                }
                Err(e) => Body::Unavailable {
                    unavailable: redact(&format!("{e:#}")),
                },
            };
            page.add(item, Some(read))?;
        }
    }
    page.coverage.unreadable = databases.unreadable;
    page.finish(db, target)
}

/// The stored redacted messages of a session, or of the records around
/// `path:line`, from `from` on. Reads only the index, avoiding raw disk reads
/// and `.jsonl.zst` decoding. Rule: docs/formats.md `show_messages`.
pub fn show_messages(
    db: &Connection,
    target: &str,
    around: usize,
    role: Option<Role>,
    limit: usize,
    from: Option<&Continuation>,
) -> Result<(Vec<Hit>, Coverage)> {
    let target = Target::resolve(db, target, around, from)?;
    let mut page = Page::new("message", limit, from);
    let (role_clause, role) = match role {
        Some(role) => ("e.role=?", Some(Value::Text(name(role)))),
        None => ("e.role IN ('user','assistant')", None),
    };
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {COLUMNS},t.text,t.truncated FROM event_rows e
         JOIN transcripts s ON s.id=e.transcript_id JOIN event_texts t ON t.event_id=e.id
         WHERE e.transcript_id=? AND (e.line_no,e.ordinal)>=(?,?) AND e.line_no<=?
          AND e.kind='message' AND {role_clause}
         ORDER BY e.line_no,e.ordinal"
    ))?;
    for (transcript, (line, ordinal), last) in target.ranges() {
        let range = [transcript, line, ordinal, last].map(Value::Integer);
        let mut rows = stmt.query(params_from_iter(range.into_iter().chain(role.clone())))?;
        while page.next.is_none()
            && let Some(row) = rows.next()?
        {
            let mut item = hit(row)?;
            item.body = Body::Message {
                text: row.get(10)?,
                truncated: row.get(11)?,
            };
            page.add(item, None)?;
        }
    }
    page.finish(db, target)
}
