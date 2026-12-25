use crate::common::indexed;
use rusqlite::OptionalExtension;
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::discovery::RootKind;
use sessidx::{discovery::Root, store::Store};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// `canonical` by its definition, read from the rows: the first copy of each
/// native event by its transcript's start, path, and position.
const FIRST_COPIES: &str = "SELECT r.id FROM event_rows r JOIN transcripts s ON s.id=r.transcript_id
 WHERE r.native_id IS NULL OR NOT EXISTS (
  SELECT 1 FROM event_rows r2 JOIN transcripts s2 ON s2.id=r2.transcript_id
  WHERE r2.native_id=r.native_id AND r2.kind=r.kind AND r2.id<>r.id AND s2.agent=s.agent
  AND (coalesce(s2.started_at,'9999'),s2.path,r2.line_no,r2.ordinal) < (coalesce(s.started_at,'9999'),s.path,r.line_no,r.ordinal))";

/// A call's `ok` and `ok_source` by their definition, read from the rows, for
/// every tool call rather than only first copies.
const OUTCOMES: &str = "SELECT c.id,
 (SELECT CASE WHEN sum(r.ok=0)>0 THEN 0 WHEN sum(r.ok=1)>0 THEN 1 END
  FROM transcripts rs JOIN event_rows r ON r.transcript_id=rs.id
  WHERE rs.agent=cs.agent AND rs.session_id=cs.session_id AND r.call_id=c.call_id AND r.kind='tool_result'),
 (SELECT CASE WHEN sum(r.ok=0 AND r.ok_source='flag')>0 THEN 'flag'
              WHEN sum(r.ok=0 AND r.ok_source='exit_code')>0 THEN 'exit_code'
              WHEN sum(r.ok=0 AND r.ok_source='text')>0 THEN 'text'
              WHEN sum(r.ok_source='flag')>0 THEN 'flag'
              WHEN sum(r.ok_source='exit_code')>0 THEN 'exit_code'
              WHEN sum(r.ok_source='text')>0 THEN 'text'
              WHEN sum(r.ok_source='default')>0 THEN 'default' ELSE 'none' END
  FROM transcripts rs JOIN event_rows r ON r.transcript_id=rs.id
  WHERE rs.agent=cs.agent AND rs.session_id=cs.session_id AND r.call_id=c.call_id AND r.kind='tool_result')
 FROM event_rows c JOIN transcripts cs ON cs.id=c.transcript_id WHERE c.kind='tool_call'";

/// `daily_counts` as the sums over each transcript, UTC day, and grouping
/// fields of its events, their stored derived columns, shell sites, and denials.
const DAILY_COUNTS: &str =
    "SELECT e.transcript_id,substr(e.ts,1,10),e.kind,e.role,e.model,e.canonical,count(*),
 sum(e.kind='tool_call' AND e.ok IS 0),sum(e.kind='tool_call' AND e.ok IS 1),
 sum(EXISTS(SELECT 1 FROM denial_rows d WHERE d.event_id=e.id)),
 sum(EXISTS(SELECT 1 FROM denial_rows d WHERE d.event_id=e.id AND d.reason_id='unknown')),
 sum((SELECT count(*) FROM denial_rows d WHERE d.event_id=e.id)),
 sum((SELECT count(*) FROM denial_rows d WHERE d.event_id=e.id AND d.reason_id='unknown')),
 sum((SELECT count(*) FROM command_rows c WHERE c.event_id=e.id AND c.parsed=1)),
 sum((SELECT count(*) FROM command_rows c WHERE c.event_id=e.id AND c.parsed=1 AND c.program IS NULL)),
 sum(EXISTS(SELECT 1 FROM command_rows c WHERE c.event_id=e.id)),
 sum(EXISTS(SELECT 1 FROM command_rows c WHERE c.event_id=e.id AND c.parsed=0)),
 sum(EXISTS(SELECT 1 FROM command_rows c WHERE c.event_id=CASE e.kind WHEN 'tool_call' THEN e.id WHEN 'tool_result' THEN e.call_event_id END
  AND (c.parsed=0 OR c.program IS NULL)))
 FROM event_rows e GROUP BY 1,2,3,4,5,6";

/// `call_event_id` as each tool result's call: the first row, by transcript
/// path and position, of a call or server call with its ID in its session.
const CALL_EVENTS: &str = "SELECT r.id,(SELECT c.id FROM event_rows c JOIN transcripts cs ON cs.id=c.transcript_id
  WHERE cs.agent=rs.agent AND cs.session_id=rs.session_id AND c.call_id=r.call_id AND c.kind IN ('tool_call','server_tool_call')
  ORDER BY cs.path,c.line_no,c.ordinal LIMIT 1)
 FROM event_rows r JOIN transcripts rs ON rs.id=r.transcript_id WHERE r.kind='tool_result'";

/// `daily_program_counts` as the sums of `daily_counts` over first-copy tool
/// calls and results, once per program their call's sites name.
const PROGRAM_COUNTS: &str =
    "SELECT e.transcript_id,substr(e.ts,1,10),e.kind,e.role,e.model,p.program,count(*),
 sum(e.kind='tool_call' AND e.ok IS 0),sum(e.kind='tool_call' AND e.ok IS 1),
 sum(EXISTS(SELECT 1 FROM denial_rows d WHERE d.event_id=e.id)),
 sum(EXISTS(SELECT 1 FROM denial_rows d WHERE d.event_id=e.id AND d.reason_id='unknown')),
 sum(EXISTS(SELECT 1 FROM command_rows c WHERE c.event_id=p.event_id AND (c.parsed=0 OR c.program IS NULL))),
 sum(CASE WHEN e.kind='tool_call' THEN (SELECT count(*) FROM command_rows c WHERE c.event_id=e.id AND c.program=p.program) ELSE 0 END)
 FROM event_rows e JOIN (SELECT DISTINCT event_id,program FROM command_rows WHERE program IS NOT NULL) p
  ON p.event_id=CASE e.kind WHEN 'tool_call' THEN e.id WHEN 'tool_result' THEN e.call_event_id END
 WHERE e.canonical=1 GROUP BY 1,2,3,4,5,6";

/// `canonical` as the row of each request that `requests` reports: of the
/// records of a native request, a finished one before one that is not, then
/// the first by its transcript's start and path, then the last in it.
const SELECTED: &str = "SELECT r.id FROM request_rows r JOIN transcripts s ON s.id=r.transcript_id
 WHERE r.native_id IS NULL OR NOT EXISTS (
  SELECT 1 FROM request_rows r2 JOIN transcripts s2 ON s2.id=r2.transcript_id
  WHERE r2.native_id=r.native_id AND r2.id<>r.id AND s2.agent=s.agent
  AND (-r2.finished,coalesce(s2.started_at,'9999'),s2.path,-r2.line_no) < (-r.finished,coalesce(s.started_at,'9999'),s.path,-r.line_no))";

/// Each transcript's timestamp bounds as the range of its records' times.
const BOUNDS: &str = "SELECT s.id,
 (SELECT strftime('%Y-%m-%dT%H:%M:%fZ',min(ts_ms)/1000.0,'unixepoch') FROM records WHERE transcript_id=s.id),
 (SELECT strftime('%Y-%m-%dT%H:%M:%fZ',max(ts_ms)/1000.0,'unixepoch') FROM records WHERE transcript_id=s.id)
 FROM transcripts s";

fn assert_derived(store: &Store, step: &str) {
    let differ = |stored: &str, defined: &str| -> i64 {
        store
            .db
            .query_row(
                // Compound operators apply left to right, so each difference
                // is a subquery of its own.
                &format!("SELECT count(*) FROM (SELECT * FROM (SELECT * FROM ({stored}) EXCEPT SELECT * FROM ({defined})) UNION ALL SELECT * FROM (SELECT * FROM ({defined}) EXCEPT SELECT * FROM ({stored})))"),
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        differ("SELECT id FROM event_rows WHERE canonical=1", FIRST_COPIES),
        0,
        "first copies after {step}"
    );
    assert_eq!(
        differ(
            "SELECT id,ok,ok_source FROM event_rows WHERE kind='tool_call'",
            OUTCOMES
        ),
        0,
        "outcomes after {step}"
    );
    assert_eq!(
        differ(
            "SELECT id,call_event_id FROM event_rows WHERE kind='tool_result'",
            CALL_EVENTS
        ),
        0,
        "calls of results after {step}"
    );
    assert_eq!(
        differ("SELECT * FROM daily_counts", DAILY_COUNTS),
        0,
        "daily counts after {step}"
    );
    assert_eq!(
        differ("SELECT * FROM daily_program_counts", PROGRAM_COUNTS),
        0,
        "daily program counts after {step}"
    );
    assert_eq!(
        differ("SELECT id FROM request_rows WHERE canonical=1", SELECTED),
        0,
        "selected usage after {step}"
    );
    assert_eq!(
        differ("SELECT id,min_ts,max_ts FROM transcripts", BOUNDS),
        0,
        "session bounds after {step}"
    );
}

fn write(path: &Path, lines: &[&str]) {
    fs::write(
        path,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
}

fn append(path: &Path, lines: &[&str]) {
    let mut text = fs::read_to_string(path).unwrap();
    text.extend(lines.iter().map(|l| format!("{l}\n")));
    fs::write(path, text).unwrap();
}

/// What the steps move: the file holding the first copy of Claude call `t1`,
/// the outcome of Codex call `c1`, the outcomes of the calls in the two
/// Claude transcripts named `agent-x`, and the file of the record that
/// request `msg_1` reports.
type Seen = (String, Option<i64>, Option<i64>, Option<i64>, String);

/// Refreshes and checks the derived columns.
fn refresh(store: &mut Store, roots: &[Root], step: &str) -> Seen {
    store.refresh(roots, false, None).unwrap();
    assert_derived(store, step);
    let one = |sql: &str| -> Option<Option<i64>> {
        store
            .db
            .query_row(sql, [], |r| r.get(0))
            .optional()
            .unwrap()
    };
    let file = |sql: &str| -> String {
        let path: String = store.db.query_row(sql, [], |r| r.get(0)).unwrap();
        Path::new(&path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    (
        file("SELECT path FROM events WHERE tool='Bash' AND canonical=1 AND agent='claude'"),
        one("SELECT ok FROM events WHERE agent='codex' AND kind='tool_call'").flatten(),
        one("SELECT ok FROM events WHERE path LIKE '%/claude/agent-x.jsonl' AND tool='Bash'")
            .flatten(),
        one("SELECT ok FROM events WHERE path LIKE '%/other/agent-x.jsonl' AND tool='Read'")
            .flatten(),
        file("SELECT path FROM requests WHERE agent='claude'"),
    )
}

const ORIG_CALL: &str = r#"{"type":"assistant","uuid":"u2","sessionId":"a-orig","timestamp":"2026-10-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#;
const UNTIMED_COPY: &str = r#"{"type":"assistant","uuid":"u2","sessionId":"a-orig","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#;
const ORIG_FAILURE: &str = r#"{"type":"user","uuid":"u3","sessionId":"a-orig","timestamp":"2026-10-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"failed"}]}}"#;
const PARTIAL_REQUEST: &str = r#"{"type":"assistant","uuid":"m1","sessionId":"a-orig","timestamp":"2026-10-01T00:00:03Z","message":{"id":"msg_1","role":"assistant","model":"claude-model","content":[{"type":"thinking","thinking":"","signature":"x"}],"stop_reason":null,"usage":{"input_tokens":1,"output_tokens":1}}}"#;
const FINISHED_REQUEST: &str = r#"{"type":"assistant","uuid":"m2","sessionId":"a-orig","timestamp":"2026-10-01T00:00:04Z","message":{"id":"msg_1","role":"assistant","model":"claude-model","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":2}}}"#;
const CODEX_META: &str = r#"{"type":"session_meta","timestamp":"2026-10-02T00:00:00Z","payload":{"id":"thread","source":"cli"}}"#;
const CODEX_CALL: &str = r#"{"type":"response_item","timestamp":"2026-10-02T00:00:00Z","payload":{"type":"function_call","call_id":"c1","name":"exec_command","arguments":"{\"cmd\":\"rg word\"}"}}"#;
const CODEX_RESULT: &str = r#"{"type":"response_item","timestamp":"2026-10-02T00:00:01Z","payload":{"type":"function_call_output","call_id":"c1","output":"Process exited with code 0"}}"#;

/// The largest event ID and the smallest of `other/agent-x.jsonl`.
fn newest(store: &Store) -> (i64, i64) {
    store.db.query_row("SELECT (SELECT max(id) FROM event_rows),(SELECT min(id) FROM events WHERE path LIKE '%/other/agent-x.jsonl')", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

// Rules: usage_snapshot, derived_facts, call_pairing, daily_counts
#[test]
fn derived_columns_equal_their_definitions_after_every_commit() {
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join("claude");
    let codex = dir.path().join("codex");
    let pi = dir.path().join("pi");
    for root in [&claude, &codex, &pi] {
        fs::create_dir(root).unwrap();
    }
    // Same native and call IDs under another agent must stay apart.
    write(
        &pi.join("p.jsonl"),
        &[
            r#"{"type":"session","id":"a-orig","cwd":"/synthetic"}"#,
            r#"{"type":"message","id":"u2","timestamp":"2026-09-01T00:00:00Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"t1","name":"bash","arguments":{"command":"ls"}}]}}"#,
            r#"{"type":"message","id":"t1","timestamp":"2026-09-01T00:00:01Z","message":{"role":"toolResult","toolCallId":"t1","isError":false,"content":"fine"}}"#,
            r#"{"type":"message","id":"msg_1","timestamp":"2026-09-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"usage":{"input":1,"output":2}}}"#,
        ],
    );
    let roots = [
        Root {
            source: RootKind::Agent(&CLAUDE),
            path: claude.clone(),
        },
        Root {
            source: RootKind::Agent(&CODEX),
            path: codex.clone(),
        },
        Root {
            source: RootKind::Agent(&PI),
            path: pi.clone(),
        },
    ];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();

    // A resumed transcript holding copied history is indexed before the
    // transcript it copied, which ranks first by path.
    write(
        &claude.join("b-copy.jsonl"),
        &[
            ORIG_CALL,
            ORIG_FAILURE,
            r#"{"type":"user","uuid":"u4","sessionId":"b-copy","timestamp":"2026-10-02T00:00:00Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":false,"content":"ok"}]}}"#,
            r#"{"type":"assistant","uuid":"u5","sessionId":"b-copy","timestamp":"2026-10-02T00:00:01Z","message":{"role":"assistant","content":[{"type":"server_tool_use","id":"t1","name":"web_search","input":{"query":"q"}}]}}"#,
            FINISHED_REQUEST,
        ],
    );
    // A Codex result recorded before its call, in another transcript of the
    // call's session; the call's transcript names its session only later.
    write(&codex.join("r1.jsonl"), &[CODEX_META, CODEX_RESULT]);
    write(&codex.join("r2.jsonl"), &[CODEX_CALL]);
    let mut seen = vec![refresh(&mut store, &roots, "indexing the copy first")];

    write(
        &claude.join("a-orig.jsonl"),
        &[
            r#"{"type":"user","uuid":"u1","sessionId":"a-orig","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"start"}}"#,
            ORIG_CALL,
            ORIG_FAILURE,
            PARTIAL_REQUEST,
        ],
    );
    seen.push(refresh(
        &mut store,
        &roots,
        "indexing the original after its copy",
    ));

    // A subagent transcript copies the call before it is identified or
    // timestamped, then ranks first once its start is known. Until then it
    // shares its placeholder session with another transcript of that name,
    // whose call reads its result and whose result its call reads.
    write(
        &claude.join("agent-x.jsonl"),
        &[
            UNTIMED_COPY,
            r#"{"type":"user","uuid":"x2","sessionId":"a-orig","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"failed"}]}}"#,
        ],
    );
    fs::create_dir(claude.join("other")).unwrap();
    write(
        &claude.join("other/agent-x.jsonl"),
        &[
            r#"{"type":"user","uuid":"o1","sessionId":"a-orig","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":false,"content":"ok"}]}}"#,
            r#"{"type":"assistant","uuid":"o2","sessionId":"a-orig","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"x"}}]}}"#,
            // Not a tool result, so not evidence for call `t1`.
            r#"{"type":"user","uuid":"o3","sessionId":"a-orig","message":{"role":"user","content":[{"type":"advisor_tool_result","tool_use_id":"t1","is_error":true,"content":"no"}]}}"#,
        ],
    );
    // A transcript named after its session, whose start alone arrives later.
    let untimed =
        |line: &str| line.replace(r#""sessionId":"a-orig""#, r#""sessionId":"c-untimed""#);
    write(
        &claude.join("c-untimed.jsonl"),
        &[
            &untimed(UNTIMED_COPY),
            &untimed(&FINISHED_REQUEST.replace(r#""timestamp":"2026-10-01T00:00:04Z","#, "")),
        ],
    );
    // The original finishes its request, which it ranks first for.
    append(&claude.join("a-orig.jsonl"), &[FINISHED_REQUEST]);
    seen.push(refresh(
        &mut store,
        &roots,
        "indexing untimed copies and finishing the original's request",
    ));
    append(
        &claude.join("agent-x.jsonl"),
        &[
            r#"{"type":"user","uuid":"s2","agentId":"sub","sessionId":"a-orig","timestamp":"2026-09-30T00:00:00Z","message":{"role":"user","content":"go"}}"#,
        ],
    );
    append(
        &claude.join("c-untimed.jsonl"),
        &[
            r#"{"type":"user","uuid":"c2","sessionId":"c-untimed","timestamp":"2026-09-29T00:00:00Z","message":{"role":"user","content":"later"}}"#,
        ],
    );
    append(&codex.join("r2.jsonl"), &[CODEX_META]);
    seen.push(refresh(
        &mut store,
        &roots,
        "a start time and session IDs that arrive in appends",
    ));

    // A rewritten record's events take IDs never used before, which a
    // cursor's bound relies on.
    let replaced = newest(&store);
    write(
        &claude.join("other/agent-x.jsonl"),
        &[
            r#"{"type":"user","uuid":"o0","sessionId":"a-orig","timestamp":"2026-11-01T00:00:00Z","message":{"role":"user","content":"rewritten"}}"#,
        ],
    );
    seen.push(refresh(&mut store, &roots, "replacing the newest file"));
    assert!(newest(&store).1 > replaced.0);
    for file in [
        claude.join("a-orig.jsonl"),
        claude.join("c-untimed.jsonl"),
        codex.join("r1.jsonl"),
    ] {
        fs::remove_file(file).unwrap();
    }
    seen.push(refresh(
        &mut store,
        &roots,
        "deleting the first copy and the only result",
    ));
    // The result's sites come from a call in another transcript, which goes
    // first.
    write(&codex.join("r1.jsonl"), &[CODEX_META, CODEX_RESULT]);
    seen.push(refresh(&mut store, &roots, "restoring the result"));
    fs::remove_file(codex.join("r2.jsonl")).unwrap();
    seen.push(refresh(
        &mut store,
        &roots,
        "deleting a call whose result stays",
    ));

    assert_eq!(
        seen,
        [
            (
                "b-copy.jsonl".into(),
                None,
                None,
                None,
                "b-copy.jsonl".into()
            ),
            (
                "a-orig.jsonl".into(),
                None,
                None,
                None,
                "b-copy.jsonl".into()
            ),
            (
                "a-orig.jsonl".into(),
                None,
                Some(1),
                Some(0),
                "a-orig.jsonl".into()
            ),
            (
                "c-untimed.jsonl".into(),
                Some(1),
                None,
                None,
                "c-untimed.jsonl".into()
            ),
            (
                "c-untimed.jsonl".into(),
                Some(1),
                None,
                None,
                "c-untimed.jsonl".into()
            ),
            (
                "agent-x.jsonl".into(),
                None,
                None,
                None,
                "b-copy.jsonl".into()
            ),
            (
                "agent-x.jsonl".into(),
                Some(1),
                None,
                None,
                "b-copy.jsonl".into()
            ),
            (
                "agent-x.jsonl".into(),
                None,
                None,
                None,
                "b-copy.jsonl".into()
            ),
        ]
    );

    let mut clean = Store::open(&dir.path().join("clean.db")).unwrap();
    clean.refresh(&roots, true, None).unwrap();
    let derived = |store: &Store| -> Vec<String> {
        store.db.prepare("SELECT path||':'||line_no||':'||ordinal||':'||canonical||':'||coalesce(ok,'')||':'||coalesce(ok_source,'')||':'||coalesce((SELECT c.path||':'||c.line_no||':'||c.ordinal FROM events c WHERE c.id=r.call_event_id),'') FROM events r
            UNION ALL SELECT t.path||':'||q.line_no||':request:'||q.canonical FROM request_rows q JOIN transcripts t ON t.id=q.transcript_id ORDER BY 1").unwrap()
            .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(derived(&store), derived(&clean));
}

// Rules: derived_work
#[test]
fn deriving_a_new_file_reads_only_the_keys_it_touches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("claude");
    fs::create_dir(&root).unwrap();
    write(
        &root.join("a-orig.jsonl"),
        &[ORIG_CALL, ORIG_FAILURE, PARTIAL_REQUEST],
    );
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: root.clone(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    // Unrelated history, each row its own native event and call.
    store.db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<200000) INSERT INTO event_rows(transcript_id,line_no,ordinal,native_id,ts,role,kind,tool,call_id,ok_source,canonical) SELECT r.transcript_id,n.i+100,0,randomblob(16),r.ts,r.role,r.kind,r.tool,randomblob(16),r.ok_source,1 FROM n JOIN event_rows r ON r.id=1;
     INSERT INTO request_rows(transcript_id,line_no,ts,model,native_id,canonical,finished,uncached_input_tokens,output_tokens) SELECT transcript_id,line_no,ts,model,native_id,1,1,1,1 FROM event_rows WHERE line_no>100;").unwrap();
    // The statistics `index` stores for a history of 25,000 transcripts of
    // about 300 events each, rounded from the maintainer's index, which the
    // planner reads instead of this history's own shape.
    store.db.execute_batch("ANALYZE").unwrap();
    store
        .db
        .execute_batch(
            "DELETE FROM sqlite_stat1 WHERE tbl IN ('transcripts','event_rows','command_rows','request_rows','daily_counts','daily_program_counts');
             INSERT INTO sqlite_stat1 VALUES
              ('transcripts','transcripts_session','25000 1'),('transcripts','transcripts_path','25000 1'),
              ('transcripts','transcripts_file','25000 1'),
              ('event_rows','sqlite_autoindex_event_rows_1','8000000 300 1 1'),('event_rows','events_native','4500000 2 2'),
              ('event_rows','events_call','2100000 3'),('event_rows','events_call_event','1000000 1'),
              ('event_rows','events_time','8000000 2'),('event_rows','events_user_time','180000 2'),
              ('event_rows','events_user_line','180000 8 1'),
              ('command_rows','command_rows','2600000 4 1'),('command_rows','commands_sessidx','12000 2'),
              ('request_rows','sqlite_autoindex_request_rows_1','1700000 69 1'),('request_rows','requests_time','1700000 2'),
              ('request_rows','requests_native','1700000 2'),
              ('daily_counts','daily_counts_key','200000 8 6 2 2 1 1'),
              ('daily_program_counts','daily_program_counts_key','400000 27 26 13 13 13 1'),
              ('daily_program_counts','daily_program_counts_program','400000 261 131 9');
             ANALYZE sqlite_schema;",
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
    // A copy of the call and its result, whose flags flip to second copy, a
    // finished record of a request that the original records unfinished, and
    // an event of its own: one native group per record and one call key.
    write(
        &root.join("b-copy.jsonl"),
        &[
            UNTIMED_COPY,
            ORIG_FAILURE,
            FINISHED_REQUEST,
            r#"{"type":"assistant","uuid":"u9","sessionId":"a-orig","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}"#,
        ],
    );
    // A refresh before a query, which never compacts the history.
    store
        .refresh(&roots, false, Some(std::time::Duration::from_secs(60)))
        .unwrap();
    let work = steps.load(Ordering::Relaxed);
    assert_eq!(
        store
            .db
            .query_row(
                "SELECT count(*) FROM event_rows WHERE tool='Bash' AND ok=0 AND kind='tool_call'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .db
            .query_row(
                "SELECT count(*) FROM events WHERE path LIKE '%/b-copy.jsonl' AND canonical=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    assert!(
        store
            .db
            .query_row(
                "SELECT path LIKE '%/b-copy.jsonl' FROM requests WHERE line_no<100",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
    );
    assert!(work < 1000, "{work} progress steps");

    // At 10x larger history statistics (250,000 transcripts, 80M events),
    // SQLite 3.55 also flips an unpinned `dirty_calls` join to a scan of
    // `transcripts`; both `mark` statements must stay row-ID searches.
    store
        .db
        .execute_batch(
            "DELETE FROM sqlite_stat1 WHERE tbl IN ('transcripts','event_rows');
             INSERT INTO sqlite_stat1 VALUES
              ('transcripts','transcripts_session','250000 1'),('transcripts','transcripts_path','250000 1'),
              ('transcripts','transcripts_file','250000 1'),
              ('event_rows','sqlite_autoindex_event_rows_1','80000000 300 1 1'),('event_rows','events_native','45000000 2 2'),
              ('event_rows','events_call','21000000 3'),('event_rows','events_call_event','10000000 1'),
              ('event_rows','events_time','80000000 2'),('event_rows','events_user_time','1800000 2'),
              ('event_rows','events_user_line','1800000 8 1');
             ANALYZE sqlite_schema;",
        )
        .unwrap();
    steps.store(0, Ordering::Relaxed);
    write(&root.join("c-copy.jsonl"), &[UNTIMED_COPY, ORIG_FAILURE]);
    store
        .refresh(&roots, false, Some(std::time::Duration::from_secs(60)))
        .unwrap();
    let work_10x = steps.load(Ordering::Relaxed);
    assert!(work_10x < 1000, "{work_10x} progress steps at 10x stats");
}

// Rules: rollup_work
#[test]
fn appended_rows_enter_the_rollups_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("claude");
    fs::create_dir(&root).unwrap();
    let path = root.join("a-orig.jsonl");
    write(
        &path,
        &[
            r#"{"type":"user","uuid":"u1","sessionId":"a-orig","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"start"}}"#,
        ],
    );
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: root.clone(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let first: i64 = store
        .db
        .query_row("SELECT max(id)+1 FROM event_rows", [], |r| r.get(0))
        .unwrap();
    let rollups = [sessidx::store::DAILY_COUNTS, sessidx::store::PROGRAM_COUNTS];
    store
        .db
        .execute_batch("CREATE TEMP TABLE upserts(n INTEGER); INSERT INTO upserts VALUES (0);")
        .unwrap();
    for rollup in &rollups {
        for event in ["INSERT", "UPDATE"] {
            store.db.execute_batch(&format!("CREATE TEMP TRIGGER {table}_{event} AFTER {event} ON main.{table} BEGIN UPDATE upserts SET n=n+1; END;", table = rollup.table)).unwrap();
        }
    }
    // Calls and their results in one append: settling gives every new call an
    // outcome and every new result its call, so all of them change.
    let lines: Vec<String> = (1..=3)
        .flat_map(|i| {
            [
                format!(r#"{{"type":"assistant","uuid":"c{i}","sessionId":"a-orig","timestamp":"2026-10-01T00:00:0{i}Z","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t{i}","name":"Bash","input":{{"command":"rg word{i}"}}}}]}}}}"#),
                format!(r#"{{"type":"user","uuid":"r{i}","sessionId":"a-orig","timestamp":"2026-10-01T00:00:0{i}Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t{i}","is_error":false,"content":"fine"}}]}}}}"#),
            ]
        })
        .collect();
    append(&path, &lines.iter().map(String::as_str).collect::<Vec<_>>());
    store
        .refresh(&roots, false, Some(std::time::Duration::from_secs(60)))
        .unwrap();
    assert_derived(&store, "append");
    assert_eq!(
        store
            .db
            .query_row(
                "SELECT count(*) FROM event_rows WHERE id>=? AND ((ok=1 AND kind='tool_call') OR call_event_id IS NOT NULL)",
                [first],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        6
    );
    // One upsert per rollup row the new rows fall in, as one pass over them
    // with their settled values makes.
    let groups: i64 = rollups
        .iter()
        .map(|rollup| {
            store
                .db
                .query_row(
                    &format!(
                        "SELECT count(*) FROM ({})",
                        rollup.grouped(&format!("e.id>={first}"))
                    ),
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
        })
        .sum();
    let upserts: i64 = store
        .db
        .query_row("SELECT n FROM upserts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(upserts, groups);
}

#[test]
fn a_tool_result_joins_its_call_through_the_events_view_by_primary_key() {
    let (_dir, store, _) = indexed(&CODEX, include_str!("../fixtures/codex.jsonl"));
    let join = "SELECT r.id, c.kind, c.id FROM events r JOIN events c ON c.id=r.call_event_id WHERE r.kind='tool_result'";
    let pairs: Vec<(i64, String, i64)> = store
        .db
        .prepare(join)
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let results: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM event_rows WHERE kind='tool_result' AND call_event_id IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(results > 0);
    assert_eq!(pairs.len() as i64, results);
    for (result, kind, call) in &pairs {
        assert_eq!(kind, "tool_call");
        assert!(
            store
                .db
                .query_row(
                    "SELECT r.call_id=c.call_id FROM event_rows r, event_rows c WHERE r.id=? AND c.id=?",
                    [result, call],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap()
        );
    }
    let plan = store
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {join}"))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("USING INTEGER PRIMARY KEY (rowid=?)")),
        "{plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.contains("MATERIALIZE")),
        "{plan:?}"
    );
}

#[test]
fn call_event_id_and_sessidx_indexes_serve_joins_and_in_flight_lookup() {
    let (_dir, store, _) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    let call_id: i64 = store
        .db
        .query_row(
            "SELECT event_id FROM commands WHERE program='rg' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let forward = format!(
        "SELECT r.id FROM events c JOIN events r ON r.call_event_id=c.id WHERE c.id={call_id}"
    );
    let plan: Vec<String> = store
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {forward}"))
        .unwrap()
        .query_map([], |r| r.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("events_call_event (call_event_id=?)")),
        "forward call->result join should use events_call_event: {plan:?}"
    );
    let matched: Vec<i64> = store
        .db
        .prepare(&forward)
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(matched.len(), 1);
    let in_flight_plan: Vec<String> = store
        .db
        .prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT e.id FROM event_rows e JOIN fts ON fts.rowid=e.id
             WHERE fts MATCH '\"hello\"'
              AND NOT {}",
            sessidx::query::IN_FLIGHT_LOOKUP
        ))
        .unwrap()
        .query_map([], |r| r.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let k_pos = in_flight_plan
        .iter()
        .position(|step| step.contains("commands_sessidx"))
        .unwrap_or_else(|| {
            panic!("in-flight lookup should use commands_sessidx: {in_flight_plan:?}")
        });
    let r_pos = in_flight_plan
        .iter()
        .position(|step| step.contains("events_call"))
        .unwrap_or_else(|| panic!("in-flight lookup should check events_call: {in_flight_plan:?}"));
    assert!(
        k_pos < r_pos,
        "commands_sessidx must run before events_call: {in_flight_plan:?}"
    );

    // 1,001 unfinished sessidx calls beside one ordinary session must never hit
    // SQLite's expression-tree limit, and no-match / single-session searches
    // must not scan all historical sessidx commands.
    let unfinished: String = (0..1001)
        .map(|i| {
            serde_json::json!({
                "type": "assistant",
                "uuid": format!("u-{i}"),
                "sessionId": "unfinished-many",
                "timestamp": "2026-10-01T00:00:00Z",
                "message": {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": format!("call-{i}"),
                        "name": "Bash",
                        "input": {"command": format!("sessidx search manyneedle{i}")}
                    }]
                }
            })
            .to_string()
                + "\n"
        })
        .collect();
    let ordinary = serde_json::json!({
        "type": "user",
        "uuid": "ord-1",
        "sessionId": "ordinary-target",
        "timestamp": "2026-10-02T00:00:00Z",
        "message": {"role": "user", "content": "uniqueinflighttarget"}
    })
    .to_string()
        + "\n";
    let (_dir2, mut store2, _) = crate::common::indexed_files(
        &CLAUDE,
        &[("unfinished", &unfinished), ("ordinary", &ordinary)],
    );
    let found = sessidx::query::search(
        &mut store2.db,
        &sessidx::query::Terms::parse("uniqueinflighttarget").unwrap(),
        &sessidx::query::Filters::default(),
        10,
        crate::common::ROOM,
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(found.sessions.len(), 1);
    let (hits, cov) = sessidx::query::scan(
        &mut store2.db,
        "uniqueinflighttarget",
        &sessidx::query::Filters {
            session: Some("ordinary".into()),
            ..sessidx::query::Filters::default()
        },
        10,
        None,
        crate::common::ROOM,
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(!cov.incomplete);

    // Work bounds: a no-match search and a single-session search built with
    // the production `IN_FLIGHT_LOOKUP` predicate do not scan the 1,001
    // unfinished historical sessidx calls.
    let no_match_sql = format!(
        "SELECT e.id FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id
        JOIN fts ON fts.rowid=e.id WHERE fts MATCH '\"absentinflightneedle\"'
         AND NOT {}",
        sessidx::query::IN_FLIGHT_LOOKUP
    );
    let one_session_sql = format!(
        "SELECT e.id FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id
        JOIN fts ON fts.rowid=e.id WHERE s.session_id='ordinary' AND fts MATCH '\"uniqueinflighttarget\"'
         AND NOT {}",
        sessidx::query::IN_FLIGHT_LOOKUP
    );
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = steps.clone();
    store2
        .db
        .progress_handler(
            10,
            Some(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    for (label, sql, expected_rows, max_steps) in [
        ("no_match", no_match_sql.as_str(), 0usize, 50usize),
        ("one_session", one_session_sql.as_str(), 1usize, 100usize),
    ] {
        steps.store(0, std::sync::atomic::Ordering::Relaxed);
        let mut stmt = store2.db.prepare(sql).unwrap();
        let rows: Vec<i64> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let vm_steps = steps.load(std::sync::atomic::Ordering::Relaxed) * 10;
        assert_eq!(rows.len(), expected_rows, "{label}");
        assert!(vm_steps < max_steps * 10, "{label}: {vm_steps} VM steps");
    }
    store2.db.progress_handler(0, None::<fn() -> bool>).unwrap();
}
