use super::rollups::{DAILY_COUNTS, PROGRAM_COUNTS, add_counts};
use anyhow::Result;
use rusqlite::{Connection, Transaction};

/// The rows other than events that copies are told among by native ID: the
/// table, what `dirty_groups.kind` calls it, and which copy counts first.
const STATED: [(&str, &str, &str); 3] = [
    (
        "request_rows",
        "request",
        "r.finished DESC,coalesce(t.started_at,'9999'),t.path,r.line_no DESC",
    ),
    (
        "error_rows",
        "error",
        "coalesce(t.started_at,'9999'),t.path,r.line_no",
    ),
    (
        "compaction_rows",
        "compaction",
        "coalesce(t.started_at,'9999'),t.path,r.line_no",
    ),
];

/// Creates this connection's tables of the keys whose derived columns a
/// transaction must recompute before it commits, and of the events whose
/// values change.
pub(super) fn create_work_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS dirty_groups(kind TEXT, agent TEXT, native_id BLOB, PRIMARY KEY(kind,agent,native_id)) WITHOUT ROWID;
         CREATE TEMP TABLE IF NOT EXISTS dirty_calls(agent TEXT, session_id TEXT, call_id BLOB, PRIMARY KEY(agent,session_id,call_id)) WITHOUT ROWID;
         CREATE TEMP TABLE IF NOT EXISTS derived_changes(id INTEGER PRIMARY KEY, canonical INTEGER, ok INTEGER, ok_source TEXT, call_event_id INTEGER);",
    )?;
    Ok(())
}

/// Deletes a file that is gone, with everything read from it.
pub(super) fn delete_file(tx: &Transaction<'_>, id: i64) -> Result<()> {
    let transcripts: Vec<i64> = tx
        .prepare_cached("SELECT id FROM transcripts WHERE file_id=?")?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for transcript in transcripts {
        release(tx, transcript, 0)?;
    }
    tx.execute("DELETE FROM files WHERE id=?", [id])?;
    Ok(())
}

pub(super) fn delete_transcript(tx: &Transaction<'_>, id: i64) -> Result<()> {
    release(tx, id, 0)?;
    tx.prepare_cached(
        "UPDATE files SET records_indexed=records_indexed-
         (SELECT count(*) FROM records WHERE transcript_id=?1)
         WHERE id=(SELECT file_id FROM transcripts WHERE id=?1)",
    )?
    .execute([id])?;
    tx.prepare_cached("DELETE FROM transcripts WHERE id=?")?
        .execute([id])?;
    settle(tx, None)
}

/// Deletes what a transcript's records from `line` on gave. Events go last:
/// SQLite writes out the full-text index's pending changes whenever a
/// statement that can fail halfway starts, and the single-row inserts that
/// follow start none. Rule: docs/formats.md `record_comparison`.
pub(super) fn delete_from(tx: &Transaction<'_>, id: i64, line: u64) -> Result<()> {
    let line = line as i64;
    release(tx, id, line)?;
    let whole = tx
        .prepare_cached(
            "SELECT NOT EXISTS(SELECT 1 FROM records WHERE transcript_id=? AND line_no<?)",
        )?
        .query_row([id, line], |r| r.get(0))?;
    if whole {
        for table in [DAILY_COUNTS.table, PROGRAM_COUNTS.table] {
            tx.prepare_cached(&format!("DELETE FROM {table} WHERE transcript_id=?"))?
                .execute([id])?;
        }
    } else {
        add_counts(tx, -1, "e.transcript_id=? AND e.line_no>=?", [id, line])?;
    }
    for table in [
        "request_rows",
        "error_rows",
        "compaction_rows",
        "records",
        "event_rows",
    ] {
        tx.prepare_cached(&format!(
            "DELETE FROM {table} WHERE transcript_id=? AND line_no>=?"
        ))?
        .execute([id, line])?;
    }
    Ok(())
}

/// Notes that a transcript's rows from `line` on are about to go: for the
/// cursors that have yet to read it, and for what rows that stay shared with
/// them.
fn release(tx: &Transaction<'_>, id: i64, line: i64) -> Result<()> {
    // By natural key, before the deletion removes the rows that name the keys.
    mark(tx, id, line)?;
    tx.prepare_cached("INSERT INTO index_changes(transcript_id,last_line) SELECT transcript_id,max(line_no) FROM records WHERE transcript_id=? AND line_no>=? HAVING count(*)>0")?
        .execute([id, line])?;
    // A result that stays contributes the sites of a call that goes to the
    // rollups, so it lets go of the call while the sites can still be
    // subtracted; `settle` pairs it again once the rows are gone.
    tx.prepare_cached("INSERT INTO temp.derived_changes(id,canonical,ok,ok_source,call_event_id) SELECT r.id,r.canonical,r.ok,r.ok_source,NULL FROM event_rows c JOIN event_rows r ON r.call_event_id=c.id WHERE c.transcript_id=?1 AND c.line_no>=?2 AND c.kind IN ('tool_call','server_tool_call') AND NOT (r.transcript_id=?1 AND r.line_no>=?2)")?
        .execute([id, line])?;
    apply_changes(tx, None)
}

/// Marks the native groups and call keys of a transcript's rows from `line`
/// on, whose derived columns `settle` recomputes. Each statement starts at
/// those rows with `CROSS JOIN`: under the statistics of a large history
/// SQLite otherwise reads every session's events to find them. Rule:
/// docs/formats.md `derived_work`.
pub(super) fn mark(tx: &Transaction<'_>, id: i64, line: i64) -> Result<()> {
    let stated = STATED.map(|(table, kind, _)| (table, format!("'{kind}'")));
    for (table, kind) in [("event_rows", "r.kind".into())].into_iter().chain(stated) {
        tx.prepare_cached(&format!("INSERT OR IGNORE INTO temp.dirty_groups SELECT {kind},t.agent,r.native_id FROM {table} r CROSS JOIN transcripts t ON t.id=r.transcript_id WHERE r.transcript_id=? AND r.line_no>=? AND r.native_id IS NOT NULL"))?
            .execute([id, line])?;
    }
    tx.prepare_cached("INSERT OR IGNORE INTO temp.dirty_calls SELECT t.agent,t.session_id,r.call_id FROM event_rows r CROSS JOIN transcripts t ON t.id=r.transcript_id WHERE r.transcript_id=? AND r.line_no>=? AND r.call_id IS NOT NULL AND r.kind IN ('tool_call','server_tool_call','tool_result')")?
        .execute([id, line])?;
    Ok(())
}

/// Recomputes the derived columns of every key a transaction marked from the
/// rows it is about to commit, and moves the rollup contribution of each event
/// before `first`, the transaction's first inserted one, whose values change;
/// the transaction adds its own events afterwards. Which record of a request
/// counts contributes to no rollup. Rules: docs/formats.md `canonical_first_copy`,
/// `call_outcome_evidence`, `call_pairing`, `usage_snapshot`, `derived_facts`, and `daily_counts`.
pub(super) fn settle(tx: &Transaction<'_>, first: Option<i64>) -> Result<()> {
    // Each statement starts at the marked keys and reaches rows by ID. Rule:
    // docs/formats.md `derived_work`.
    for statement in [
        "WITH w AS MATERIALIZED (SELECT r.id,r.canonical,row_number() OVER (
            PARTITION BY d.kind,d.agent,d.native_id ORDER BY coalesce(t.started_at,'9999'),t.path,r.line_no,r.ordinal)=1 AS winner
          FROM temp.dirty_groups d CROSS JOIN event_rows r CROSS JOIN transcripts t
          WHERE r.native_id=d.native_id AND r.kind=d.kind AND t.id=r.transcript_id AND t.agent=d.agent)
         INSERT INTO temp.derived_changes(id,canonical,ok,ok_source,call_event_id)
          SELECT r.id,w.winner,r.ok,r.ok_source,r.call_event_id FROM w CROSS JOIN event_rows r
          WHERE w.canonical<>w.winner AND r.id=w.id",
        // A failed result decides before a successful one, and among equal
        // ones the surest evidence names the source: `min` picks that result,
        // whose columns SQLite then returns beside it.
        "WITH o AS MATERIALIZED (SELECT d.agent,d.session_id,d.call_id,r.ok,coalesce(r.ok_source,'none') AS source,
           min(r.ok*32+instr('flag exit_code text default',r.ok_source))
          FROM temp.dirty_calls d LEFT JOIN event_rows r ON r.call_id=d.call_id AND r.kind='tool_result'
           AND r.transcript_id IN (SELECT id FROM transcripts WHERE agent=d.agent AND session_id=d.session_id)
          GROUP BY d.agent,d.session_id,d.call_id)
         INSERT INTO temp.derived_changes(id,canonical,ok,ok_source,call_event_id)
          SELECT c.id,c.canonical,o.ok,o.source,NULL FROM o CROSS JOIN event_rows c CROSS JOIN transcripts t
          WHERE c.call_id=o.call_id AND c.kind='tool_call' AND t.id=c.transcript_id
           AND t.agent=o.agent AND t.session_id=o.session_id
           AND (c.ok IS NOT o.ok OR c.ok_source IS NOT o.source)
          ON CONFLICT(id) DO UPDATE SET ok=excluded.ok,ok_source=excluded.ok_source",
        "WITH p AS MATERIALIZED (SELECT d.agent,d.session_id,d.call_id,(
           SELECT c.id FROM event_rows c JOIN transcripts t ON t.id=c.transcript_id
           WHERE c.call_id=d.call_id AND c.kind IN ('tool_call','server_tool_call')
            AND t.agent=d.agent AND t.session_id=d.session_id
           ORDER BY t.path,c.line_no,c.ordinal LIMIT 1) AS call
          FROM temp.dirty_calls d)
         INSERT INTO temp.derived_changes(id,canonical,ok,ok_source,call_event_id)
          SELECT r.id,r.canonical,r.ok,r.ok_source,p.call FROM p CROSS JOIN event_rows r CROSS JOIN transcripts t
          WHERE r.call_id=p.call_id AND r.kind='tool_result' AND t.id=r.transcript_id
           AND t.agent=p.agent AND t.session_id=p.session_id AND r.call_event_id IS NOT p.call
          ON CONFLICT(id) DO UPDATE SET call_event_id=excluded.call_event_id",
    ] {
        tx.prepare_cached(statement)?.execute([])?;
    }
    for (table, kind, order) in STATED {
        tx.prepare_cached(&format!(
            "WITH w AS MATERIALIZED (SELECT r.transcript_id,r.line_no,r.canonical,row_number() OVER (
               PARTITION BY d.agent,d.native_id ORDER BY {order})=1 AS winner
              FROM temp.dirty_groups d CROSS JOIN {table} r CROSS JOIN transcripts t
              WHERE d.kind='{kind}' AND r.native_id=d.native_id AND t.id=r.transcript_id AND t.agent=d.agent)
             UPDATE {table} SET canonical=NOT canonical
              WHERE (transcript_id,line_no) IN (SELECT transcript_id,line_no FROM w WHERE canonical<>winner)"
        ))?
        .execute([])?;
    }
    apply_changes(tx, first)?;
    for table in ["dirty_groups", "dirty_calls"] {
        tx.prepare_cached(&format!("DELETE FROM temp.{table}"))?
            .execute([])?;
    }
    Ok(())
}

/// Stores the derived values in `temp.derived_changes`, moving the rollup
/// contribution of each changed event before `first` from its old values to
/// its new ones; events from `first` on are not counted yet.
fn apply_changes(tx: &Transaction<'_>, first: Option<i64>) -> Result<()> {
    let changed = "e.id IN (SELECT id FROM temp.derived_changes WHERE id<?)";
    let before = [first.unwrap_or(i64::MAX)];
    add_counts(tx, -1, changed, before)?;
    tx.prepare_cached(
        "UPDATE event_rows SET (canonical,ok,ok_source,call_event_id)=(
           SELECT canonical,ok,ok_source,call_event_id FROM temp.derived_changes c WHERE c.id=event_rows.id)
          WHERE id IN (SELECT id FROM temp.derived_changes)",
    )?
    .execute([])?;
    add_counts(tx, 1, changed, before)?;
    tx.prepare_cached("DELETE FROM temp.derived_changes")?
        .execute([])?;
    Ok(())
}
