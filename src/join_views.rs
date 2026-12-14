//! Dual access to the public views that join `sessions`. Rule: docs/formats.md
//! `sql_join_views`.
//!
//! SQLite cannot flatten a join into the right side of a `LEFT JOIN`, so there
//! it materializes such a view whole, every event joined with its session,
//! before the join can probe it. Each of these views defines its other
//! columns in a `_base` view of one table, which does flatten there. For a
//! statement whose plan materializes one of them, `sql` defines a temporary
//! view of the same name over the `_base` view that reads the session's
//! columns through subqueries on `file_id`, and keeps it only when the plan
//! it gives materializes none of these views, keeps the `sessions` index
//! searches the original made outside its materializations, and makes no
//! more whole reads and searches that no equality narrows, such as one for a
//! range of times, than the original made outside them.

use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashSet;

/// The views that join `sessions` and have a `_base` view.
const VIEWS: [&str; 4] = ["events", "canonical_events", "call_outcomes", "requests"];

const SAVEPOINT: &str = "join_views";

/// One step of `EXPLAIN QUERY PLAN`.
#[derive(Debug)]
pub struct Step {
    id: i64,
    parent: i64,
    pub detail: String,
}

impl Step {
    /// The table, index, or subquery a loop step reads, as the plan names it:
    /// the innermost alias of a view's table, so a `_base` view's tables read
    /// alike whichever definition holds them.
    pub(crate) fn source(&self) -> Option<&str> {
        let rest = self
            .detail
            .strip_prefix("SCAN ")
            .or_else(|| self.detail.strip_prefix("SEARCH "))?;
        rest.split(' ').next()
    }

    /// A read of every row of a table or index: a scan, or building an
    /// automatic index. Scans of `fts` and of a constant row count too, alike
    /// in both plans, since neither definition holds them.
    fn reads_whole(&self) -> bool {
        self.detail.starts_with("SCAN ") || self.automatic()
    }

    fn automatic(&self) -> bool {
        self.detail.contains(" USING AUTOMATIC ")
    }

    /// A search that no equality narrows, such as one for a range of times,
    /// which reads more as the history grows, as a whole read does. A plan
    /// shows an equality with a constant as it shows one bound to an outer
    /// row, so both narrow a search.
    fn unkeyed(&self) -> bool {
        self.detail.starts_with("SEARCH ") && !self.detail.contains("=?")
    }

    /// A search of `sessions` by session ID or path, which the swapped
    /// definition reads through a subquery that no index serves.
    fn searches_sessions(&self) -> bool {
        self.detail.starts_with("SEARCH ")
            && [" INDEX sessions_id ", " INDEX sessions_path "]
                .into_iter()
                .any(|index| self.detail.contains(index))
    }

    /// What a loop step reads, in the caller's terms: a view by the alias
    /// prefix its own tables carry, or the table or alias the plan names.
    pub(crate) fn relation(&self) -> String {
        let source = self.source().unwrap_or_default();
        match VIEWS.into_iter().find(|view| {
            source
                .strip_prefix(view)
                .is_some_and(|rest| rest.starts_with('_'))
        }) {
            Some(view) if source.ends_with("_session") => {
                format!("every session's rows of `{view}`")
            }
            Some(view) => format!("every row of `{view}`"),
            None => format!("every row of `{source}`"),
        }
    }

    /// A loop of the statement's outermost query, not of a subquery, a
    /// CTE, or a materialization.
    pub(crate) fn is_outermost(&self) -> bool {
        self.parent == 0
    }

    /// A scan of a table or index, not of the full-text index or of a
    /// constant row.
    pub(crate) fn scans_whole(&self) -> bool {
        self.detail.starts_with("SCAN ")
            && !self.detail.starts_with("SCAN CONSTANT ROW")
            && !self.detail.contains(" VIRTUAL TABLE ")
    }

    /// A read of an event's stored text, which each view names with an
    /// alias ending in `_text`, for `text` and `text_truncated` alike.
    pub(crate) fn reads_text(&self) -> bool {
        self.source()
            .is_some_and(|source| source.ends_with("_text") || source == "event_texts")
    }

    /// A read of the other records of a message that `canonical_events`
    /// joins into one text.
    pub(crate) fn rebuilds_text(&self) -> bool {
        self.source() == Some("canonical_events_fragment")
    }

    /// A plan spells a view as the statement does, and SQLite matches names
    /// ignoring ASCII case.
    fn materializes(&self, view: &str) -> bool {
        ["MATERIALIZE ", "CO-ROUTINE "].into_iter().any(|prefix| {
            self.detail
                .strip_prefix(prefix)
                .is_some_and(|name| name.eq_ignore_ascii_case(view))
        })
    }
}

/// The steps that materialize one of the views that join `sessions`, with
/// the view.
pub fn materialized_views(plan: &[Step]) -> Vec<(&'static str, &Step)> {
    plan.iter()
        .filter_map(|step| {
            VIEWS
                .into_iter()
                .find(|view| step.materializes(view))
                .map(|view| (view, step))
        })
        .collect()
}

/// The plan SQLite chooses for `sql`, whose parameters stay unbound: the
/// connection's QPSG makes the plan independent of bound values.
pub fn query_plan(db: &Connection, sql: &str) -> rusqlite::Result<Vec<Step>> {
    db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
        .raw_query()
        .mapped(|r| {
            Ok(Step {
                id: r.get(0)?,
                parent: r.get(1)?,
                detail: r.get(3)?,
            })
        })
        .collect()
}

/// Defines the views `sql`'s plan materializes over their `_base` views
/// inside a savepoint, and returns whether it kept them; `restore` removes
/// kept definitions. A definition `begin_snapshot` installed for a busy
/// upgrade is replaced and comes back with `restore`.
pub fn substitute(db: &Connection, sql: &str) -> Result<bool> {
    let before = query_plan(db, sql)?;
    let views: Vec<&str> = VIEWS
        .into_iter()
        .filter(|view| before.iter().any(|step| step.materializes(view)))
        .collect();
    if views.is_empty() {
        return Ok(false);
    }
    db.execute_batch(&format!("SAVEPOINT {SAVEPOINT};"))?;
    let kept = define(db, &views).and_then(|()| Ok(no_worse(&before, &query_plan(db, sql)?)));
    if !matches!(kept, Ok(true)) {
        restore(db)?;
    }
    kept
}

/// Returns the views `substitute` kept to the definitions they had before.
pub fn restore(db: &Connection) -> Result<()> {
    db.execute_batch(&format!("ROLLBACK TO {SAVEPOINT}; RELEASE {SAVEPOINT};"))?;
    Ok(())
}

/// Creates `views` over their `_base` views. The caller's SQL runs only with
/// `query_only` on, so it is turned off here for these statements alone.
fn define(db: &Connection, views: &[&str]) -> Result<()> {
    let sql = views
        .iter()
        .map(|view| definition(db, view))
        .collect::<Result<String>>()?;
    db.execute_batch("PRAGMA query_only=OFF;")?;
    let created = db.execute_batch(&sql);
    db.execute_batch("PRAGMA query_only=ON;")?;
    Ok(created?)
}

/// `view` with its columns in order: those of `{view}_base` as they are, and
/// each other one, a column of the row's session, by subquery. Every event
/// row's file has a session row, which the writer inserts in the same
/// transaction, so the rows equal those of the join.
fn definition(db: &Connection, view: &str) -> Result<String> {
    let columns = |name: &str| -> rusqlite::Result<Vec<String>> {
        db.prepare("SELECT name FROM pragma_table_info(?1)")?
            .query_map([name], |r| r.get(0))?
            .collect()
    };
    let base = columns(&format!("{view}_base"))?;
    let select = columns(view)?
        .iter()
        .map(|column| {
            if base.contains(column) {
                format!("{view}_row.\"{column}\"")
            } else {
                format!(
                    "(SELECT {view}_session.\"{column}\" FROM sessions {view}_session WHERE {view}_session.file_id={view}_row.file_id) AS \"{column}\""
                )
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!(
        "DROP VIEW IF EXISTS temp.\"{view}\"; CREATE TEMP VIEW \"{view}\" AS SELECT {select} FROM \"{view}_base\" {view}_row;"
    ))
}

/// Whether `after` materializes none of the views, keeps the `sessions`
/// index searches `before` made outside its materializations, which the
/// swapped definition turns into subqueries, and makes no more reads that
/// grow with the history than `before` made outside them, apart from its
/// read of each materialization's result. `before`'s materializations are
/// not counted against `after`, because one runs only when the join reaches
/// it, and neither is its read of their results, so the view's reference
/// must become a search an equality narrows.
fn no_worse(before: &[Step], after: &[Step]) -> bool {
    let materializes = |step: &Step| VIEWS.iter().any(|view| step.materializes(view));
    if after.iter().any(materializes) {
        return false;
    }
    let materialized = descendants(before, materializes);
    let outside: Vec<&Step> = before
        .iter()
        .filter(|step| !materialized.contains(&step.id))
        .collect();
    let mut sessions: Vec<&str> = outside
        .iter()
        .filter(|step| step.searches_sessions())
        .map(|step| step.detail.as_str())
        .collect();
    for step in after {
        if let Some(i) = sessions.iter().position(|detail| *detail == step.detail) {
            sessions.swap_remove(i);
        }
    }
    if !sessions.is_empty() {
        return false;
    }
    // Each materialization's result is read whole, by a scan or an automatic
    // index, under whatever alias the statement gives the view, so it is
    // counted by number rather than found by name.
    let results = before
        .iter()
        .filter(|step| materializes(step) && !materialized.contains(&step.parent))
        .count();
    let grows = |step: &&Step| step.reads_whole() || step.unkeyed();
    let original = outside.into_iter().filter(grows).count();
    after.iter().filter(grows).count() + results <= original
}

/// The IDs of steps below a step that `root` selects.
fn descendants(plan: &[Step], root: impl Fn(&Step) -> bool) -> HashSet<i64> {
    let mut ids = HashSet::new();
    for step in plan {
        // A step follows its parent.
        if root(step) || ids.contains(&step.parent) {
            ids.insert(step.id);
        }
    }
    ids
}
