//! `sql` errors name what a caller needs for its next query.

use crate::common::{indexed, indexed_files, serial, sessidx, stream};
use sessidx::adapters::CODEX;
use sessidx::{
    counting, join_views,
    output::Invocation,
    sql_timeout::{HISTORY, Work, causes},
    store::Store,
};

/// The join-view fixture's transcripts, whose plans have the shapes below.
fn store() -> (tempfile::TempDir, Store) {
    let (dir, store, _) = indexed_files(&CODEX, &[]);
    store
        .db
        .execute_batch(include_str!("../fixtures/join-views.sql"))
        .unwrap();
    (dir, store)
}

/// The plan of `sql` over the stored views, and its counters run to the end.
fn run(store: &Store, sql: &str) -> (Vec<join_views::Step>, Work) {
    let mut stmt = store.db.prepare(sql).unwrap();
    let mut rows = stmt.raw_query();
    while rows.next().unwrap().is_some() {}
    drop(rows);
    let work = Work::of(&stmt);
    (join_views::query_plan(&store.db, sql).unwrap(), work)
}

/// The first words of each cause, which name it.
fn named(plan: &[join_views::Step], work: Work) -> Vec<String> {
    causes(plan, work)
        .iter()
        .map(|cause| cause.split(" (").next().unwrap().to_owned())
        .collect()
}

/// The rows `sql` returns, sorted, and whether its plan, with the view
/// swap `sql` makes, still materializes a view that joins `sessions`.
fn answer(store: &mut Store, sql: &str) -> (Vec<String>, bool) {
    let mut rows: Vec<String> = counting::sql(&mut store.db, sql, None)
        .unwrap()
        .into_iter()
        .map(|row| row.to_string())
        .collect();
    rows.sort();
    store.db.execute_batch("PRAGMA query_only=ON").unwrap();
    let kept = join_views::substitute(&store.db, sql).unwrap();
    let plan = join_views::query_plan(&store.db, sql).unwrap();
    if kept {
        join_views::restore(&store.db).unwrap();
    }
    store.db.execute_batch("PRAGMA query_only=OFF").unwrap();
    (rows, !join_views::materialized_views(&plan).is_empty())
}

/// The text between the backticks that follow `after` in `cause`.
fn quoted<'a>(cause: &'a str, after: &str) -> &'a str {
    cause
        .split_once(after)
        .and_then(|(_, rest)| rest.strip_prefix('`'))
        .and_then(|rest| rest.split_once('`'))
        .map(|(quoted, _)| quoted)
        .unwrap_or_else(|| panic!("{after}: {cause}"))
}

// Rules: sql_timeout_cause
#[test]
fn a_materialized_view_is_a_possible_cause_whose_rewrite_returns_the_same_rows() {
    let (_dir, mut store) = store();
    let none = Work::default();
    // Transcripts 1 and 2 share a session and transcript 4 has no event, so a join on
    // `transcript_id` in place of `session_id` would count other rows.
    let sql = "SELECT d.transcript_id,count(x.id) AS n FROM sessions d LEFT JOIN events x ON x.session_id = d.session_id GROUP BY 1";
    let (plan, _) = run(&store, sql);
    let found = causes(&plan, none);
    assert_eq!(
        named(&plan, none),
        ["possibly SQLite building every row of `events` with its session"],
        "{found:?}"
    );
    let condition = quoted(&found[0], "such as ");
    let rewritten = sql.replace(
        condition,
        quoted(&found[0], "written on `transcript_id` as "),
    );
    assert_ne!(rewritten, sql);
    let (rows, materialized) = answer(&mut store, sql);
    assert!(materialized);
    assert_eq!(
        rows,
        [
            r#"{"n":0,"transcript_id":4}"#,
            r#"{"n":10,"transcript_id":1}"#,
            r#"{"n":10,"transcript_id":2}"#,
            r#"{"n":3,"transcript_id":3}"#
        ]
    );
    assert_eq!(answer(&mut store, &rewritten), (rows, false), "{rewritten}");

    // A driver filtered by its session, on the same rewrite.
    let sql = "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.session_id = 'thread-3'";
    let rewritten = sql.replace(
        "d.session_id = 'thread-3'",
        "d.transcript_id IN (SELECT transcript_id FROM sessions WHERE session_id = 'thread-3')",
    );
    let (rows, materialized) = answer(&mut store, sql);
    assert!(materialized && rows.len() == 3, "{rows:?}");
    assert_eq!(answer(&mut store, &rewritten), (rows, false));

    // An outer DISTINCT, applied to a materialized subquery without one.
    let inner = "SELECT x.id FROM sessions d LEFT JOIN events x ON x.transcript_id=d.transcript_id WHERE d.transcript_id=1";
    let sql = inner.replacen("SELECT", "SELECT DISTINCT", 1);
    let (plan, _) = run(&store, &sql);
    let found = causes(&plan, none);
    let form = quoted(&found[0], "an outer `DISTINCT` applied as ");
    let rewritten = form
        .replace("the query without it", inner)
        .replace("…", "id");
    let (rows, materialized) = answer(&mut store, &sql);
    assert!(materialized && rows.len() == 6, "{rows:?}");
    assert_eq!(answer(&mut store, &rewritten), (rows, false), "{rewritten}");
}

#[test]
fn timeout_errors_name_the_work_the_counters_count() {
    let (_dir, store) = store();
    crate::join_views::copy(&store.db, 1, 8000);
    let events: i64 = store
        .db
        .query_row("SELECT count(*) FROM event_rows", [], |r| r.get(0))
        .unwrap();
    assert!(events >= HISTORY, "{events}");

    // A partial automatic index steps through every row of its table and
    // keeps the tool calls alone.
    let sql = "SELECT count(*) AS n FROM sessions s CROSS JOIN events x ON x.tool=s.agent WHERE x.kind='tool_call'";
    let (plan, work) = run(&store, sql);
    let calls: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM event_rows WHERE kind='tool_call'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        work.indexed <= events && work.indexed > 2 * calls,
        "{work:?} of {events} events, {calls} calls"
    );
    let found = causes(&plan, work);
    assert!(
        found[0].starts_with(&format!(
            "SQLite stepped through {} rows to build automatic indexes for joins no stored index serves (SEARCH events_row USING AUTOMATIC PARTIAL COVERING INDEX (kind=? AND tool=?)), counting the rows a partial index leaves out: a join on",
            work.indexed
        )),
        "{found:?}"
    );

    // The counters confirm an automatic index over a materialized view,
    // which comes before that view, a possible cause; its key is one a stored
    // index serves, so the advice is not to change it.
    let sql = "SELECT d.id,x.id AS result FROM events d LEFT JOIN events x ON x.call_event_id=d.id WHERE d.session_id='thread-3'";
    let (plan, work) = run(&store, sql);
    assert!(work.indexed >= HISTORY, "{work:?}");
    let found = causes(&plan, work);
    assert!(
        found[0].starts_with(&format!("SQLite stepped through {} rows", work.indexed))
            && found.last().is_some_and(|cause| cause
                .starts_with("possibly SQLite building every row of `events` with its session")),
        "{found:?}"
    );
    assert!(
        found[0].ends_with("they match on columns that stored indexes serve, so SQLite indexes a result it built first, such as a materialized view or subquery"),
        "{found:?}"
    );
    // Below history-sized work the counters name nothing.
    assert!(
        !named(
            &plan,
            Work {
                indexed: HISTORY - 1,
                ..work
            }
        )
        .iter()
        .any(|cause| cause.starts_with("SQLite stepped")),
        "{plan:?}"
    );

    // Whole scans, every one of them named.
    let sql = "SELECT count(*) AS n FROM events WHERE tool LIKE '%a%'";
    let (plan, work) = run(&store, sql);
    let found = causes(&plan, work);
    assert!(
        found[0].starts_with(&format!(
            "it stepped through {} rows of whole scans (SCAN events_row",
            work.scanned
        )) && work.scanned >= HISTORY,
        "{found:?}"
    );
}

#[test]
fn possible_causes_come_from_the_plan_alone() {
    let (_dir, store) = store();
    let none = Work::default();
    let few = |work: Work| Work {
        scanned: HISTORY - 1,
        ..work
    };

    // Below history-sized work, an outermost scan is only a possible cause.
    let sql = "SELECT count(*) AS n FROM events WHERE tool LIKE '%a%'";
    let (plan, work) = run(&store, sql);
    assert!(work.scanned > 0, "{work:?}");
    let possible = causes(&plan, few(work));
    assert!(
        possible[0].starts_with(
            "possibly the outermost loop, which reads every row of `events` (SCAN events_row"
        ),
        "{possible:?}"
    );
    assert!(named(&plan, none).is_empty(), "{plan:?}");
    // A scan in a subquery is not the outermost loop.
    let sql = "SELECT (SELECT count(*) FROM events x WHERE x.tool LIKE d.tool) AS n FROM events d WHERE d.id=1";
    let (plan, work) = run(&store, sql);
    assert!(work.scanned > 0, "{work:?}");
    assert!(named(&plan, few(work)).is_empty(), "{plan:?}");

    // Text read per row is a possible cause from the plan alone.
    let sql = "SELECT count(*) AS n FROM events WHERE transcript_id=1 AND text LIKE '%a%'";
    let (plan, _) = run(&store, sql);
    assert_eq!(
        named(&plan, none),
        ["possibly each row's `text` or `text_truncated`, read through a subquery"]
    );
    let sql = "SELECT count(*) AS n FROM events WHERE transcript_id=1";
    let (plan, _) = run(&store, sql);
    assert!(
        named(
            &plan,
            Work {
                scanned: HISTORY,
                indexed: HISTORY
            }
        )
        .is_empty(),
        "{plan:?}"
    );

    // A scan of the sessions that drive a view reads those sessions' rows,
    // which SQLite plans once it knows how few sessions there are.
    store.db.execute_batch("ANALYZE").unwrap();
    let sql = "SELECT count(*) AS n FROM events WHERE agent LIKE 'c%'";
    let (plan, work) = run(&store, sql);
    let possible = causes(&plan, few(work));
    assert!(
        possible[0].starts_with("possibly the outermost loop, which reads every session's rows of `events` (SCAN events_session"),
        "{possible:?}"
    );
}

#[test]
fn a_query_that_runs_out_of_time_names_its_cause_before_its_plan() {
    let (_dir, mut store) = store();
    let slow = |store: &mut Store| {
        counting::sql(
            &mut store.db,
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100000000) SELECT count(*) AS n FROM n CROSS JOIN events e ON e.tool LIKE '%'||n.i",
            None,
        )
        .unwrap_err()
        .to_string()
    };
    let written = |store: &Store, records: &str| {
        let sql = format!("UPDATE index_identity SET written={records}");
        store.db.execute_batch(&sql).unwrap();
    };
    written(&store, "0");
    let err = slow(&mut store);
    assert!(!err.contains("`sessidx index`"), "{err}");
    let (cause, plan) = err
        .strip_prefix("SQL exceeded two seconds. Causes, strongest first: (1) it stepped through ")
        .and_then(|rest| {
            rest.split_once(
                ". Plan, outermost step first, where SCAN reads a whole table or index: ",
            )
        })
        .unwrap_or_else(|| panic!("{err}"));
    assert!(
        cause.contains(" rows of whole scans (SCAN n, SCAN events_row): "),
        "{cause}"
    );
    assert!(plan.contains("SCAN events_row"), "{plan}");
    // Rows written since the last compaction can be what is slow.
    written(&store, "1000000");
    let err = slow(&mut store);
    assert!(
        err.contains("run `sessidx index` to compact it, and try again"),
        "{err}"
    );
}

// Rules: next_command
#[test]
fn a_recovery_by_index_is_for_the_index_that_was_read() {
    let said = |args: &[&str], text: &str| {
        let args = args.iter().map(|arg| (*arg).to_owned());
        Invocation::new(args).same_index(text)
    };
    let advice = "run `sessidx index` to compact it";
    let elsewhere = [
        "search",
        "x",
        "--db",
        "a",
        "--root=pi=b",
        "--root",
        "codex=c",
        "--archive",
        "d",
    ];
    assert_eq!(said(&["search", "x", "--json"], advice), advice);
    assert_eq!(said(&elsewhere, "add terms"), "add terms");
    assert_eq!(
        said(&elsewhere, advice),
        format!("{advice}; give `sessidx index` the same --db, --root, --archive as this command")
    );
}

// Rules: sql_json_path
#[test]
fn a_bad_json_path_shows_how_to_read_an_argument_without_shell_expansion() {
    let guard = serial();
    let (_dir, store, roots) = indexed_files(&CODEX, &[]);
    let out = sessidx(
        &guard,
        &store.path,
        &roots,
        &["sql", "SELECT json_extract('[10,20]', '1')"],
    )
    .output()
    .unwrap();
    let end = stream(&out, 2).remove(0);
    let error = end["error"].as_str().unwrap();
    assert!(error.starts_with("bad JSON path: '1'"), "{error}");
    assert!(error.contains("`$[1]`"), "{error}");
    assert!(error.contains("`argv_json ->> 1`"), "{error}");
}

// Rules: sql_missing_name
#[test]
fn a_name_that_does_not_exist_is_answered_with_every_relation_and_column() {
    let (_dir, mut store) = store();
    let mut fail = |sql| {
        counting::sql(&mut store.db, sql, None)
            .unwrap_err()
            .to_string()
    };
    let column = fail("SELECT file_id FROM events");
    let table = fail("SELECT count(*) FROM canonical_events");
    // Without the switch, SQLite takes the quoted name for a string.
    let quoted = fail(r#"SELECT count(DISTINCT "file_id") FROM events"#);
    let joined = fail("SELECT count(*) FROM events JOIN commands USING (file_id)");
    assert!(quoted.starts_with("no such column: "), "{quoted}");
    assert!(joined.starts_with("cannot join using column "), "{joined}");
    assert!(column.starts_with("no such column: file_id"), "{column}");
    assert!(
        table.starts_with("no such table: canonical_events"),
        "{table}"
    );
    for error in [&column, &table, &quoted, &joined] {
        for listed in [
            "sessions(agent, session_id, parent_session_id,",
            "events(id, agent, session_id, session_kind, transcript_id,",
            "typed_commands(line_no,",
        ] {
            assert!(error.contains(listed), "{error}");
        }
        assert!(error.ends_with("run `sessidx skill show sql`"), "{error}");
    }
    // Unrelated errors stay SQLite's own.
    let other = fail("SELECT abs(-9223372036854775808)");
    assert!(!other.contains("skill"), "{other}");
    // The documented relations are the ones `docs/cli.md` lists for `sql`.
    let cli = include_str!("../../docs/cli.md");
    let listed = cli
        .split_once("Query `sessions`")
        .and_then(|(_, rest)| rest.split_once(", defined in"))
        .map(|(names, _)| format!("`sessions`{names}"))
        .unwrap();
    let names: Vec<&str> = listed.split('`').skip(1).step_by(2).collect();
    assert_eq!(names, counting::RELATIONS);
}

/// Redaction would take some of the listed columns for credentials, and still
/// has to withhold one that the statement itself holds.
#[test]
fn the_listed_columns_are_printed_whole_and_a_credential_is_not() {
    let guard = serial();
    let (_dir, store, roots) = indexed_files(&CODEX, &[]);
    let secret = "ghp_AlphabeticSyntheticToken";
    let statement = format!("SELECT {secret} FROM requests");
    let out = sessidx(&guard, &store.path, &roots, &["sql", &statement]).output();
    let end = stream(&out.unwrap(), 2).remove(0);
    let error = end["error"].as_str().unwrap();
    let (caller, listed) = error.split_once(". The relations").unwrap();
    assert!(caller.contains("[REDACTED]"), "{error}");
    assert!(!error.contains(secret), "{error}");
    for column in ["cache_write_5m_tokens", "cache_write_1h_tokens"] {
        assert!(listed.contains(column), "{error}");
    }
    assert!(!listed.contains("[REDACTED]"), "{error}");
}

// Rules: statement_reads
#[test]
fn the_relations_and_columns_a_statement_reads_are_those_sqlite_resolves() {
    let (_dir, mut store, _) = indexed(&CODEX, include_str!("../fixtures/codex.jsonl"));
    let mut read = |statement: &str| {
        sessidx::reads::reads(&mut store.db, statement)
            .unwrap()
            .into_iter()
            .map(|(relation, column)| format!("{relation}.{column}"))
            .collect::<Vec<_>>()
    };
    assert!(read("SELECT count(*) FROM typed_commands").contains(&"typed_commands.".into()));
    assert!(
        read("WITH x AS (SELECT * FROM compactions) SELECT sum(tokens_before) FROM x")
            .contains(&"compactions.tokens_before".into())
    );
    assert!(read("SELECT (SELECT max(route) FROM requests)").contains(&"requests.route".into()));
    assert!(read("SELECT line_no FROM commands").contains(&"commands.line_no".into()));
    assert!(!read("SELECT count(*) FROM events").contains(&"typed_commands.".into()));
}
