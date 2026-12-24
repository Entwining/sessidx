use super::page::CURSOR_MISMATCH;
use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Where the next page of `grep` starts, and what the index held when its
/// first page was read. Rule: docs/formats.md `cursor_bound`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continuation {
    /// The highest event and change IDs then.
    pub events: i64,
    pub changes: i64,
    /// A transcript and the first line in it still to be read.
    pub at: (i64, i64),
    /// The transcripts that follow the one at `at` in the session a query
    /// reads; absent from a query that reads what its filters select by ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then: Option<Vec<i64>>,
}

impl Continuation {
    /// The transcripts of the session that later pages still read.
    pub(super) fn session(&self) -> Vec<i64> {
        let then = self.then.iter().flatten();
        [self.at.0].iter().chain(then).copied().collect()
    }

    /// The first line that later pages read of a transcript, if any.
    fn first_line(&self, transcript: i64) -> Option<i64> {
        let (at, line) = self.at;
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
    /// deleted or ends before its bound.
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
        let (transcript, line) = from.at;
        anyhow::ensure!(
            [from.events, from.changes, transcript, line]
                .iter()
                .all(|n| *n >= 0)
                && from.changes <= changes,
            CURSOR_MISMATCH
        );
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

    /// The continuation of a page that ended before `at`, in a query that
    /// reads the transcripts of `session` or, with none, all by ID.
    pub(super) fn go_on(&self, session: Option<&[i64]>, at: (i64, i64)) -> Continuation {
        let then = session.map(|session| {
            let follow = session.iter().skip_while(|t| **t != at.0).skip(1);
            follow.copied().collect()
        });
        Continuation {
            events: self.events,
            changes: self.changes,
            at,
            then,
        }
    }
}
