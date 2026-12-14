//! What a `sql` statement that ran out of time spent its time on, from the
//! plan that ran and SQLite's counters for the statement. Rule:
//! docs/formats.md `sql_timeout_cause`.

use crate::join_views::{Step, materialized_views};

/// What a statement did before it ended, from SQLite's counters for it.
/// Each counts loop steps over the whole statement, not rows of one step.
#[derive(Clone, Copy, Debug, Default)]
pub struct Work {
    /// Rows stepped through by scans of a whole table or index.
    pub scanned: i64,
    /// Rows stepped through to build automatic indexes, including those a
    /// partial automatic index leaves out.
    pub indexed: i64,
}

impl Work {
    pub fn of(stmt: &rusqlite::Statement) -> Self {
        use rusqlite::StatementStatus;
        let status = |counter| i64::from(stmt.get_status(counter));
        Work {
            scanned: status(StatementStatus::FullscanStep),
            indexed: status(StatementStatus::AutoIndex),
        }
    }
}

/// Steps of whole scans or of building automatic indexes from which the
/// counters alone stand for a cause: on the maintainer's logs every timed-out
/// statement that scanned or indexed whole tables took 360,000 or more, and
/// one that scans every session takes 13,778.
pub const HISTORY: i64 = 100_000;

/// Columns a stored index serves for a join, as an automatic index's key
/// names them.
const INDEXED: [&str; 5] = ["id", "file_id", "ts", "call_event_id", "call_id"];

/// How to keep a condition on a view's session column while letting its
/// rows be searched: a row's session columns are those of the `sessions`
/// row with its `file_id`.
const SESSION_REWRITE: &str = "a condition on a view's session column, such as `x.session_id = d.session_id`, returns the same rows written on `file_id` as `x.file_id IN (SELECT file_id FROM sessions WHERE session_id = d.session_id)`";

/// The causes the plan and the counters support: those the counters confirm,
/// then those only the plan suggests, which say "possibly", each a sentence
/// with a change that returns the same rows; empty when neither points at a
/// step. The counters cover the whole statement, so each names every step
/// that could have done the work.
pub fn causes(plan: &[Step], work: Work) -> Vec<String> {
    let mut causes = Vec::new();
    let automatic: Vec<&Step> = plan
        .iter()
        .filter(|step| step.detail.contains(" USING AUTOMATIC "))
        .collect();
    if !automatic.is_empty() && work.indexed >= HISTORY {
        let keyed = automatic
            .iter()
            .all(|step| key_columns(&step.detail).all(|column| INDEXED.contains(&column)));
        let change = if keyed {
            "they match on columns that stored indexes serve, so SQLite indexes a result it built first, such as a materialized view or subquery".to_owned()
        } else {
            format!(
                "a join on `id`, `file_id`, `ts`, or `call_event_id` uses a stored index; change a join only where the new one pairs the same rows: {SESSION_REWRITE}, and a tool call `c` pairs with its results `r` as `r.call_event_id = c.id`"
            )
        };
        causes.push(format!(
            "SQLite stepped through {} rows to build automatic indexes for joins no stored index serves ({}), counting the rows a partial index leaves out: {change}",
            work.indexed,
            details(&automatic)
        ));
    }
    let scans: Vec<&Step> = plan.iter().filter(|step| step.scans_whole()).collect();
    if !scans.is_empty() && work.scanned >= HISTORY {
        causes.push(format!(
            "it stepped through {} rows of whole scans ({}): bound the scanned relation by an indexed column, such as the question's own `ts` window, `file_id`, or a session's transcripts from `sessions`",
            work.scanned,
            details(&scans)
        ));
    }
    let materialized = materialized_views(plan);
    if let Some((view, _)) = materialized.first() {
        let steps: Vec<&Step> = materialized.iter().map(|(_, step)| *step).collect();
        causes.push(format!(
            "possibly SQLite building every row of `{view}` with its session ({}) before the join can search it, which a plan shows whether or not it ran. It does so for a view that joins `sessions` on the right side of a `LEFT JOIN` that matches on none of `id`, `file_id`, `call_event_id`, and `call_id`, or under an outer `DISTINCT`. These return the same rows: {SESSION_REWRITE}, and an outer `DISTINCT` applied as `WITH r AS MATERIALIZED (the query without it) SELECT DISTINCT … FROM r`",
            details(&steps)
        ));
    }
    if let Some(step) = plan.iter().find(|step| step.rebuilds_text()) {
        causes.push(format!(
            "possibly `canonical_events`, which joins the text of a message written as several records for each row it reads ({}): read its `text` only from rows already narrowed",
            step.detail
        ));
    }
    if let Some(step) = plan
        .iter()
        .find(|step| step.is_outermost() && step.source().is_some() && step.scans_whole())
        && causes.is_empty()
        && work.scanned > 0
    {
        causes.push(format!(
            "possibly the outermost loop, which reads {} ({}) and then what each of those rows joins: narrow that relation by an indexed column, such as the question's own `ts` window, `file_id`, or `id`",
            step.relation(),
            step.detail
        ));
    }
    if !plan.iter().any(|step| step.rebuilds_text())
        && let Some(step) = plan.iter().find(|step| step.reads_text())
    {
        causes.push(format!(
            "possibly each row's `text` or `text_truncated`, read through a subquery ({}), so that a condition on either runs for every row read: narrow the rows by an indexed column first; where whole words are meant, `fts_query` finds them through the index, though only whole tokens and the first 2 KiB of a tool output",
            step.detail
        ));
    }
    causes
}

/// The distinct details of `steps`, in plan order.
fn details(steps: &[&Step]) -> String {
    let mut named: Vec<&str> = Vec::new();
    for step in steps {
        if !named.contains(&step.detail.as_str()) {
            named.push(&step.detail);
        }
    }
    named.join(", ")
}

/// The columns of a search's key, such as `kind` and `tool` in
/// `(kind=? AND tool=?)`.
fn key_columns(detail: &str) -> impl Iterator<Item = &str> {
    detail
        .rsplit_once(" (")
        .map_or("", |(_, key)| key)
        .split(" AND ")
        .filter_map(|term| term.split_once('=').map(|(column, _)| column))
}
