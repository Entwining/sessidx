//! The public views that join `sessions` keep their key probes wherever a
//! query puts them. Rules: docs/formats.md `sql_join_views`.

use crate::common::indexed_files;
use rusqlite::{Connection, types::ValueRef};
use serde_json::{Value, json};
use sessidx::adapters::CODEX;
use sessidx::{counting, join_views, store::Store};
use std::time::Duration;

const RELATIONS: [&str; 4] = ["events", "requests", "commands", "denials"];

/// A column that a query probes a relation, aliased `x`, by: with a value in
/// the fixture, or from the relation `driver`, aliased `d` and narrowed by
/// `filter`, through the join condition `on`.
struct Key {
    column: &'static str,
    value: &'static str,
    driver: &'static str,
    filter: &'static str,
    on: &'static str,
}

const KEYS: [Key; 7] = [
    Key {
        column: "id",
        value: "3",
        driver: "events d",
        filter: "d.transcript_id=1",
        on: "x.id=d.id",
    },
    Key {
        column: "transcript_id",
        value: "1",
        driver: "sessions d",
        filter: "d.session_id='shared-thread'",
        on: "x.transcript_id=d.transcript_id",
    },
    Key {
        column: "call_event_id",
        value: "2",
        driver: "events d",
        filter: "d.transcript_id=1",
        on: "x.call_event_id=d.id",
    },
    Key {
        column: "event_id",
        value: "2",
        driver: "events d",
        filter: "d.transcript_id=1",
        on: "x.event_id=d.id",
    },
    Key {
        column: "request_id",
        value: "1",
        driver: "requests d",
        filter: "d.transcript_id=1",
        on: "x.request_id=d.request_id",
    },
    Key {
        column: "session_id",
        value: "'thread-3'",
        driver: "sessions d",
        filter: "d.transcript_id=3",
        on: "x.session_id=d.session_id",
    },
    Key {
        column: "path",
        value: "'/synthetic/transcript-3.jsonl'",
        driver: "sessions d",
        filter: "d.transcript_id=3",
        on: "x.path=d.path",
    },
];

/// Statements that probe `relation` by `key` in each position SQL allows.
fn positions(relation: &str, key: &Key) -> [(&'static str, String); 6] {
    let Key {
        column,
        value,
        driver,
        filter,
        on,
    } = key;
    [
        (
            "first",
            format!("SELECT x.* FROM {relation} x WHERE x.{column}={value}"),
        ),
        (
            "inner join, left",
            format!("SELECT x.* FROM {relation} x JOIN {driver} ON {on} WHERE {filter}"),
        ),
        (
            "inner join, right",
            format!("SELECT x.* FROM {driver} JOIN {relation} x ON {on} WHERE {filter}"),
        ),
        (
            "left join",
            format!("SELECT x.* FROM {driver} LEFT JOIN {relation} x ON {on} WHERE {filter}"),
        ),
        (
            "in",
            format!(
                "SELECT d.path FROM sessions d WHERE d.transcript_id IN (SELECT x.transcript_id FROM {relation} x WHERE x.{column}={value})"
            ),
        ),
        (
            "cte",
            format!(
                "WITH c AS MATERIALIZED (SELECT x.* FROM {driver} LEFT JOIN {relation} x ON {on} WHERE {filter}) SELECT * FROM c"
            ),
        ),
    ]
}

/// What a plan does with the probed relation.
#[derive(Debug, PartialEq)]
enum Access {
    /// Searches it by the key's index, and reads nothing whole.
    Probe,
    /// Materializes a public view.
    Materialized,
    /// Reads a table, an index, or a subquery result whole.
    Whole,
}

/// The access each cell must keep. The swapped definitions read the columns of
/// the row's transcript, and in `commands` and `denials` of its event, through
/// subqueries, so a join on one of them keeps the materialization.
fn expected(relation: &str, column: &str, position: &str) -> Access {
    let subquery = match column {
        "session_id" | "path" => true,
        "transcript_id" | "call_event_id" => matches!(relation, "commands" | "denials"),
        _ => false,
    };
    if subquery && matches!(position, "left join" | "cte") {
        Access::Materialized
    } else {
        Access::Probe
    }
}

/// The searches that probe `relation` by `column`: the alias the plan names
/// and the index it uses.
fn probe(relation: &str, column: &str) -> Vec<(String, &'static str)> {
    let alias = |table: &str| format!("{relation}_{table}");
    // The view's own rows by the event or request they belong to, and the
    // table and index that find them by transcript.
    let (by_event, events, by_transcript) = match relation {
        "events" => (
            "INTEGER PRIMARY KEY (rowid=?)",
            "row",
            "INDEX sqlite_autoindex_event_rows_1 (transcript_id=?)",
        ),
        "requests" => (
            "INTEGER PRIMARY KEY (rowid=?)",
            "row",
            "INDEX sqlite_autoindex_request_rows_1 (transcript_id=?)",
        ),
        "commands" => (
            "PRIMARY KEY (event_id=?)",
            "event",
            "INDEX sqlite_autoindex_event_rows_1 (transcript_id=?)",
        ),
        _ => (
            "INDEX denials_event (event_id=?)",
            "event",
            "INDEX sqlite_autoindex_event_rows_1 (transcript_id=?)",
        ),
    };
    // A site or denial found through its event.
    let through_event = (events == "event").then(|| (alias("row"), by_event));
    let mut searches = match column {
        "id" | "event_id" | "request_id" => return vec![(alias("row"), by_event)],
        "call_event_id" => vec![(alias(events), "INDEX events_call_event (call_event_id=?)")],
        "transcript_id" => vec![(alias(events), by_transcript)],
        "session_id" => vec![
            (alias("session"), "INDEX transcripts_session (session_id=?)"),
            (alias(events), by_transcript),
        ],
        "path" => vec![
            (alias("session"), "INDEX transcripts_path (path=?)"),
            (alias(events), by_transcript),
        ],
        _ => vec![(alias("row"), "an index nobody built")],
    };
    searches.extend(through_event);
    searches
}

fn access(plan: &[String], relation: &str, column: &str) -> Access {
    if plan.iter().any(|step| {
        ["MATERIALIZE ", "CO-ROUTINE "].into_iter().any(|prefix| {
            step.strip_prefix(prefix)
                .is_some_and(|name| RELATIONS.iter().any(|v| name.eq_ignore_ascii_case(v)))
        })
    }) {
        Access::Materialized
    } else if plan
        .iter()
        .any(|step| step.contains(" AUTOMATIC ") || (step.starts_with("SCAN ") && step != "SCAN c"))
        || !probe(relation, column).iter().all(|(alias, index)| {
            plan.iter().any(|step| {
                step.starts_with(&format!("SEARCH {alias} USING ")) && step.contains(index)
            })
        })
    {
        Access::Whole
    } else {
        Access::Probe
    }
}

/// Runs `f` as `sql` would run `statement`: with the public views swapped
/// where that keeps their probes, and `query_only` on.
fn swapped<T>(db: &Connection, statement: &str, f: impl FnOnce(bool) -> T) -> T {
    db.execute_batch("PRAGMA query_only=ON").unwrap();
    let kept = join_views::substitute(db, statement).unwrap();
    let result = f(kept);
    if kept {
        join_views::restore(db).unwrap();
    }
    db.execute_batch("PRAGMA query_only=OFF").unwrap();
    result
}

fn plan(db: &Connection, statement: &str) -> Vec<String> {
    join_views::query_plan(db, statement)
        .unwrap()
        .into_iter()
        .map(|step| step.detail)
        .collect()
}

/// The fixture's transcripts and `copies` copies of them under other IDs,
/// which no probe matches.
fn store(copies: i64) -> (tempfile::TempDir, Store) {
    let (dir, store, _) = indexed_files(&CODEX, &[]);
    store
        .db
        .execute_batch(include_str!("../fixtures/join-views.sql"))
        .unwrap();
    copy(&store.db, 1, copies);
    (dir, store)
}

/// Adds copies `first..=last` of the fixture's transcripts, with their own
/// file, transcript, event, and session IDs, paths, and hashes.
pub(crate) fn copy(db: &Connection, first: i64, last: i64) {
    let hash = |column: &str| {
        format!("iif({column} IS NULL,NULL,unhex(printf('%016d',k.i)||substr(hex({column}),17)))")
    };
    for sql in [
        "INSERT INTO files(id,path,source,dev,inode,size,stamp,parser,status)
         SELECT id+10*k.i,path||'.'||k.i,source,dev,inode,size,stamp,parser,status
         FROM k,files WHERE id<=4"
            .to_owned(),
        "INSERT INTO transcripts(id,file_id,path,agent,session_id,session_kind,cwd,started_at)
         SELECT id+10*k.i,file_id+10*k.i,path||'.'||k.i,agent,session_id||'.'||k.i,session_kind,cwd,started_at
         FROM k,transcripts WHERE id<=4"
            .to_owned(),
        format!(
            "INSERT INTO event_rows(id,transcript_id,line_no,ordinal,ts,role,kind,model,tool,native_id,call_id,
              ok,ok_source,exit_code,call_event_id,canonical)
             SELECT id+100*k.i,transcript_id+10*k.i,line_no,ordinal,ts,role,kind,model,tool,{},{},
              ok,ok_source,exit_code,call_event_id+100*k.i,canonical
             FROM k,event_rows WHERE id<=13",
            hash("native_id"),
            hash("call_id")
        ),
        "INSERT INTO event_texts(event_id,text,truncated)
         SELECT event_id+100*k.i,text,truncated FROM k,event_texts WHERE event_id<=13"
            .to_owned(),
        "INSERT INTO command_rows(event_id,site,program,argv_json,parsed)
         SELECT event_id+100*k.i,site,program,argv_json,parsed FROM k,command_rows WHERE event_id<=13"
            .to_owned(),
        "INSERT INTO denial_rows(event_id,source,class,producer,reason_id)
         SELECT event_id+100*k.i,source,class,producer,reason_id FROM k,denial_rows WHERE event_id<=13"
            .to_owned(),
        "INSERT INTO request_rows(id,transcript_id,line_no,ts,model,canonical,finished,route,route_source,
          uncached_input_tokens,output_tokens)
         SELECT id+100*k.i,transcript_id+10*k.i,line_no,ts,model,canonical,finished,route,route_source,
          uncached_input_tokens,output_tokens
         FROM k,request_rows WHERE id<=3"
            .to_owned(),
    ] {
        db.execute(
            &format!("WITH RECURSIVE k(i) AS (VALUES(?1) UNION ALL SELECT i+1 FROM k WHERE i<?2) {sql}"),
            [first, last],
        )
        .unwrap();
    }
}

fn has_column(db: &Connection, relation: &str, column: &str) -> bool {
    db.query_row(
        "SELECT count(*) FROM pragma_table_info(?1) WHERE name=?2",
        [relation, column],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        == 1
}

/// Every cell of the matrix: relation, key column, position, statement.
fn cells(db: &Connection) -> Vec<(&'static str, &'static str, &'static str, String)> {
    RELATIONS
        .into_iter()
        .flat_map(|relation| {
            KEYS.iter()
                .filter(move |key| has_column(db, relation, key.column))
                .flat_map(move |key| {
                    positions(relation, key)
                        .map(|(position, sql)| (relation, key.column, position, sql))
                })
        })
        .collect()
}

#[test]
fn join_views_keep_key_probes_in_every_position() {
    let (_dir, store) = store(199);
    let mut wrong = Vec::new();
    for analyzed in [false, true] {
        if analyzed {
            store.db.execute_batch("ANALYZE").unwrap();
        }
        for (relation, column, position, sql) in cells(&store.db) {
            let (kept, plan) = swapped(&store.db, &sql, |kept| (kept, plan(&store.db, &sql)));
            let got = access(&plan, relation, column);
            let want = expected(relation, column, position);
            if got != want {
                wrong.push(format!(
                    "{relation}.{column} {position}, analyzed {analyzed}, swapped {kept}: {got:?}, want {want:?}: {plan:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Rows as `sql` prints them, in a stable order.
fn sorted(rows: Vec<Value>) -> Vec<String> {
    let mut rows: Vec<String> = rows.iter().map(Value::to_string).collect();
    rows.sort();
    rows
}

/// The rows `statement` returns from the public views as stored.
fn public(db: &Connection, statement: &str) -> Vec<String> {
    let mut stmt = db.prepare(statement).unwrap();
    let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let rows = stmt
        .query_map([], |r| {
            Ok(Value::Object(
                names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let value = match r.get_ref(i).unwrap() {
                            ValueRef::Null => Value::Null,
                            ValueRef::Integer(n) => json!(n),
                            ValueRef::Real(n) => json!(n),
                            ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                            ValueRef::Blob(_) => json!("[blob omitted]"),
                        };
                        (name.clone(), value)
                    })
                    .collect(),
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    sorted(rows)
}

#[test]
fn swapped_join_views_return_the_public_rows() {
    let (_dir, mut store) = store(0);
    let mut statements: Vec<String> = cells(&store.db).into_iter().map(|(.., sql)| sql).collect();
    for relation in RELATIONS {
        // Every row and column, and a transcript without rows.
        statements.push(format!(
            "SELECT d.transcript_id AS transcript,x.* FROM sessions d LEFT JOIN {relation} x ON x.transcript_id=d.transcript_id"
        ));
    }
    // Results to their calls, with a result whose call is unknown.
    statements.push(
        "SELECT d.id AS result,x.* FROM events d LEFT JOIN events x ON x.id=d.call_event_id WHERE d.kind='tool_result'"
            .to_owned(),
    );
    let mut swaps = 0;
    for sql in &statements {
        let kept = swapped(&store.db, sql, |kept| {
            if kept {
                for relation in RELATIONS {
                    let columns = |schema: &str| -> Vec<(String, String)> {
                        store
                            .db
                            .prepare(&format!(
                                "SELECT name,type FROM pragma_table_info('{relation}','{schema}')"
                            ))
                            .unwrap()
                            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                            .unwrap()
                            .collect::<rusqlite::Result<_>>()
                            .unwrap()
                    };
                    let temp = columns("temp");
                    assert!(temp.is_empty() || temp == columns("main"), "{relation}");
                }
            }
            kept
        });
        swaps += usize::from(kept);
        let rows = counting::sql(&mut store.db, sql, None).unwrap();
        assert_eq!(sorted(rows), public(&store.db, sql), "{sql}");
    }
    assert_eq!(swaps, 17);
}

/// The VM steps of `statement` over the views as they are defined.
fn steps(db: &Connection, statement: &str) -> i32 {
    let mut stmt = db.prepare(statement).unwrap();
    let mut rows = stmt.raw_query();
    while rows.next().unwrap().is_some() {}
    drop(rows);
    stmt.get_status(rusqlite::StatementStatus::VmStep)
}

/// The VM steps of `statement` as `sql` runs it.
fn work(db: &Connection, statement: &str) -> i32 {
    swapped(db, statement, |_| steps(db, statement))
}

#[test]
fn join_view_probes_do_no_more_work_in_a_larger_history() {
    let (_dir, store) = store(199);
    store.db.execute_batch("ANALYZE").unwrap();
    let probes: Vec<_> = cells(&store.db)
        .into_iter()
        .filter(|(relation, column, position, _)| {
            expected(relation, column, position) == Access::Probe
        })
        .map(|(relation, column, position, sql)| {
            let steps = work(&store.db, &sql);
            (relation, column, position, sql, steps)
        })
        .collect();
    copy(&store.db, 200, 799);
    store.db.execute_batch("ANALYZE").unwrap();
    let grew: Vec<String> = probes
        .into_iter()
        .filter_map(|(relation, column, position, sql, before)| {
            let after = work(&store.db, &sql);
            // The planner may look up a command's or denial's event before or
            // after the site itself, which is a few steps either way; a read
            // that follows the history would take hundreds more.
            (after >= 2 * before)
                .then(|| format!("{relation}.{column} {position}: {before} -> {after} VM steps"))
        })
        .collect();
    assert!(grew.is_empty(), "{}", grew.join("\n"));
}

/// Statements whose swap the plans decide, and whether it is kept in a
/// history of 200 copies.
const DECISIONS: [(&str, bool); 24] = [
    // The driver's session filter would become a subquery and the driver a
    // scan of every event, where the original searches the session's events
    // and builds the materialization only when one of them matches.
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.session_id='thread-3'",
        false,
    ),
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.session_id='thread-3' AND d.kind='tool_call' AND d.tool='apply_patch'",
        false,
    ),
    // The swap keeps every search of the driver's session, also where another
    // equality narrows the driver: a plan shows no row counts to tell which
    // narrows more. Here transcript 1 holds another session, so the original's
    // session search ends the statement before it reads an event, where the
    // swap would read the file's events.
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.session_id='thread-3' AND d.transcript_id=1",
        false,
    ),
    // Here the original materializes only the session's events: the swap
    // would scan the driver instead of searching its session.
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id AND x.session_id='thread-3' WHERE d.session_id='thread-3'",
        false,
    ),
    // With a range of times on the driver too, the swap would search it by
    // time instead of by its session.
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id AND x.session_id='thread-3' WHERE d.session_id='thread-3' AND d.ts>='2026-10-01'",
        false,
    ),
    // A range of times the original reads into the materialization does not
    // pay for the swap's scan of the driver in place of its session search.
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id AND x.ts>='2026-10-02' WHERE d.session_id='thread-3'",
        false,
    ),
    // The original scans the outer events' sessions, and the swap scans the
    // events instead, one whole read in place of another.
    (
        "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.line_no=2",
        true,
    ),
    // The original materializes one session's events, where the swap would
    // index every event for the join.
    (
        "SELECT d.id,x.id AS other FROM events d LEFT JOIN events x ON x.tool=d.tool AND x.session_id='thread-3' WHERE d.kind='tool_call'",
        false,
    ),
    // A CTE that only narrows a view flattens with it.
    (
        "WITH r AS (SELECT * FROM events WHERE kind='tool_result') SELECT d.id,r.id AS result FROM events d LEFT JOIN r ON r.call_event_id=d.id WHERE d.transcript_id=1",
        true,
    ),
    // An outer DISTINCT keeps SQLite from flattening any view there.
    (
        "SELECT DISTINCT x.id FROM sessions d LEFT JOIN events x ON x.transcript_id=d.transcript_id WHERE d.transcript_id=1",
        false,
    ),
    // Even where the swapped materialization reads only searches an equality
    // narrows, it still builds one.
    (
        "SELECT DISTINCT x.id FROM sessions d LEFT JOIN events x ON x.transcript_id=d.transcript_id AND x.transcript_id=1 WHERE d.transcript_id=1",
        false,
    ),
    // A session column in the subquery would read every event for each row
    // of the driver, whether it is scanned after the materialization or read
    // through two indexes as through one.
    (
        "SELECT d.transcript_id,count(x.id) AS events FROM sessions d LEFT JOIN events x ON x.session_id=d.session_id WHERE d.agent='pi' GROUP BY 1",
        false,
    ),
    (
        "SELECT d.transcript_id,x.id FROM sessions d LEFT JOIN events x ON x.session_id=d.session_id WHERE d.transcript_id=1 OR d.path='/synthetic/transcript-3.jsonl'",
        false,
    ),
    (
        "SELECT d.transcript_id,x.id,(SELECT count(*) FROM events y WHERE y.session_id=d.session_id) AS events FROM sessions d LEFT JOIN events x ON x.transcript_id=d.transcript_id WHERE d.transcript_id=1",
        false,
    ),
    // Or it would read a window of times again for each row of the driver,
    // where the original reads the window once and indexes it by the column.
    (
        "SELECT d.transcript_id,count(x.id) AS hits FROM sessions d LEFT JOIN events x ON x.path=d.path AND x.ts>='2026-10-02' AND x.ts<'2026-10-03' GROUP BY d.transcript_id",
        false,
    ),
    (
        "SELECT d.transcript_id,count(x.id) AS hits FROM sessions d LEFT JOIN events x ON x.session_id=d.session_id AND x.ts>='2026-10-02' AND x.ts<'2026-10-03' GROUP BY d.transcript_id",
        false,
    ),
    // The read of the materialization is not one of the view's own reads
    // because its alias starts like theirs, nor one the swap keeps because
    // a subquery reuses its alias.
    (
        "SELECT d.transcript_id,count(events_today.id) AS hits FROM sessions d LEFT JOIN events events_today ON events_today.path=d.path AND events_today.ts>='2026-10-02' AND events_today.ts<'2026-10-03' GROUP BY d.transcript_id",
        false,
    ),
    (
        "SELECT count(r.id) AS hits FROM sessions s LEFT JOIN events r ON r.path=s.path WHERE EXISTS (SELECT 1 FROM sessions r WHERE r.parent_session_id=s.session_id)",
        false,
    ),
    // Joined on `transcript_id` instead, the swap probes its index for each row.
    (
        "SELECT d.transcript_id,count(x.id) AS hits FROM sessions d LEFT JOIN events x ON x.transcript_id=d.transcript_id AND x.ts>='2026-10-02' AND x.ts<'2026-10-03' GROUP BY d.transcript_id",
        true,
    ),
    // The original reads one session's events, where the swap would read
    // every event from the driver's time on.
    (
        "SELECT d.id,count(x.id) AS later FROM events d LEFT JOIN events x ON x.session_id='thread-3' AND x.ts>=d.ts WHERE d.id=11 GROUP BY d.id",
        false,
    ),
    // In a correlated subquery the original builds the materialization once,
    // where the swap would search a range of times again for each session.
    (
        "SELECT s.transcript_id,(SELECT count(*) FROM events c LEFT JOIN events r ON r.call_event_id=c.id AND r.ts>='2026-10-02' WHERE c.path=s.path AND c.ts>='2026-10-02' AND c.kind='tool_call' AND r.id IS NULL) AS unanswered FROM sessions s",
        false,
    ),
    // Or scan every event again when the range covers the history.
    (
        "SELECT s.transcript_id,(SELECT count(*) FROM events c LEFT JOIN events r ON r.call_event_id=c.id AND r.ts>='2026-01-01' WHERE c.path=s.path AND c.ts>='2026-01-01' AND c.kind='tool_call' AND r.id IS NULL) AS unanswered FROM sessions s",
        false,
    ),
    // Correlated on `transcript_id`, the swap searches each session's events.
    (
        "SELECT s.transcript_id,(SELECT count(*) FROM events c LEFT JOIN events r ON r.call_event_id=c.id AND r.ts>='2026-10-02' WHERE c.transcript_id=s.transcript_id AND c.ts>='2026-10-02' AND c.kind='tool_call' AND r.id IS NULL) AS unanswered FROM sessions s",
        true,
    ),
    // A scan of the statement's own `sessions` takes the place of the
    // driver view's scan of its sessions.
    (
        "SELECT e.id,x.id AS result FROM sessions s JOIN events e ON e.transcript_id=s.transcript_id LEFT JOIN events x ON x.call_event_id=e.id WHERE e.ts>'2026-10-01' AND s.agent='codex'",
        true,
    ),
];

#[test]
fn join_view_swaps_keep_or_give_up_the_plan_as_a_whole() {
    let (_dir, store) = store(199);
    store.db.execute_batch("ANALYZE").unwrap();
    let wrong: Vec<String> = DECISIONS
        .into_iter()
        .filter_map(|(sql, keep)| {
            let (kept, plan) = swapped(&store.db, sql, |kept| (kept, plan(&store.db, sql)));
            (kept != keep).then(|| format!("kept {kept}, want {keep}: {sql}: {plan:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A plan shows no row counts, so the swap counts a whole read and a range
/// of times alike: with few commands the swapped plan scans them in place
/// of the original's range of events, as it did for agent statements that
/// ran out of time with the stored views.
#[test]
fn a_join_view_swap_can_scan_a_small_table_for_a_range_of_events() {
    let (_dir, store) = store(199);
    store
        .db
        .execute_batch(
            "DELETE FROM command_rows;
             INSERT INTO command_rows(event_id,site,program,parsed)
             SELECT id,2,'git',1 FROM event_rows WHERE kind='tool_call' ORDER BY id DESC LIMIT 40;
             ANALYZE",
        )
        .unwrap();
    let sql = "SELECT e.id,c.program,o.ok FROM events e JOIN commands c ON c.event_id=e.id LEFT JOIN events o ON o.id=e.id WHERE e.ts>'2026-10-02' ORDER BY e.ts";
    let before = plan(&store.db, sql);
    assert!(
        before.contains(&"SEARCH events_row USING INDEX events_time (ts>?)".to_owned()),
        "{before:?}"
    );
    let (kept, after) = swapped(&store.db, sql, |kept| (kept, plan(&store.db, sql)));
    assert!(
        kept && after
            .first()
            .is_some_and(|step| step == "SCAN commands_row"),
        "{after:?}"
    );
    assert!(work(&store.db, sql) <= steps(&store.db, sql));
}

#[test]
fn join_view_swaps_do_no_more_work_than_the_stored_views() {
    let (_dir, store) = store(199);
    let mut statements: Vec<String> = cells(&store.db).into_iter().map(|(.., sql)| sql).collect();
    statements.extend(DECISIONS.map(|(sql, _)| sql.to_owned()));
    let mut more = Vec::new();
    for analyzed in [false, true] {
        if analyzed {
            store.db.execute_batch("ANALYZE").unwrap();
        }
        for sql in &statements {
            let (stored, swapped) = (steps(&store.db, sql), work(&store.db, sql));
            if swapped > stored {
                more.push(format!(
                    "analyzed {analyzed}: {stored} -> {swapped} VM steps: {sql}"
                ));
            }
        }
    }
    assert!(more.is_empty(), "{}", more.join("\n"));
}

#[test]
fn join_views_swap_however_a_statement_spells_them() {
    let (_dir, store) = store(199);
    store.db.execute_batch("ANALYZE").unwrap();
    let transcript = KEYS
        .iter()
        .find(|key| key.column == "transcript_id")
        .unwrap();
    // A join on a transcript's columns reaches these two by their own index.
    for relation in ["events", "requests"] {
        let capitalized = relation
            .split('_')
            .map(|word| word[..1].to_uppercase() + &word[1..])
            .collect::<Vec<_>>()
            .join("_");
        for spelling in [
            relation.to_uppercase(),
            capitalized.clone(),
            format!("\"{capitalized}\""),
        ] {
            let (_, sql) = positions(&spelling, transcript)
                .into_iter()
                .find(|(position, _)| *position == "left join")
                .unwrap();
            let (kept, plan) = swapped(&store.db, &sql, |kept| (kept, plan(&store.db, &sql)));
            assert!(
                kept && access(&plan, relation, "transcript_id") == Access::Probe,
                "{sql}: {plan:?}"
            );
            // The swapped view still materializes here, however it is spelled.
            let sql = format!(
                "SELECT DISTINCT x.transcript_id FROM sessions d LEFT JOIN {spelling} x ON x.transcript_id=d.transcript_id WHERE d.transcript_id=1"
            );
            assert!(!swapped(&store.db, &sql, |kept| kept), "{sql}");
        }
    }
}

// Rules: sql_join_views
#[test]
fn sql_runs_and_explains_the_swapped_views() {
    let (_dir, mut store) = store(0);
    let err = counting::sql(
        &mut store.db,
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100000000) SELECT count(x.id) AS matched FROM n LEFT JOIN events x ON x.id=n.i",
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("SEARCH events_row USING INTEGER PRIMARY KEY (rowid=?)")
            && !err.contains("MATERIALIZE events"),
        "{err}"
    );
    // The swap ends with the statement.
    let views: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM sqlite_temp_master WHERE type='view'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(views, 0);
}

#[test]
fn a_busy_upgrade_swaps_over_this_binarys_definitions() {
    let (_dir, store, roots) = indexed_files(&CODEX, &[]);
    store
        .db
        .execute_batch(include_str!("../fixtures/join-views.sql"))
        .unwrap();
    // Older views without a `_base` view, which the current `events` reads.
    store
        .db
        .execute_batch(
            "DROP VIEW events; DROP VIEW events_base;
             CREATE VIEW events AS SELECT id,transcript_id,kind,call_event_id FROM event_rows;",
        )
        .unwrap();
    let lock = store.lock(None).unwrap().unwrap();
    let mut reader = Store::open(&store.path).unwrap();
    let busy = reader.refresh_and_snapshot(&roots, Duration::ZERO).unwrap();
    assert!(busy.writer_busy);
    let installed = |db: &Connection| -> String {
        db.query_row(
            "SELECT sql FROM sqlite_temp_master WHERE name='events'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let current = installed(&reader.db);
    let sql = "SELECT d.id AS call,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.transcript_id=1 AND d.kind='tool_call' ORDER BY 1,2";
    let plan = swapped(&reader.db, sql, |kept| {
        assert!(kept);
        plan(&reader.db, sql)
    });
    assert_eq!(
        access(&plan, "events", "call_event_id"),
        Access::Probe,
        "{plan:?}"
    );
    assert_eq!(installed(&reader.db), current);
    assert_eq!(
        counting::sql(&mut reader.db, sql, None).unwrap(),
        [
            json!({"call": 2, "result": 3}),
            json!({"call": 2, "result": 8}),
            json!({"call": 4, "result": null}),
        ]
    );
    assert_eq!(installed(&reader.db), current);
    reader.db.execute_batch("ROLLBACK").unwrap();
    drop(lock);
}
