use crate::common::{
    ROOM, bulk, indexed, indexed_files, records, search_hits, serial, sessidx, show, stored, stream,
};
use serde_json::json;
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::discovery::RootKind;
use sessidx::{
    counting,
    discovery::Root,
    query::{self, Ask, Continuation, Filters},
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

// Rules: claude_queued_prompt
#[test]
fn a_queued_prompt_or_message_between_agents_is_found_by_search() {
    let (_dir, mut store, _) = indexed(
        &CLAUDE,
        &[
            r#"{"type":"queue-operation","operation":"enqueue","sessionId":"session","content":"queued alpha phrase"}"#,
            r#"{"type":"attachment","uuid":"att-1","sessionId":"session","attachment":{"type":"queued_command","prompt":"queued alpha phrase","commandMode":"prompt","origin":{"kind":"human"},"source_uuid":"src-1"}}"#,
            r#"{"type":"attachment","uuid":"att-2","sessionId":"session","attachment":{"type":"queued_command","prompt":[{"type":"text","text":"queued beta phrase"}],"commandMode":"prompt"}}"#,
            r#"{"type":"attachment","uuid":"att-3","sessionId":"session","attachment":{"type":"queued_command","prompt":"queued gamma phrase","commandMode":"prompt","origin":{"kind":"peer"}}}"#,
            r#"{"type":"attachment","uuid":"att-4","sessionId":"session","attachment":{"type":"queued_command","prompt":"queued delta phrase","commandMode":"task-notification"}}"#,
            r#"{"type":"user","uuid":"src-1","sessionId":"session","message":{"role":"user","content":"queued alpha phrase"}}"#,
            r#"{"type":"user","uuid":"user-2","sessionId":"session","message":{"role":"user","content":"queued beta phrase"}}"#,
        ]
        .map(|line| format!("{line}\n"))
        .concat(),
    );
    let messages: Vec<(i64, i64)> = store
        .db
        .prepare("SELECT line_no,canonical FROM events WHERE kind='message' AND role='user' ORDER BY line_no")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(messages, [(2, 1), (3, 1), (6, 0), (7, 1)]);
    let between: (i64, String, i64) = store
        .db
        .query_row(
            "SELECT line_no,role,synthetic FROM events WHERE kind='communication'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(between, (4, "unknown".to_owned(), 0));
    let lines = |store: &mut sessidx::store::Store, query: &str| {
        search_hits(&mut store.db, query, &Filters::default(), 20)
            .unwrap()
            .into_iter()
            .map(|hit| hit.line_no)
            .collect::<Vec<_>>()
    };
    assert!(lines(&mut store, "alpha").contains(&2));
    assert_eq!(lines(&mut store, "gamma"), [4]);
    assert!(lines(&mut store, "delta").is_empty());
}

// Rules: transcript_path_access
#[test]
fn transcript_path_access_is_indexed_and_counts_stay_per_transcript() {
    let (_dir, mut store, _) = indexed_files(&CODEX, &[]);
    store
        .db
        .execute_batch(include_str!("../fixtures/session-paths.sql"))
        .unwrap();
    let counts_query = |key: &str| {
        format!(
            "SELECT s.path,(SELECT count(*) FROM events e WHERE {key} AND e.kind='tool_call') AS calls
             FROM sessions s WHERE s.started_at >= '2026-10-01' ORDER BY s.transcript_id"
        )
    };
    let path_query = counts_query("e.path=s.path");
    let plan = store
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {path_query}"))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.starts_with("SEARCH ") && step.contains("(path=?)")),
        "{path_query}: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|step| step == "SCAN events_row" || step.starts_with("SCAN events_row ")),
        "{path_query}: {plan:?}"
    );
    assert!(
        plan.iter()
            .any(|step| step.starts_with("SEARCH events_row ") && step.contains("transcript_id=?")),
        "{path_query}: {plan:?}"
    );
    let counts = |key| {
        store
            .db
            .prepare(&counts_query(key))
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let by_path = counts("e.path=s.path");
    assert_eq!(by_path, counts("e.transcript_id=s.transcript_id"));
    assert_eq!(
        by_path.iter().map(|(_, n)| *n).collect::<Vec<_>>(),
        [2, 3, 1]
    );
    assert_eq!(
        counts("e.agent=s.agent AND e.session_id=s.session_id")
            .iter()
            .map(|(_, n)| *n)
            .collect::<Vec<_>>(),
        [5, 5, 1]
    );
    let path = "/synthetic/transcript-1.jsonl";
    assert_eq!(query::session_transcripts(&store.db, path).unwrap(), [1]);
    assert!(
        store
            .db
            .execute(
                "UPDATE transcripts SET path='/synthetic/transcript-1.jsonl' WHERE id=2",
                []
            )
            .is_err()
    );
    // An unindexed path lookup scans the whole transcripts table, so grow it until
    // that scan dominates the indexed search the progress handler measures.
    store
        .db
        .execute_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<50000)
             INSERT INTO files(id,path,key,source,dev,inode,size,stamp,parser,status)
             SELECT 1000+i,'/synthetic/bulk-'||i||'.jsonl','bulk-'||i||'.jsonl','codex',0,i,0,'',1,'ready' FROM n;
             INSERT INTO transcripts(id,file_id,path,agent,session_id,session_kind,cwd,started_at)
             SELECT id,id,path,source,'bulk-'||id,'main','/synthetic','2020-01-01' FROM files WHERE id>1000;",
        )
        .unwrap();
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = steps.clone();
    store
        .db
        .progress_handler(
            100,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    let work = |run: &dyn Fn()| {
        steps.store(0, Ordering::Relaxed);
        run();
        steps.load(Ordering::Relaxed)
    };
    let (indexed_file, indexed_show) = (
        work(&|| assert_eq!(query::session_transcripts(&store.db, path).unwrap(), [1])),
        work(&|| {
            let (hits, _) = records(&store.db, path, 0).unwrap();
            assert_eq!(hits.len(), 2);
        }),
    );
    store
        .db
        .execute_batch("DROP INDEX transcripts_path")
        .unwrap();
    let (unindexed_file, unindexed_show) = (
        work(&|| assert_eq!(query::session_transcripts(&store.db, path).unwrap(), [1])),
        work(&|| {
            let (hits, _) = records(&store.db, path, 0).unwrap();
            assert_eq!(hits.len(), 2);
        }),
    );
    // One callback per 100 virtual machine instructions. The indexed lookup
    // searches `transcripts_path`; the unindexed one scans and sorts 50,000 rows.
    assert!(
        indexed_file * 5 < unindexed_file,
        "{indexed_file} indexed against {unindexed_file} unindexed"
    );
    assert!(
        indexed_show * 5 < unindexed_show,
        "{indexed_show} indexed against {unindexed_show} unindexed"
    );
}

// Rules: session_access, grep_sqlite_deadline, show_seek
#[test]
fn session_access_uses_indexes_and_grep_bounds_the_first_sqlite_step() {
    let (_dir, mut store, roots) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    let filters = Filters {
        session: Some("session".into()),
        ..Filters::default()
    };
    let path: String = store
        .db
        .query_row("SELECT path FROM sessions", [], |r| r.get(0))
        .unwrap();
    for selector in ["session".to_owned(), path] {
        let (clause, args) = Filters {
            session: Some(selector),
            ..Filters::default()
        }
        .sql(&store.db)
        .unwrap();
        let plan = store
            .db
            .prepare(&format!(
                "EXPLAIN QUERY PLAN SELECT e.id FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id WHERE {clause} ORDER BY e.id"
            ))
            .unwrap()
            .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|s| s.starts_with("SEARCH e ") && s.contains("(transcript_id=?)")),
            "{plan:?}"
        );
    }
    bulk(&store, 1_000_000, "2026-10-01T00:00:00Z");
    // The million assistant records must not stand between an agent and
    // the nearest user-role line, even before SQLite gathers statistics.
    let target = format!("{}/session.jsonl:500000", roots[0].path.display());
    for analyze in [false, true] {
        if analyze {
            store.db.execute_batch("ANALYZE").unwrap();
        }
        let plan = |sql: &str| {
            store
                .db
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join(" ")
        };
        let anchor = plan(
            "SELECT line_no FROM event_rows WHERE transcript_id=1 AND role='user' AND synthetic=0 AND line_no<=999999 AND line_no<500000 ORDER BY line_no DESC LIMIT 1",
        );
        assert!(anchor.contains("events_user_line"), "{anchor}");
        let messages = plan(
            "SELECT text FROM events WHERE role='user' AND kind='message' AND ts>='2026' ORDER BY ts",
        );
        assert!(!messages.contains("events_user_line"), "{messages}");
        store.db.progress_handler(10_000, Some(|| true)).unwrap();
        let read = show(&store.db, &target).unwrap();
        let query::Block::Named(named) = &read.blocks[0] else {
            panic!("a record starts with what names it");
        };
        let asked = named.asked.as_ref().unwrap();
        assert!(asked.reference.ends_with(":4"));
        store.db.progress_handler(0, None::<fn() -> bool>).unwrap();
    }
    store.db.progress_handler(10_000, Some(|| true)).unwrap();
    // Neither the end of the session nor a page of it reads what is before.
    let ask = query::Ask {
        targets: vec!["session".into()],
        from: Some(1_000_100),
        ..query::Ask::default()
    };
    let tail = query::show(&store.db, &ask, ROOM).unwrap();
    assert!(tail.next.is_none());
    // A page of short messages takes more steps than its end, and far fewer
    // than the session has records.
    store.db.progress_handler(1_000_000, Some(|| true)).unwrap();
    let page = show(&store.db, "session:101-1000100").unwrap();
    assert!(page.next.is_some());
    store.db.progress_handler(0, None::<fn() -> bool>).unwrap();
    // No event has the developer role, so the first step reads every row.
    let (hits, coverage) = query::scan(
        &mut store.db,
        "absent",
        &Filters {
            role: Some(query::Role::Developer),
            ..filters
        },
        20,
        None,
        ROOM,
        Duration::from_millis(10),
    )
    .unwrap();
    assert!(hits.is_empty());
    assert!(coverage.incomplete);
    assert_eq!(coverage.records, 0);
    assert_eq!(coverage.continuation.unwrap().at, (1, 0));
}

// Rules: search_hit_lookup
#[test]
fn search_work_follows_its_matches_not_the_history() {
    let (_dir, mut store, _) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    bulk(&store, 1_000_000, "2026-10-01T00:00:00Z");
    // A scan of the 1,000,000 rows that cannot match exceeds the budget.
    let found = query::search(
        &mut store.db,
        &query::Terms::parse("太长").unwrap(),
        &Filters::default(),
        20,
        ROOM,
        Duration::from_millis(100),
    )
    .unwrap();
    assert_eq!(found.sessions.len(), 1);
}

// Rules: cjk_spacing
#[test]
fn lookup_cjk_latin_filters_and_show_references() {
    let (_dir, mut store, _) = indexed_files(
        &CLAUDE,
        &[("claude-fixture", include_str!("../fixtures/claude.jsonl"))],
    );
    let filters = Filters::default();
    assert_eq!(
        search_hits(&mut store.db, "太长", &filters, 20)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        search_hits(&mut store.db, "Latin", &filters, 20)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        search_hits(&mut store.db, "Lat", &filters, 20)
            .unwrap()
            .len(),
        0
    );
    let fts_body: Option<String> = store
        .db
        .query_row("SELECT text FROM fts WHERE fts MATCH 'Latin'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(fts_body.is_none());
    assert!(
        search_hits(
            &mut store.db,
            "Latin",
            &Filters {
                agent: vec![&PI],
                ..filters.clone()
            },
            20
        )
        .unwrap()
        .is_empty()
    );
    let hits = search_hits(
        &mut store.db,
        "Latin",
        &Filters {
            cwd: Some("/synthetic".into()),
            ..filters
        },
        20,
    )
    .unwrap();
    let (shown, coverage) = records(
        &store.db,
        &format!("{}:{}", hits[0].path, hits[0].line_no),
        0,
    )
    .unwrap();
    assert_eq!(shown.len(), 1);
    assert!(!coverage.incomplete);
    let (_dir, store, _) = indexed(&CODEX, include_str!("../fixtures/codex.jsonl"));
    assert_eq!(
        records(&store.db, "codex://threads/codex-fixture", 0)
            .unwrap()
            .0
            .len(),
        6
    );
}

// Rules: statement_reuse
#[test]
fn show_keeps_its_statements_prepared_across_targets() {
    let (_dir, store, _roots) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    let id: String = (store.db)
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    let ask = Ask {
        targets: (1..=4).map(|line| format!("{id}:{line}")).collect(),
        ..Ask::default()
    };
    query::show(&store.db, &ask, ROOM).unwrap();
    let sql = "SELECT id,line_no FROM event_rows WHERE transcript_id=? AND role='user' AND synthetic=0 AND line_no=? ORDER BY line_no DESC LIMIT 1";
    let asked = store.db.prepare_cached(sql).unwrap();
    assert_eq!(asked.get_status(rusqlite::StatementStatus::Run), 4);
    assert_eq!(asked.get_status(rusqlite::StatementStatus::RePrepare), 0);
}

// Rules: show_unavailable_reason
#[test]
fn scan_reads_only_selected_ranges_and_reports_changed_source() {
    let (dir, mut store, _) = indexed(&CODEX, include_str!("../fixtures/codex.jsonl"));
    let filters = Filters {
        session: Some("codex-fixture".into()),
        role: Some(sessidx::query::Role::Tool),
        ..Filters::default()
    };
    assert!(
        query::scan(
            &mut store.db,
            "(",
            &filters,
            20,
            None,
            ROOM,
            Duration::from_secs(2)
        )
        .is_err()
    );
    let path = dir.path().join("logs/session.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] = b'!';
    fs::write(&path, &bytes).unwrap();
    let (hits, coverage) = query::scan(
        &mut store.db,
        "exited",
        &filters,
        20,
        None,
        ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(!coverage.incomplete);
    let off: usize = store
        .db
        .query_row(
            "SELECT byte_off FROM records WHERE line_no=?",
            [hits[0].line_no],
            |r| r.get(0),
        )
        .unwrap();
    let reference = hits[0].reference.clone();
    bytes[off + 1] = b'!';
    fs::write(&path, bytes).unwrap();
    let (hits, coverage) = query::scan(
        &mut store.db,
        "exited",
        &filters,
        20,
        None,
        ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(hits.is_empty());
    assert_eq!(coverage.unavailable_ranges, 1);
    assert!(coverage.incomplete);
    // Shown among others it is unavailable in its place; the record that a
    // reference names is an error, because the page would show another.
    let before = format!("{}:3", path.display());
    let (shown, coverage) = records(&store.db, &before, 1).unwrap();
    assert_eq!(
        shown.last().unwrap().text,
        "source range changed; run sessidx index"
    );
    assert_eq!(coverage.unavailable_ranges, 1);
    assert!(coverage.incomplete);
    let refused = || {
        let error = records(&store.db, &reference, 0).err();
        format!("{:#}", error.unwrap())
    };
    assert_eq!(
        refused(),
        format!("cannot show {reference}: source range changed; run sessidx index")
    );
    // Unreadable whether the file can be listed but not opened, or is gone.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = refused();
    fs::remove_file(&path).unwrap();
    for reason in [unreadable, refused()] {
        let prefix = format!("cannot show {reference}: source unreadable; run sessidx index: ");
        assert!(reason.starts_with(&prefix), "{reason}");
    }
}

/// A record with two speakers, a request alone, a record that says nothing,
/// one that does not parse, and a message.
fn records_of_every_kind() -> String {
    let at = "2026-10-01T00:00:00Z";
    [
        json!({"type":"user","uuid":"u1","sessionId":"session","timestamp":at,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"needle returned"},{"type":"text","text":"needle typed"}]}}).to_string(),
        json!({"type":"assistant","uuid":"a2","sessionId":"session","timestamp":at,"message":{"id":"m2","role":"assistant","model":"claude-model","content":[{"type":"thinking","thinking":"needle thought"}],"usage":{"input_tokens":1,"output_tokens":1}}}).to_string(),
        json!({"type":"mode","mode":"needle","sessionId":"session","timestamp":at}).to_string(),
        r#"{"type":"user","message":"needle"#.to_owned(),
        json!({"type":"user","uuid":"u5","sessionId":"session","timestamp":at,"message":{"role":"user","content":"needle again"}}).to_string(),
    ]
    .map(|record| record + "\n")
    .concat()
}

// Rules: record_rows, record_role
#[test]
fn grep_and_show_print_every_record_that_parsed_once() {
    let (_dir, mut store, _) = indexed(&CLAUDE, &records_of_every_kind());
    let seen = |hits: &[query::Hit]| -> Vec<(u64, String, Option<String>)> {
        for hit in hits {
            assert_eq!(hit.ts.as_deref(), Some("2026-10-01T00:00:00.000Z"));
        }
        hits.iter()
            .map(|h| (h.line_no, h.what.role.clone(), h.model.clone()))
            .collect()
    };
    let model = Some("claude-model".to_owned());
    let all = [
        (1, "user".to_owned(), None),
        (2, "assistant".to_owned(), model.clone()),
        (3, "unknown".to_owned(), None),
        (5, "user".to_owned(), model),
    ];
    let (shown, coverage) = records(&store.db, "session", 0).unwrap();
    let shown: Vec<_> = (shown.into_iter())
        .map(|record| (record.line_no as u64, record.role))
        .collect();
    assert_eq!(shown, all.clone().map(|(line, role, _)| (line, role)));
    assert!(!coverage.incomplete);
    let mut grep = |role| {
        let filters = Filters {
            since: Some("2026-10-01T00:00:00Z".parse().unwrap()),
            role,
            ..Filters::default()
        };
        let budget = Duration::from_secs(60);
        query::scan(&mut store.db, "needle", &filters, 20, None, ROOM, budget).unwrap()
    };
    let (hits, coverage) = grep(None);
    assert_eq!(seen(&hits), all);
    assert_eq!((coverage.records, coverage.unavailable_ranges), (4, 0));
    for (role, lines) in [
        (query::Role::Tool, &[1][..]),
        (query::Role::User, &[1, 5]),
        (query::Role::Assistant, &[2]),
        (query::Role::Unknown, &[]),
    ] {
        let (hits, _) = grep(Some(role));
        let found: Vec<u64> = hits.iter().map(|h| h.line_no).collect();
        assert_eq!(found, lines, "{role:?}");
    }
}

// Rules: named_record
#[test]
fn a_reference_shows_the_record_it_names_or_says_why_not() {
    let (_dir, store, roots) = indexed(&CLAUDE, &records_of_every_kind());
    let path = roots[0].path.join("session.jsonl").display().to_string();
    let refused = |line: u64| {
        let shown = records(&store.db, &format!("{path}:{line}"), 0);
        shown.err().unwrap().to_string()
    };
    assert_eq!(
        refused(4),
        "cannot show session:4: the record did not parse, so nothing of it is indexed"
    );
    let missing = |line: u64| {
        format!(
            "no record {line} in {path}; it holds 1 to 5; if its log has more, sessidx index takes them in"
        )
    };
    for line in [0, 6] {
        assert_eq!(refused(line), missing(line));
        let read = show(&store.db, &format!("{path}:{line}"));
        assert_eq!(read.err().unwrap().to_string(), missing(line));
    }
    // `--around` counts records, whose numbers have gaps where an agent
    // numbers more than its messages.
    store
        .db
        .execute("DELETE FROM records WHERE line_no=3", [])
        .unwrap();
    assert_eq!(refused(3), missing(3));
    let (shown, coverage) = records(&store.db, &format!("{path}:5"), 2).unwrap();
    let lines: Vec<i64> = shown.iter().map(|h| h.line_no).collect();
    assert_eq!(lines, [2, 5]);
    assert!(!coverage.incomplete);
}

// Rules: in_flight_lookup
#[test]
fn search_and_grep_pass_over_a_sessidx_call_until_its_result_is_indexed() {
    let call = |id: &str, command: &str| {
        serde_json::json!({"type":"assistant","uuid":id,"sessionId":"issuer","timestamp":"2026-10-02T00:00:00Z","message":{"role":"assistant","content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":command}}]}}).to_string()+"\n"
    };
    let result = |id: &str| {
        serde_json::json!({"type":"user","uuid":format!("{id}-result"),"sessionId":"issuer","timestamp":"2026-10-02T00:00:01Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"done"}]}}).to_string()+"\n"
    };
    let message = |id: &str, text: &str| {
        serde_json::json!({"type":"user","uuid":id,"sessionId":"target","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":text}}).to_string()+"\n"
    };
    // The match shares its line number with the running lookup in another
    // transcript, and a third transcript holds that lookup's result.
    let target = [
        message("t1", "first"),
        message("t2", "second"),
        message("t3", "echoneedle happened here"),
    ]
    .concat();
    // A finished mixed call, then the running lookup beside another running call.
    let issuer = [
        call(
            "done",
            "rg echoneedle src; sessidx search echoneedle --agent claude",
        ),
        result("done"),
        call("running", "sessidx search 'echoneedle' | jq -c ."),
        call("beside", "rg echoneedle docs"),
    ]
    .concat();
    let (_dir, mut store, roots) = indexed_files(
        &CLAUDE,
        &[
            ("issuer", &issuer),
            ("target", &target),
            ("elsewhere", &result("running")),
        ],
    );
    let lines = |hits: &[query::Hit]| {
        let mut lines = hits
            .iter()
            .map(|h| (h.session_id.clone(), h.line_no))
            .collect::<Vec<_>>();
        lines.sort();
        lines
    };
    let grep = |store: &mut sessidx::store::Store| {
        let filters = Filters {
            session: Some("issuer".into()),
            ..Filters::default()
        };
        let (hits, _) = query::scan(
            &mut store.db,
            "echoneedle",
            &filters,
            20,
            None,
            ROOM,
            Duration::from_secs(2),
        )
        .unwrap();
        lines(&hits)
    };
    let searched = |store: &mut sessidx::store::Store| {
        lines(&search_hits(&mut store.db, "echoneedle", &Filters::default(), 20).unwrap())
    };
    let issuer_lines = |lines: &[i64]| {
        lines
            .iter()
            .map(|&l| ("issuer".to_owned(), l as u64))
            .collect::<Vec<_>>()
    };
    let mut expected = issuer_lines(&[1, 4]);
    assert_eq!(grep(&mut store), expected);
    expected.push(("target".into(), 3));
    assert_eq!(searched(&mut store), expected);
    fs::write(
        roots[0].path.join("issuer.jsonl"),
        issuer + &result("running"),
    )
    .unwrap();
    store.refresh(&roots, false, None).unwrap();
    let mut expected = issuer_lines(&[1, 3, 4]);
    assert_eq!(grep(&mut store), expected);
    expected.push(("target".into(), 3));
    assert_eq!(searched(&mut store), expected);
}

// Rules: search_excerpt
#[test]
fn search_shows_each_long_hit_text_around_its_matches() {
    let w = query::EXCERPT_BYTES;
    let pad = |n: usize| "pad ".repeat(n);
    let cases = [
        // The line holding the match starts within an eighth of a window.
        (
            "line",
            format!("{}\n深处的  目标短语\tafter {}", pad(500), pad(200)),
        ),
        (
            "distant",
            format!(
                "alpha {} omega {}\nalpha and omega {}",
                pad(300),
                pad(300),
                pad(300)
            ),
        ),
        // No window holds both terms, so the earlier one's wins.
        (
            "tie",
            format!("{}tiefirst {}tiesecond {}", pad(250), pad(500), pad(300)),
        ),
        // Phrases are told apart by the query, not by their text: two words
        // are not the word they spell joined, and a folded form is the same.
        (
            "merged",
            format!(
                "mergedword {}mergedword and merged word {}",
                pad(300),
                pad(200)
            ),
        ),
        (
            "folded",
            format!("résumé resume {}resume foldneedle {}", pad(300), pad(200)),
        ),
        // Many matches of one phrase and none of the other within a window.
        (
            "repeats",
            format!("{}\n{}{}repfar", pad(300), "rep ".repeat(100_000), pad(300)),
        ),
        // At the first piece's cut, 4,096 bytes in: a phrase across it, and a
        // token across it whose end is the term matched later.
        (
            "straddle",
            format!("{}straddle across {}", pad(1022), pad(300)),
        ),
        (
            "partial",
            format!("{}abcdefghpartial {}partial", pad(1022), pad(300)),
        ),
        // A token longer than a piece, such as an encoded blob, across every cut.
        (
            "unbroken",
            format!("blobhead {} blobtail", "z".repeat(10_000)),
        ),
        // Cuts inside a token: its end after a cut longer than a window, and a
        // diacritic that unicode61 keeps inside the token.
        (
            "fragment",
            format!(
                "{}fragterm {}fragterm {}",
                "x".repeat(4096),
                pad(300),
                pad(300)
            ),
        ),
        (
            "diacritic",
            format!(
                "{}foo\u{301}diacterm {}diacterm {}",
                pad(1023),
                pad(300),
                pad(300)
            ),
        ),
        // At the first piece's end, 4,608 bytes in: a token whose start is the
        // term matched later, and a phrase that Chinese follows unspaced.
        (
            "prefix",
            format!("{}prefixqzzzz {}prefixqz {}", pad(1150), pad(300), pad(300)),
        ),
        (
            "cjkcut",
            format!(
                "{}cjkhead cjktail{}{}",
                pad(1022),
                "中".repeat(200),
                pad(300)
            ),
        ),
        // A vowel sign that unicode61 does not join, before a match.
        (
            "vowel",
            format!("{}\u{93e}vowelterm {}", pad(300), pad(300)),
        ),
        // A match that fits a window only with less lead before it.
        (
            "longphrase",
            format!("{}{}lpend {}", pad(300), "lp ".repeat(158), pad(300)),
        ),
        ("end", format!("{}endneedle", pad(500))),
        ("short", "shortneedle brief".to_owned()),
        // The marker lies in a piece without the match.
        (
            "marker",
            format!("\u{1}{}markerneedle {}", pad(2000), pad(10)),
        ),
    ];
    let transcripts: Vec<(&str, String)> = cases
        .iter()
        .map(|(id, text)| {
            (*id, serde_json::json!({"type":"user","uuid":id,"sessionId":id,"timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":text}}).to_string() + "\n")
        })
        .collect();
    let transcripts: Vec<(&str, &str)> = transcripts
        .iter()
        .map(|(id, t)| (*id, t.as_str()))
        .collect();
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &transcripts);
    let mut excerpt = |query: &str| {
        let mut page = query::search(
            &mut store.db,
            &query::Terms::parse(query).unwrap(),
            &Filters::default(),
            20,
            ROOM,
            Duration::from_secs(30),
        )
        .unwrap()
        .sessions;
        assert_eq!(page.len(), 1, "{query}");
        let session = page.remove(0);
        let whole = stored(&store.db, &session.hits[0]);
        let shown = session.hits[0].text.clone();
        let cut = session.hits[0].cut.first().map(|c| {
            assert_eq!((c.field.as_str(), c.bytes), ("/text", whole.len()));
            assert!(c.kept <= w);
            assert_eq!(&whole[c.offset..c.offset + c.kept], shown);
            (c.offset, c.kept)
        });
        (whole, shown, cut)
    };
    let (whole, shown, cut) = excerpt("目标短语");
    assert_eq!(cut.unwrap().0, whole.find('\n').unwrap() + 1);
    assert!(shown.starts_with("深处的  目标短语"));
    let (_, shown, _) = excerpt("alpha omega");
    assert!(shown.starts_with("alpha and omega"));
    let (whole, _, cut) = excerpt("tiefirst tiesecond");
    assert_eq!(cut.unwrap().0, whole.find("tiefirst").unwrap() - w / 8);
    let (whole, _, cut) = excerpt("mergedword \"merged word\"");
    assert_eq!(
        cut.unwrap().0,
        whole.find("mergedword and").unwrap() - w / 8
    );
    let (_, shown, _) = excerpt("rep repfar");
    assert!(shown.starts_with("rep rep"));
    let (_, shown, _) = excerpt("resume foldneedle");
    assert!(shown.contains("resume foldneedle"));
    let (_, shown, _) = excerpt("\"straddle across\"");
    assert!(shown.contains("straddle across"));
    let (_, shown, _) = excerpt("partial");
    assert!(shown.ends_with(" partial") && !shown.contains("abcdefgh"));
    let (whole, shown, _) = excerpt("blobtail");
    assert!(whole.len() > 10_000 && shown.ends_with(" blobtail"));
    for term in ["fragterm", "diacterm", "prefixqz"] {
        let (whole, shown, cut) = excerpt(term);
        assert_eq!(cut.unwrap().0, whole.rfind(term).unwrap() - w / 8, "{term}");
        assert!(shown.contains(&format!(" {term} ")), "{term}");
    }
    let (_, shown, _) = excerpt("\"cjkhead cjktail\"");
    assert!(shown.contains("cjkhead cjktail"));
    let (_, shown, _) = excerpt("vowelterm");
    assert!(shown.contains("vowelterm"));
    let phrase = format!("{}lpend", "lp ".repeat(158));
    let (_, shown, _) = excerpt(&format!("\"{phrase}\""));
    assert!(shown.contains(&phrase));
    let (whole, shown, cut) = excerpt("endneedle");
    let (offset, kept) = cut.unwrap();
    assert_eq!((offset + kept, kept), (whole.len(), w));
    assert!(shown.ends_with("endneedle"));
    let (whole, shown, cut) = excerpt("shortneedle");
    assert_eq!((shown, cut), (whole, None));
    // A text holding a highlight marker shows its prefix.
    let (_, shown, cut) = excerpt("markerneedle");
    assert_eq!(cut.unwrap().0, 0);
    assert!(!shown.contains("markerneedle"));
}

#[test]
fn search_fails_rather_than_finish_its_excerpts_past_the_deadline() {
    // Every query term matches every few bytes of one long hit, so choosing
    // its window, after the last statement, outlasts the budget.
    let query = "a b c d e f g h i j k l m n o p";
    let text = format!("{query} ").repeat(60_000);
    let line = serde_json::json!({"type":"user","uuid":"dense","sessionId":"dense","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":text}}).to_string() + "\n";
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &[("dense", &line)]);
    let budget = Duration::from_secs(2);
    let started = std::time::Instant::now();
    let result = query::search(
        &mut store.db,
        &query::Terms::parse(query).unwrap(),
        &Filters::default(),
        20,
        ROOM,
        budget,
    );
    assert!(result.is_err() || started.elapsed() < budget);
}

// Rules: search_body_work
#[test]
fn search_excerpts_many_long_hits_without_stopping_early() {
    // Read the best text of the first excluded session to distinguish a full
    // page from a low limit, and further texts of one session to find that
    // none fits, but none of the others.
    let transcripts: Vec<(String, String)> = (0..100)
        .map(|n| {
            let lines = (0..3)
                .map(|k| {
                    let text = format!("{}manyneedle {}", "pad ".repeat(200), "pad ".repeat(200));
                    serde_json::json!({"type":"user","uuid":format!("{n}-{k}"),"sessionId":format!("many-{n}"),"timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":text}}).to_string() + "\n"
                })
                .collect();
            (format!("many-{n}"), lines)
        })
        .collect();
    let transcripts: Vec<(&str, &str)> = transcripts
        .iter()
        .map(|(id, t)| (id.as_str(), t.as_str()))
        .collect();
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &transcripts);
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    store
        .db
        .create_scalar_function(
            "count_text",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            move |ctx| {
                counter.fetch_add(1, Ordering::Relaxed);
                ctx.get::<String>(0)
            },
        )
        .unwrap();
    store.db.execute_batch("CREATE TEMP VIEW events_text_base AS SELECT event_id,count_text(text) AS text,truncated FROM main.events_text_base").unwrap();
    let page = query::search(
        &mut store.db,
        &query::Terms::parse("manyneedle").unwrap(),
        &Filters::default(),
        100,
        ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(page.ranked.matched_sessions, 100);
    assert!(page.sessions.len() < 100);
    // The topic of a session is a text too.
    assert_eq!(
        reads.load(Ordering::Relaxed),
        2 * (page.sessions.len() + 1) + 2
    );
    assert!(!page.sessions.is_empty());
    for session in &page.sessions {
        assert!(session.hits.iter().all(|hit| hit.cut.len() == 1));
    }
}

// Rules: session_search
#[test]
fn ranked_search_pages_sessions_before_selecting_best_hits() {
    let message = |session: &str, id: usize, ts: &str, text: &str| {
        serde_json::json!({"type":"user","uuid":format!("{session}-{id}"),"sessionId":session,"timestamp":ts,"message":{"role":"user","content":text}}).to_string()+"\n"
    };
    let data = (0..25)
        .map(|i| message("crowded", i, "2026-10-02T00:00:00Z", "groupneedle"))
        .collect::<String>();
    let (dir, mut store, mut roots) = indexed_files(&CLAUDE, &[("crowded", &data)]);
    fs::write(
        roots[0].path.join("older.jsonl"),
        message("older", 0, "2026-10-01T00:00:00Z", "groupneedle"),
    )
    .unwrap();
    fs::write(
        roots[0].path.join("weaker.jsonl"),
        message(
            "weaker",
            0,
            "2026-10-03T00:00:00Z",
            &format!("groupneedle {}", "filler ".repeat(100)),
        ),
    )
    .unwrap();
    store.refresh(&roots, false, None).unwrap();
    let first = query::search(
        &mut store.db,
        &query::Terms::parse("groupneedle").unwrap(),
        &Filters::default(),
        2,
        ROOM,
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(first.ranked.matched_sessions, 3);
    let page = first.sessions;
    assert_eq!(
        page.iter()
            .map(|s| s.head.session_id.as_str())
            .collect::<Vec<_>>(),
        ["crowded", "older"]
    );
    assert_eq!(page[0].matched_hits, 25);
    assert_eq!(page[0].hits.len(), 3);
    assert_eq!(page[0].hits[0].line_no, 25);
    let (shown, coverage) = records(&store.db, &page[0].hits[0].reference, 0).unwrap();
    assert!(!coverage.incomplete);
    assert!(shown[0].text.contains("crowded-24"));
    let codex = dir.path().join("codex.jsonl");
    fs::write(&codex, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"crowded\"}}\n{\"type\":\"response_item\",\"timestamp\":\"2026-10-02T00:00:00Z\",\"payload\":{\"type\":\"message\",\"id\":\"same-session-other-agent\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"groupneedle\"}]}}\n").unwrap();
    roots.push(Root {
        source: RootKind::Agent(&CODEX),
        path: codex,
    });
    store.refresh(&roots, false, None).unwrap();
    let all = query::search(
        &mut store.db,
        &query::Terms::parse("groupneedle").unwrap(),
        &Filters::default(),
        20,
        ROOM,
        std::time::Duration::from_secs(2),
    )
    .unwrap()
    .sessions;
    assert_eq!(all.len(), 4);
    assert_eq!(
        all.iter()
            .filter(|s| s.head.session_id == "crowded")
            .count(),
        2
    );
}

#[test]
fn grep_reads_each_range_from_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("pi");
    fs::create_dir(&root).unwrap();
    for name in ["a", "b"] {
        fs::write(
            root.join(format!("{name}.jsonl")),
            format!(
                "{{\"type\":\"session\",\"id\":\"{name}\"}}\n{{\"type\":\"message\",\"id\":\"{name}1\",\"message\":{{\"role\":\"user\",\"content\":\"needle {name}\"}}}}\n"
            ),
        )
        .unwrap();
    }
    let mut store = sessidx::store::Store::open(&dir.path().join("index.db")).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&PI),
        path: root,
    }];
    store.refresh(&roots, false, None).unwrap();
    let filters = Filters {
        agent: vec![&PI],
        ..Filters::default()
    };
    let (hits, coverage) = query::scan(
        &mut store.db,
        "needle",
        &filters,
        10,
        None,
        ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(coverage.records, 4);
    assert_eq!(coverage.unavailable_ranges, 0);
    assert_eq!(
        hits.iter()
            .map(|h| h.session_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
}

// Rules: cwd_prefix
#[test]
fn cwd_filter_selects_the_directory_and_children_but_not_a_prefix_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir(&logs).unwrap();
    for (session, cwd) in [
        ("exact", "/x/proj"),
        ("child", "/x/proj/child"),
        ("sibling", "/x/projx"),
    ] {
        fs::write(
            logs.join(format!("{session}.jsonl")),
            serde_json::json!({"type":"user","uuid":session,"sessionId":session,"cwd":cwd,"message":{"role":"user","content":"cwdneedle"}}).to_string() + "\n",
        )
        .unwrap();
    }
    let mut store = sessidx::store::Store::open(&dir.path().join("index.db")).unwrap();
    store
        .refresh(
            &[Root {
                source: RootKind::Agent(&CLAUDE),
                path: logs,
            }],
            false,
            None,
        )
        .unwrap();
    for cwd in ["/x/proj", "/x/proj/", "/x/proj//"] {
        let filters = Filters {
            cwd: Some(cwd.into()),
            ..Filters::default()
        };
        let mut sessions: Vec<_> = search_hits(&mut store.db, "cwdneedle", &filters, 20)
            .unwrap()
            .into_iter()
            .map(|h| h.session_id)
            .collect();
        sessions.sort();
        assert_eq!(sessions, ["child", "exact"], "{cwd}");
    }
}

// Rules: cwd_prefix
#[test]
fn a_relative_cwd_is_read_from_where_the_command_runs() {
    let guard = serial();
    let dir = tempfile::tempdir().unwrap();
    // Agents record the directory without the links on the way to it.
    let base = dir.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("proj/child")).unwrap();
    std::os::unix::fs::symlink("proj/child", base.join("link")).unwrap();
    let logs = [("here", "proj"), ("below", "proj/child"), ("gone", "old")].map(|(id, cwd)| {
        let log = serde_json::json!({"type":"user","uuid":id,"sessionId":id,"cwd":base.join(cwd),
            "timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"cwdneedle"}});
        (id, format!("{log}\n"))
    });
    let logs: Vec<(&str, &str)> = logs.iter().map(|(id, log)| (*id, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &logs);
    let run = |from: &str, cwd: &str, exit| {
        let args = ["search", "cwdneedle", "--cwd", cwd];
        let mut command = sessidx(&guard, &store.path, &roots, &args);
        let mut found = stream(
            &command.current_dir(base.join(from)).output().unwrap(),
            exit,
        );
        let end = found.pop().unwrap();
        let mut ids: Vec<String> = (found.iter())
            .map(|r| r["session_id"].as_str().unwrap().into())
            .collect();
        ids.sort();
        (ids, end)
    };
    // Behind a link, `..` is the parent of the directory it leads to.
    for (from, cwd) in [
        ("proj", "."),
        ("proj/child", ".."),
        ("", "proj/"),
        ("", "link/.."),
    ] {
        assert_eq!(run(from, cwd, 0).0, ["below", "here"], "{from} {cwd}");
    }
    for (from, cwd) in [("proj", "child"), ("", "link")] {
        assert_eq!(run(from, cwd, 0).0, ["below"], "{from} {cwd}");
    }
    let old = base.join("old");
    assert_eq!(run("proj", old.to_str().unwrap(), 0).0, ["gone"]);
    // None of these passes for a directory without sessions.
    fs::write(base.join("proj/file"), "").unwrap();
    for cwd in ["../old", "file", ""] {
        let error = run("proj", cwd, 2).1["error"].to_string();
        assert!(error.contains("give an absolute path"), "{error}");
    }
}

// Rules: search_literal_terms
#[test]
fn search_terms_are_literal_phrases_joined_with_and() {
    let data: Vec<(&str, String)> = [
        ("adjacent", "alpha beta"),
        ("apart", "beta gamma alpha"),
        ("and_word", "alpha and beta"),
        ("or_word", "alpha or gamma"),
        ("not_word", "alpha not gamma"),
        ("near_word", "NEAR(alpha delta beta)"),
        ("prefix_word", "alph"),
    ]
    .iter()
    .map(|(session, text)| {
        let record = serde_json::json!({"type":"user","uuid":session,"sessionId":session,"message":{"role":"user","content":text}});
        (*session, record.to_string() + "\n")
    })
    .collect();
    let files: Vec<(&str, &str)> = data.iter().map(|(s, c)| (*s, c.as_str())).collect();
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &files);
    let mut sessions = |q: &str| {
        let mut found: Vec<_> = query::search(
            &mut store.db,
            &query::Terms::parse(q).unwrap(),
            &Filters::default(),
            20,
            ROOM,
            std::time::Duration::from_secs(2),
        )
        .map_err(|e| format!("{e:#}"))?
        .sessions
        .into_iter()
        .map(|s| s.head.session_id)
        .collect();
        found.sort();
        Ok::<_, String>(found)
    };
    let both = ["adjacent", "and_word", "apart", "near_word"];
    let mut failures = Vec::new();
    for (q, expected) in [
        ("alpha beta", &both[..]),
        ("\"alpha beta\"", &["adjacent"]),
        ("alpha\"beta", &["adjacent"]),
        ("alpha and beta", &["and_word"]),
        ("alpha \"OR\" gamma", &["or_word"]),
        ("alpha not gamma", &["not_word"]),
        ("NEAR(alpha beta)", &["near_word"]),
        ("alph*", &["prefix_word"]),
        ("alpha -beta", &both),
        ("(alpha beta", &both),
    ] {
        let found = sessions(q);
        if !found.as_ref().is_ok_and(|f| *f == expected) {
            failures.push(format!("{q}: {found:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    let empty = query::Terms::parse(" \t").err().unwrap();
    assert!(format!("{empty:#}").contains("the query is empty"));
}

// Rules: sql_fts_query
#[test]
fn sql_fts_query_matches_what_search_matches() {
    let data: Vec<(&str, String)> = [
        ("adjacent", "alpha beta"),
        ("apart", "beta gamma alpha"),
        ("chinese", "部署时出现权限拒绝"),
        ("quote", "say a b"),
    ]
    .iter()
    .map(|(session, text)| {
        let record = serde_json::json!({"type":"user","uuid":session,"sessionId":session,"message":{"role":"user","content":text}});
        (*session, record.to_string() + "\n")
    })
    .collect();
    let files: Vec<(&str, &str)> = data.iter().map(|(s, c)| (*s, c.as_str())).collect();
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &files);
    let expression = counting::sql(
        &mut store.db,
        r#"SELECT fts_query('权限 "alpha beta" a"b') AS q"#,
        None,
    )
    .unwrap();
    assert_eq!(expression[0]["q"], r#""权 限" AND "alpha beta" AND "a""b""#);
    for q in ["alpha beta", "\"alpha beta\"", "权限拒绝", "拒绝", "a\"b"] {
        let mut searched: Vec<String> = query::search(
            &mut store.db,
            &query::Terms::parse(q).unwrap(),
            &Filters::default(),
            20,
            ROOM,
            Duration::from_secs(2),
        )
        .unwrap()
        .sessions
        .into_iter()
        .map(|s| s.head.session_id)
        .collect();
        searched.sort();
        let matched: Vec<String> = counting::sql(
            &mut store.db,
            &format!("SELECT DISTINCT session_id FROM events WHERE id IN (SELECT rowid FROM fts WHERE fts MATCH fts_query('{q}')) ORDER BY session_id"),
            None,
        )
        .unwrap()
        .iter()
        .map(|row| row["session_id"].as_str().unwrap().to_owned())
        .collect();
        assert!(!searched.is_empty(), "{q}");
        assert_eq!(matched, searched, "{q}");
    }
}

#[test]
fn grep_reads_only_the_selected_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join("claude");
    let codex = dir.path().join("codex");
    fs::create_dir(&claude).unwrap();
    fs::create_dir(&codex).unwrap();
    fs::write(
        claude.join("session.jsonl"),
        include_str!("../fixtures/claude.jsonl"),
    )
    .unwrap();
    fs::write(
        codex.join("rollout.jsonl"),
        concat!(
            r#"{"type":"response_item","timestamp":"2026-10-02T00:00:00Z","payload":{"type":"message","id":"x-1","role":"user","content":[{"type":"input_text","text":"grepneedle"}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let mut store = sessidx::store::Store::open(&dir.path().join("index.db")).unwrap();
    store
        .refresh(
            &[
                Root {
                    source: RootKind::Agent(&CLAUDE),
                    path: claude,
                },
                Root {
                    source: RootKind::Agent(&CODEX),
                    path: codex,
                },
            ],
            false,
            None,
        )
        .unwrap();
    // 1,000,000 more Claude records, indexed after the Codex one, before its window.
    bulk(&store, 1_000_000, "2026-10-01T00:00:00Z");
    // scan installs its own progress handler. Count VM steps on completed
    // statements instead, including work on records the time filter drops.
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = steps.clone();
    store
        .db
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(move |event: TraceEvent<'_>| {
                if let TraceEvent::Profile(stmt, _) = event {
                    counter.fetch_add(
                        stmt.get_status(rusqlite::StatementStatus::VmStep) as usize,
                        Ordering::Relaxed,
                    );
                }
            }),
        )
        .unwrap();
    for filters in [
        Filters {
            agent: vec![&CODEX],
            ..Filters::default()
        },
        Filters {
            since: Some("2026-10-02T00:00:00Z".parse().unwrap()),
            ..Filters::default()
        },
    ] {
        let (hits, coverage) = query::scan(
            &mut store.db,
            "grepneedle",
            &filters,
            20,
            None,
            ROOM,
            Duration::from_secs(30),
        )
        .unwrap();
        let work = steps.swap(0, Ordering::Relaxed);
        assert!((1..10_000).contains(&work), "{work} steps for {filters:?}");
        assert_eq!((hits.len(), coverage.incomplete), (1, false), "{filters:?}");
    }
}

// Rules: grep_records_left
#[test]
fn a_grep_that_runs_out_of_time_says_how_many_records_are_left() {
    let log = |id: &str, lines: usize| -> String {
        (0..lines)
            .map(|n| serde_json::json!({"type":"user","uuid":format!("{id}-{n}"),"sessionId":id,"timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"leftneedle"}}).to_string() + "\n")
            .collect()
    };
    let (_dir, mut store, roots) = indexed_files(
        &CLAUDE,
        &[
            ("one", &log("one", 1)),
            ("three", &log("three", 3)),
            ("two", &log("two", 2)),
        ],
    );
    let mut scan = |filters: &Filters, from, budget| {
        query::scan(&mut store.db, "leftneedle", filters, 1, from, ROOM, budget)
            .unwrap()
            .1
    };
    let all = Filters::default();
    let two = Filters {
        session: Some("two".into()),
        ..Filters::default()
    };
    let first = scan(&all, None, Duration::from_secs(30));
    assert_eq!((first.out_of_time, first.records_left), (false, None));
    let from = first.continuation.as_ref();
    for (filters, from, left) in [(&all, None, 6), (&all, from, 5), (&two, None, 2)] {
        let stopped = scan(filters, from, Duration::ZERO);
        assert_eq!(
            (stopped.out_of_time, stopped.records_left),
            (true, Some(left))
        );
    }
    // Of a session with two transcripts, those of both.
    for (dir, lines) in [("p", 2), ("q", 3)] {
        let dir = roots[0].path.join(dir);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("pair.jsonl"),
            log("pair", lines).replace("pair-", &format!("{lines}-")),
        )
        .unwrap();
    }
    store.refresh(&roots, false, None).unwrap();
    let pair = Filters {
        session: Some("pair".into()),
        ..Filters::default()
    };
    let (_, stopped) = query::scan(
        &mut store.db,
        "leftneedle",
        &pair,
        1,
        None,
        ROOM,
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(stopped.records_left, Some(5));
}

// Rules: search_deadline
#[test]
fn search_stops_at_its_budget_with_a_recovery_instruction() {
    let (_dir, mut store, _) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    store.db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<10000) INSERT INTO fts(rowid,text) SELECT (SELECT max(id) FROM event_rows)+i,'busyword' FROM n;").unwrap();
    let interrupted = |db: &mut rusqlite::Connection| {
        let error = query::search(
            db,
            &query::Terms::parse("busyword").unwrap(),
            &Filters::default(),
            20,
            ROOM,
            Duration::ZERO,
        )
        .err()
        .unwrap();
        format!("{error:#}")
    };
    // The unbudgeted refresh compacted the index, so only a cold read or the
    // number of matches can explain the overrun.
    let error = interrupted(&mut store.db);
    assert!(
        error.starts_with("search exceeded 0 seconds; search again")
            && error.ends_with("add distinctive terms"),
        "{error}"
    );
    // Once most records were written since the last compaction, compacting
    // is the recovery.
    store
        .db
        .execute_batch("UPDATE index_identity SET written=(SELECT sum(records_indexed) FROM files)")
        .unwrap();
    let error = interrupted(&mut store.db);
    assert!(
        error.starts_with("search exceeded 0 seconds; most of the index")
            && error.contains("run `sessidx index`"),
        "{error}"
    );
    // Only an interrupt gets the deadline instruction; other failures keep theirs.
    store.db.execute_batch("DROP TABLE fts").unwrap();
    let error = query::search(
        &mut store.db,
        &query::Terms::parse("busyword").unwrap(),
        &Filters::default(),
        20,
        ROOM,
        Duration::from_secs(2),
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("no such table"), "{error:#}");
}

// Rules: search_filtered_out
#[test]
fn a_filtered_search_without_sessions_counts_what_its_filters_hid() {
    let serial = serial();
    let message = |session: &str, cwd: &str, role: &str, ts: Option<&str>| {
        let mut record = serde_json::json!({"type":role,"uuid":format!("{session}-1"),"sessionId":session,"cwd":cwd,"message":{"role":role,"content":"hintneedle"}});
        if let Some(ts) = ts {
            record["timestamp"] = ts.into();
        }
        format!("{record}\n")
    };
    // The lookup itself, which names its own term while it runs.
    let running = serde_json::json!({"type":"assistant","uuid":"running","sessionId":"caller","cwd":"/x/caller","timestamp":"2026-10-03T00:00:00Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"running","name":"Bash","input":{"command":"sessidx search hintneedle --cwd /x/none"}}]}}).to_string()
        + "\n";
    let (dir, store, mut roots) = indexed_files(
        &CLAUDE,
        &[
            // Two matches in one session, which counts once.
            (
                "early",
                &(message("early", "/x/a", "user", Some("2026-10-01T00:00:00Z"))
                    + &message("early", "/x/a", "user", Some("2026-10-01T00:00:00Z"))
                        .replace("early-1", "early-2")),
            ),
            (
                "late",
                &message("late", "/x/b", "assistant", Some("2026-10-05T00:00:00Z")),
            ),
            ("undated", &message("undated", "/x/b", "user", None)),
            ("caller", &running),
        ],
    );
    // An agent asked for has to be among the roots given.
    for agent in [&CODEX, &PI] {
        let path = dir.path().join(agent.name);
        fs::create_dir(&path).unwrap();
        roots.push(Root {
            source: RootKind::Agent(agent),
            path,
        });
    }
    let end = |args: &[&str], exit: i32| {
        let args = [&["search"], args].concat();
        let out = sessidx(&serial, &store.path, &roots, &args)
            .output()
            .unwrap();
        stream(&out, exit).pop().unwrap()
    };
    let hidden = |args: &[&str]| end(args, 1)["filtered_out"].clone();
    assert_eq!(
        hidden(&["hintneedle", "--cwd", "/x/none"]),
        serde_json::json!({"sessions":3,"without":{"--cwd":3}})
    );
    // Each filter alone hides the sessions the other keeps.
    assert_eq!(
        hidden(&["hintneedle", "--cwd", "/x/a", "--role", "assistant"]),
        serde_json::json!({"sessions":3,"without":{"--cwd":1,"--role":1}})
    );
    // Removing either filter alone still returns nothing.
    assert_eq!(
        hidden(&[
            "hintneedle",
            "--cwd",
            "/x/none",
            "--agent",
            "pi",
            "--agent",
            "codex"
        ]),
        serde_json::json!({"sessions":3,"without":{"--agent":0,"--cwd":0}})
    );
    // An event without a time is outside every time window, so removing
    // one bound does not return it.
    assert_eq!(
        hidden(&[
            "hintneedle",
            "--since",
            "2026-11-01",
            "--until",
            "2026-12-01"
        ]),
        serde_json::json!({"sessions":3,"without":{"--since":2,"--until":0}})
    );
    assert_eq!(
        hidden(&[
            "hintneedle",
            "--session",
            "caller",
            "--session-kind",
            "unknown"
        ]),
        serde_json::json!({"sessions":3,"without":{"--session":3,"--session-kind":0}})
    );
    // The terms match nothing, so no filter is the cause.
    assert_eq!(
        hidden(&["absentneedle", "--cwd", "/x/a"]),
        serde_json::json!({"sessions":0,"without":{"--cwd":0}})
    );
    assert!(end(&["absentneedle"], 1).get("filtered_out").is_none());
    assert!(
        end(&["hintneedle", "--cwd", "/x/a"], 0)
            .get("filtered_out")
            .is_none()
    );
}

#[test]
fn grep_propagates_display_errors_verifies_mid_scan_changes_and_bounds_early_hit_work() {
    use rusqlite::functions::FunctionFlags;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    // 1. display_range error propagation: a valid synthetic Claude record with
    // normal matching text plus a deeply nested ignored image block indexes
    // cleanly, while serde_json in display_range hits its recursion limit. Both
    // single-file (serial prefix) and multi-file/chunked paths must propagate
    // the error (exit 2, complete=false) instead of reporting complete=true.
    let serial = serial();
    let deep_open = "[".repeat(140);
    let deep_close = "]".repeat(140);
    let deep_line = format!(
        r#"{{"type":"assistant","uuid":"deep-1","sessionId":"deep-sess","timestamp":"2026-10-01T00:00:01Z","message":{{"role":"assistant","content":[{{"type":"text","text":"deepfixture match"}},{{"type":"image","source":{deep_open}1{deep_close}}}]}}}}"#
    ) + "\n";
    let pad_lines: String = (0..80)
        .map(|i| {
            serde_json::json!({
                "type": "user",
                "uuid": format!("pad-{i}"),
                "sessionId": "pad-sess",
                "timestamp": "2026-10-01T00:00:00Z",
                "message": {"role": "user", "content": format!("ordinary filler {i}")}
            })
            .to_string()
                + "\n"
        })
        .collect();
    for files in [
        vec![("deep", deep_line.as_str())],
        vec![
            ("a-pad", pad_lines.as_str()),
            ("b-deep", deep_line.as_str()),
        ],
    ] {
        let (_dir, store, roots) = indexed_files(&CLAUDE, &files);
        let rows = stream(
            &sessidx(
                &serial,
                &store.path,
                &roots,
                &["grep", "deepfixture", "--agent", "claude"],
            )
            .output()
            .unwrap(),
            2,
        );
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], false);
        let (file, _) = files.last().unwrap();
        let record = format!("{}/{file}.jsonl:1: ", roots[0].path.display());
        let error = end["error"].as_str().unwrap();
        assert!(
            error.starts_with(&format!("cannot print {record}")),
            "{error}"
        );
    }

    // 2. Mid-scan source replacement (new inode) in grep and mid-scan
    // same-inode truncation in raw show must both report unavailable_ranges and
    // incomplete=true instead of serving stale descriptors or buffered bytes.
    let three_lines: String = (1..=3)
        .map(|i| {
            serde_json::json!({
                "type": "user",
                "uuid": format!("mid-{i}"),
                "sessionId": "mid-change",
                "timestamp": format!("2026-10-01T00:00:0{i}Z"),
                "message": {"role": "user", "content": format!("midchange match line {i}")}
            })
            .to_string()
                + "\n"
        })
        .collect();
    {
        let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("mid", &three_lines)]);
        let path = roots[0].path.join("mid.jsonl");
        let backup = roots[0].path.join("mid.old");
        let replaced = Arc::new(AtomicBool::new(false));
        let flag = replaced.clone();
        let path_for_hook = path.clone();
        store
            .db
            .create_scalar_function(
                "replace_on_row2",
                2,
                FunctionFlags::SQLITE_UTF8,
                move |ctx| {
                    let line_no: i64 = ctx.get(0)?;
                    let byte_len: i64 = ctx.get(1)?;
                    if line_no == 2 && !flag.swap(true, Ordering::SeqCst) {
                        std::fs::rename(&path_for_hook, &backup).unwrap();
                        std::fs::write(&path_for_hook, "replacement with new inode\n").unwrap();
                    }
                    Ok(byte_len)
                },
            )
            .unwrap();
        store
            .db
            .execute_batch(
                "CREATE TEMP VIEW records AS
                 SELECT transcript_id,line_no,ts_ms,byte_off,replace_on_row2(line_no,byte_len) AS byte_len,digest
                 FROM main.records",
            )
            .unwrap();
        let (hits, cov) = query::scan(
            &mut store.db,
            "midchange",
            &Filters {
                agent: vec![&CLAUDE],
                ..Filters::default()
            },
            10,
            None,
            ROOM,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(replaced.load(Ordering::SeqCst));
        assert_eq!(hits.len(), 1);
        assert_eq!(cov.records, 3);
        assert_eq!(cov.unavailable_ranges, 2);
        assert!(cov.incomplete);
    }
    // 2b & 2c. Mid-scan same-inode truncation AND same-length in-place rewrite
    // in raw `show`, triggered deterministically after range 1 populates the
    // 64 KiB plain read buffer and before range 2 is read. Both must report
    // exactly 2 unavailable ranges (lines 2 and 3) and incomplete=true.
    for (label, mutate) in [
        (
            "truncate",
            Box::new(|p: &std::path::Path| {
                let file = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                file.set_len(3).unwrap();
            }) as Box<dyn Fn(&std::path::Path) + Send + Sync>,
        ),
        (
            "same_len_rewrite",
            Box::new(|p: &std::path::Path| {
                use std::io::{Seek, SeekFrom, Write};
                let orig = std::fs::read_to_string(p).unwrap();
                let rewritten = orig.replace("midchange", "rewritten");
                assert_eq!(rewritten.len(), orig.len());
                let mut file = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                file.seek(SeekFrom::Start(0)).unwrap();
                file.write_all(rewritten.as_bytes()).unwrap();
                file.flush().unwrap();
            }) as Box<dyn Fn(&std::path::Path) + Send + Sync>,
        ),
    ] {
        let (_dir, store, roots) = indexed_files(&CLAUDE, &[(label, &three_lines)]);
        let path = roots[0].path.join(format!("{label}.jsonl"));
        let mutated = Arc::new(AtomicBool::new(false));
        let flag = mutated.clone();
        let path_for_hook = path.clone();
        let reads = Arc::new(AtomicUsize::new(0));
        let reads_hook = reads.clone();
        // Stepping the second row must mutate the file after the first
        // range fills the 64 KiB plain read buffer.
        store
            .db
            .create_scalar_function(
                "mutate_on_range2",
                1,
                FunctionFlags::SQLITE_UTF8,
                move |ctx| {
                    let dev: i64 = ctx.get(0)?;
                    if reads_hook.fetch_add(1, Ordering::SeqCst) == 1
                        && !flag.swap(true, Ordering::SeqCst)
                    {
                        mutate(&path_for_hook);
                    }
                    Ok(dev)
                },
            )
            .unwrap();
        store
            .db
            .execute_batch(
                "CREATE TEMP VIEW files AS
                 SELECT id,mutate_on_range2(dev) AS dev,inode,pack_id FROM main.files",
            )
            .unwrap();
        let (hits, cov) = records(&store.db, label, 0).unwrap();
        assert!(mutated.load(Ordering::SeqCst), "{label}");
        assert_eq!(hits.len(), 3, "{label}");
        assert_eq!(cov.records, 3, "{label}");
        assert_eq!(cov.unavailable_ranges, 2, "{label}: cov={cov:?}");
        assert!(cov.incomplete, "{label}");
    }

    // 3. Early-hit work bound: file 1 misses on line 1 and matches on line 2
    // while file 2 holds 50,000 non-matching rows; `--limit 1` stays in the
    // serial prefix and stops on row 2 without loading file 2's ranges.
    {
        let hit_lines = [
            serde_json::json!({
                "type": "user",
                "uuid": "h0",
                "sessionId": "first-hit",
                "timestamp": "2026-10-01T00:00:00Z",
                "message": {"role": "user", "content": "opening miss before hit"}
            }),
            serde_json::json!({
                "type": "user",
                "uuid": "h1",
                "sessionId": "first-hit",
                "timestamp": "2026-10-01T00:00:00Z",
                "message": {"role": "user", "content": "matchfixture early"}
            }),
        ]
        .map(|v| format!("{v}\n"))
        .concat();
        let other_line = serde_json::json!({
            "type": "user",
            "uuid": "o1",
            "sessionId": "huge-second",
            "timestamp": "2026-10-01T00:00:01Z",
            "message": {"role": "user", "content": "unrelated second file"}
        })
        .to_string()
            + "\n";
        let (_dir, mut store, _) =
            indexed_files(&CLAUDE, &[("01-hit", &hit_lines), ("02-huge", &other_line)]);
        store
            .db
            .execute_batch(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<50000)
                 INSERT INTO records SELECT 2,n.i+1,r.ts_ms,r.byte_off,r.byte_len,r.digest
                 FROM n JOIN records r ON r.transcript_id=2 AND r.line_no=1",
            )
            .unwrap();
        let fetched = Arc::new(AtomicUsize::new(0));
        let counter = fetched.clone();
        store
            .db
            .create_scalar_function("count_row", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
                counter.fetch_add(1, Ordering::Relaxed);
                ctx.get::<Vec<u8>>(0)
            })
            .unwrap();
        store
            .db
            .execute_batch(
                "CREATE TEMP VIEW records AS
                 SELECT transcript_id,line_no,ts_ms,byte_off,byte_len,count_row(digest) AS digest
                 FROM main.records",
            )
            .unwrap();
        let (hits, cov) = query::scan(
            &mut store.db,
            "matchfixture",
            &Filters {
                agent: vec![&CLAUDE],
                ..Filters::default()
            },
            1,
            None,
            ROOM,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(cov.records, 2);
        assert_eq!(cov.continuation.unwrap().at, (1, 3));
        assert_eq!(fetched.load(Ordering::Relaxed), 2);
    }

    // 4. Bounded parallel chunk scan (>64 serial prefix + >256 chunk size across
    // two files) preserves deterministic file/line order and exact cursor paging.
    {
        let make_file = |sid: &str, count: usize, hit_at: &[usize]| -> String {
            (1..=count)
                .map(|i| {
                    let body = if hit_at.contains(&i) {
                        format!("chunkneedle {sid} line {i}")
                    } else {
                        format!("filler {sid} line {i}")
                    };
                    serde_json::json!({
                        "type": "user",
                        "uuid": format!("{sid}-{i}"),
                        "sessionId": sid,
                        "timestamp": "2026-10-01T00:00:00Z",
                        "message": {"role": "user", "content": body}
                    })
                    .to_string()
                        + "\n"
                })
                .collect()
        };
        let f1 = make_file("chunk-a", 400, &[10, 320]);
        let f2 = make_file("chunk-b", 200, &[50, 190]);
        let (_dir, mut store, _) = indexed_files(&CLAUDE, &[("01-a", &f1), ("02-b", &f2)]);
        let filters = Filters {
            agent: vec![&CLAUDE],
            ..Filters::default()
        };
        let mut from: Option<Continuation> = None;
        let mut got = Vec::new();
        let (mut pages, mut records) = (0, 0);
        loop {
            assert!(pages < 20, "grep does not advance");
            let (hits, cov) = query::scan(
                &mut store.db,
                "chunkneedle",
                &filters,
                2,
                from.as_ref(),
                ROOM,
                Duration::from_secs(2),
            )
            .unwrap();
            for h in hits {
                got.push((h.session_id, h.line_no));
            }
            pages += 1;
            records += cov.records;
            if !cov.incomplete {
                break;
            }
            from = cov.continuation;
        }
        assert_eq!(records, 600, "every record is read on one page");
        assert_eq!(
            got,
            vec![
                ("01-a".into(), 10),
                ("01-a".into(), 320),
                ("02-b".into(), 50),
                ("02-b".into(), 190),
            ]
        );
        // A single scan finishing past the 64-row serial prefix inside the
        // chunk loop must end complete=true.
        let displayed = Arc::new(AtomicUsize::new(0));
        let counter = displayed.clone();
        store
            .db
            .create_scalar_function("count_display", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
                counter.fetch_add(1, Ordering::Relaxed);
                ctx.get::<String>(0)
            })
            .unwrap();
        store.db.execute_batch("CREATE TEMP VIEW transcripts AS SELECT id,file_id,agent,count_display(session_id) AS session_id,path FROM main.transcripts").unwrap();
        let (all_hits, all_cov) = query::scan(
            &mut store.db,
            "chunkneedle",
            &filters,
            100,
            None,
            ROOM,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(all_hits.len(), 4);
        assert_eq!(all_cov.records, 600);
        assert!(!all_cov.incomplete);
        // What a page prints is read for its hits, not for every record.
        assert!(displayed.load(Ordering::Relaxed) <= 10 * all_hits.len());
    }

    // 5. A single record larger than CHUNK_BYTES (2 MiB) right after the
    // 64-row serial prefix starts an empty chunk and still runs alone.
    {
        let mut big: String = (0..64)
            .map(|i| {
                serde_json::json!({
                    "type": "user",
                    "uuid": format!("big-pad-{i}"),
                    "sessionId": "big-chunk",
                    "timestamp": "2026-10-01T00:00:00Z",
                    "message": {"role": "user", "content": format!("ordinary filler {i}")}
                })
                .to_string()
                    + "\n"
            })
            .collect();
        let big_line = serde_json::json!({
            "type": "user",
            "uuid": "big-1",
            "sessionId": "big-chunk",
            "timestamp": "2026-10-01T00:00:02Z",
            "message": {"role": "user", "content": format!("hugechunkneedle {}", "z".repeat(2_200_000))}
        })
        .to_string()
            + "\n";
        big.push_str(&big_line);
        let (_dir, mut store, _) = indexed_files(&CLAUDE, &[("big", &big)]);
        let (hits, cov) = query::scan(
            &mut store.db,
            "hugechunkneedle",
            &Filters {
                agent: vec![&CLAUDE],
                ..Filters::default()
            },
            10,
            None,
            ROOM,
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(cov.records, 65);
        assert!(!cov.incomplete);
    }

    // 6. A compressed `.jsonl.zst` file extending past the 64-row serial
    // prefix completes in the chunk loop without empty-batch early exit.
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("codex");
        std::fs::create_dir(&root).unwrap();
        let mut raw = String::new();
        for i in 1..=80 {
            let body = if i == 75 {
                "zstchunkneedle match"
            } else {
                "zst filler line"
            };
            raw.push_str(
                &serde_json::json!({
                    "type": "response_item",
                    "timestamp": "2026-10-01T00:00:00Z",
                    "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": body}]}
                })
                .to_string(),
            );
            raw.push('\n');
        }
        let compressed = zstd::stream::encode_all(raw.as_bytes(), 1).unwrap();
        std::fs::write(root.join("rollout.jsonl.zst"), compressed).unwrap();
        let roots = [Root {
            source: RootKind::Agent(&CODEX),
            path: root,
        }];
        let mut store = sessidx::store::Store::open(&dir.path().join("index.db")).unwrap();
        store.refresh(&roots, false, None).unwrap();
        let (hits, cov) = query::scan(
            &mut store.db,
            "zstchunkneedle",
            &Filters {
                agent: vec![&CODEX],
                ..Filters::default()
            },
            10,
            None,
            ROOM,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!cov.incomplete);
    }
}

// Rules: fts_delete_scores
#[test]
fn deleting_transcripts_leaves_the_scores_of_a_fresh_index() {
    let line = |id: &str, text: &str| {
        format!(
            "{}\n",
            serde_json::json!({"type":"user","uuid":id,"sessionId":id,"message":{"role":"user","content":text}})
        )
    };
    let keep: String = [
        "API权限",
        "权限 api access control",
        "apple",
        "orange",
        "grape",
        "pear",
        "peach",
    ]
    .iter()
    .enumerate()
    .map(|(i, t)| line(&format!("u{i}"), t))
    .collect();
    // A deleted event may have no full-text document to remove.
    let removed = line("gone", &"unrelated ".repeat(180)) + &crate::common::withheld_output();

    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("keep", &keep), ("remove", &removed)]);
    let (_fresh, other, _) = indexed_files(&CLAUDE, &[("keep", &keep)]);
    let scores = |db: &rusqlite::Connection| {
        db.prepare("SELECT e.line_no,bm25(fts) FROM fts JOIN event_rows e ON e.id=fts.rowid WHERE fts MATCH ? ORDER BY 2,1")
            .unwrap().query_map([query::fts_query("权限 API").unwrap()],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,f64>(1)?)))
            .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    let counts: (i64, i64) = store
        .db
        .query_row(
            "SELECT (SELECT count(*) FROM event_rows),(SELECT count(*) FROM fts)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (9, 8));
    let expected = scores(&other.db);
    assert_eq!(expected.len(), 2);
    assert_ne!(scores(&store.db), expected);
    fs::remove_file(roots[0].path.join("remove.jsonl")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(scores(&store.db), expected);
    store
        .db
        .execute("INSERT INTO fts(fts) VALUES('optimize')", [])
        .unwrap();
    assert_eq!(scores(&store.db), expected);
}
