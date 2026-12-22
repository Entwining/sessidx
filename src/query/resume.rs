use super::page::{CURSOR_MISMATCH, Position};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Where the next page of a query starts, and what the index held when its
/// first page was read. Rule: docs/formats.md `cursor_bound`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continuation {
    /// The highest event and change IDs then.
    pub events: i64,
    pub changes: i64,
    pub at: Position,
    /// The transcripts that follow the one at `at` in the session a query
    /// reads; absent from a query that reads what its filters select by ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<Part>,
}

/// Where the text at a page's start goes on, when the page before printed the
/// beginning, and the digest of its record, so that parts of two versions are
/// never joined.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub offset: usize,
    pub digest: String,
}

impl Continuation {
    /// The transcripts of the session that later pages still read.
    pub(super) fn session(&self) -> Vec<i64> {
        let then = self.then.iter().flatten();
        [self.at.0].iter().chain(then).copied().collect()
    }

    /// The first line that later pages read of a transcript, if any.
    fn first_line(&self, transcript: i64) -> Option<i64> {
        let (at, line, _) = self.at;
        let unread = match self.then {
            Some(_) => self.session().contains(&transcript),
            None => transcript >= at,
        };
        unread.then_some(if transcript == at { line } else { 0 })
    }
}

/// How far the pages of one query read each transcript. A later page ends
/// where the first one would have: events added since are left out, and a
/// record that was replaced is read as it is now.
pub(super) struct Reach {
    events: i64,
    changes: i64,
    last: HashMap<i64, i64>,
}

impl Reach {
    /// Fails when `from` cannot go on: a transcript it has yet to read was
    /// deleted or ends before its bound, or the record it is in the middle of
    /// is another one now.
    pub(super) fn new(db: &Connection, from: Option<&Continuation>) -> Result<Self> {
        let highest = |table: &str| -> Result<i64> {
            Ok(db.query_row(
                &format!("SELECT coalesce(max(id),0) FROM {table}"),
                [],
                |r| r.get(0),
            )?)
        };
        let changes = highest("index_changes")?;
        let Some(from) = from else {
            return Ok(Self {
                events: highest("event_rows")?,
                changes,
                last: HashMap::new(),
            });
        };
        let (transcript, line, ordinal) = from.at;
        anyhow::ensure!(
            [from.events, from.changes, transcript, line, ordinal]
                .iter()
                .all(|n| *n >= 0)
                && from.changes <= changes,
            CURSOR_MISMATCH
        );
        if let Some(part) = &from.part {
            same_record(db, from.at, part)?;
        }
        let mut last = HashMap::new();
        let mut changed = db.prepare_cached(
            "SELECT c.transcript_id,c.last_line,min(c.id),(SELECT max(r.line_no) FROM records r WHERE r.transcript_id=c.transcript_id)
             FROM index_changes c WHERE c.id>? GROUP BY c.transcript_id",
        )?;
        let mut rows = changed.query([from.changes])?;
        while let Some(row) = rows.next()? {
            let (transcript, bound): (i64, i64) = (row.get(0)?, row.get(1)?);
            let end: Option<i64> = row.get(3)?;
            anyhow::ensure!(
                from.first_line(transcript).is_none_or(|line| line > bound)
                    || end.is_some_and(|end| end >= bound),
                CURSOR_MISMATCH
            );
            last.insert(transcript, bound);
        }
        // Without the `+`, SQLite would read a whole index in the order of its groups.
        let mut grown = db.prepare_cached(
            "SELECT transcript_id,min(line_no) FROM event_rows WHERE id>? GROUP BY +transcript_id",
        )?;
        let mut rows = grown.query([from.events])?;
        while let Some(row) = rows.next()? {
            last.entry(row.get(0)?).or_insert(row.get::<_, i64>(1)? - 1);
        }
        Ok(Self {
            events: from.events,
            changes: from.changes,
            last,
        })
    }

    /// The last line that the query reads of a transcript.
    pub(super) fn of(&self, transcript: i64) -> i64 {
        self.last.get(&transcript).copied().unwrap_or(i64::MAX)
    }

    /// The continuation of a page that ended before `at`, or at `offset` in
    /// its text, in a query that reads the transcripts of `session` or, with
    /// none, all by ID.
    pub(super) fn go_on(
        &self,
        db: &Connection,
        session: Option<&[i64]>,
        at: Position,
        offset: Option<usize>,
    ) -> Result<Continuation> {
        let then = session.map(|session| {
            let follow = session.iter().skip_while(|t| **t != at.0).skip(1);
            follow.copied().collect()
        });
        let part = match offset {
            Some(offset) => Some(Part {
                offset,
                digest: digest(db, at)?.context("a record shown in part has no row")?,
            }),
            None => None,
        };
        Ok(Continuation {
            events: self.events,
            changes: self.changes,
            at,
            then,
            part,
        })
    }
}

fn digest(db: &Connection, (transcript, line, _): Position) -> Result<Option<String>> {
    Ok(db
        .prepare_cached("SELECT hex(digest) FROM records WHERE transcript_id=? AND line_no=?")?
        .query_row([transcript, line], |r| r.get(0))
        .optional()?)
}

/// Fails unless the record that `part` continues is still the one its earlier
/// parts are of.
fn same_record(db: &Connection, at: Position, part: &Part) -> Result<()> {
    if digest(db, at)?.as_ref() == Some(&part.digest) {
        return Ok(());
    }
    let path: Option<String> = db
        .prepare_cached("SELECT path FROM transcripts WHERE id=?")?
        .query_row([at.0], |r| r.get(0))
        .optional()?;
    let line = at.1;
    match path {
        Some(path) => anyhow::bail!(
            "{path}:{line} changed since its last part was shown, so another part would not continue it; show {path}:{line} without --cursor"
        ),
        None => anyhow::bail!(CURSOR_MISMATCH),
    }
}
