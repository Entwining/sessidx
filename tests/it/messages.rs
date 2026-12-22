use crate::common::{body, indexed, indexed_files, search_hits};
use serde_json::Value;
use sessidx::adapters::{CLAUDE, CODEX, PI, Transcript};
use sessidx::{
    model::{EventKind, SessionKind, State},
    query::{self, Filters},
    store::Store,
};
use std::fs;

#[test]
fn native_message_fragments_empty_replies_summary_and_history_dedup() {
    let (_dir, mut store, roots) = indexed(&CLAUDE, include_str!("../fixtures/structure.jsonl"));
    let scalar =
        |store: &Store, sql: &str| store.db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM canonical_events WHERE kind='message' AND role='assistant'"
        ),
        2
    );
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM events WHERE kind='message' AND model='<synthetic>'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM canonical_events WHERE kind='message' AND role='user'"
        ),
        2
    );
    fs::copy(
        roots[0].path.join("session.jsonl"),
        roots[0].path.join("copied.jsonl"),
    )
    .unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM canonical_events WHERE kind='message' AND role='user'"
        ),
        2
    );
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM events WHERE kind='message' AND role='user'"
        ),
        4
    );
}

#[test]
fn full_text_rows_hold_each_fragment_text_not_the_joined_message() {
    let (_dir, store, _) = indexed(&CLAUDE, include_str!("../fixtures/fragments.jsonl"));
    let rows = |sql: &str| {
        store
            .db
            .prepare(sql)
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let matched = "id IN (SELECT rowid FROM fts WHERE fts MATCH '\"visible\"')";
    assert_eq!(
        rows(&format!(
            "SELECT line_no, canonical FROM events WHERE {matched}"
        )),
        [(2, 0)]
    );
    assert_eq!(
        rows(&format!(
            "SELECT line_no, canonical FROM canonical_events WHERE {matched}"
        )),
        []
    );
    assert_eq!(
        rows("SELECT line_no, canonical FROM canonical_events WHERE text LIKE '%visible%'"),
        [(1, 1)]
    );
}

#[test]
fn canonical_message_text_joins_its_fragments_in_the_kept_transcript() {
    let fragments = include_str!("../fixtures/fragments.jsonl");
    let resumed = format!(
        "{fragments}{}\n",
        r#"{"type":"assistant","uuid":"r1","sessionId":"fragments","timestamp":"2026-10-01T00:00:08Z","message":{"id":"msg-thinking-first","role":"assistant","model":"claude-x","content":[{"type":"text","text":"copy only"}]}}"#
    );
    let (_dir, store, _) =
        indexed_files(&CLAUDE, &[("fragments", fragments), ("resumed", &resumed)]);
    let rows = store
        .db
        .prepare("SELECT path, line_no, text FROM canonical_events WHERE (kind='message' AND role='assistant') OR kind='tool_result' ORDER BY line_no")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?.ends_with("/fragments.jsonl"),
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            (true, 1, "the visible answer".to_owned()),
            (true, 3, "text first".to_owned()),
            (true, 5, "same output".to_owned()),
            (true, 7, "part one\npart two".to_owned()),
            (true, 9, String::new()),
        ]
    );
    let columns = |view: &str| {
        store
            .db
            .prepare(&format!("SELECT name FROM pragma_table_info('{view}')"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(columns("canonical_events"), columns("events"));
    let plan = store
        .db
        .prepare("EXPLAIN QUERY PLAN SELECT text FROM canonical_events WHERE kind='message'")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    for probe in [
        "SEARCH canonical_events_fragment USING INDEX events_native (native_id=? AND kind=?)",
        "SEARCH canonical_events_repeat USING INDEX events_native (native_id=? AND kind=? AND rowid<?)",
    ] {
        assert!(plan.iter().any(|s| s == probe), "{plan:?}");
    }
}

#[test]
fn pi_empty_response_and_explicit_message_model_override() {
    let records = [
        serde_json::json!({"type":"model_change","modelId":"last-model"}),
        serde_json::json!({"type":"message","id":"empty-attempt","message":{"role":"assistant","model":"new-model","content":[]}}),
        serde_json::json!({"type":"message","id":"retry-attempt","message":{"role":"assistant","content":[{"type":"text","text":"retry"}]}}),
    ];
    let (_, store, _) = indexed(
        &PI,
        &(records
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"),
    );
    let count: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM canonical_events WHERE kind='message' AND model='new-model'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn attribution_native_denials_children_and_retry_negative_control() {
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/attribution.json")).unwrap();
    for h in [&CLAUDE, &CODEX, &PI] {
        // The indexer seeds a Claude transcript's identity from its file name.
        let mut s = Transcript::new(
            h,
            State {
                session_id: sessidx::redaction::Label::new("delegated"),
                ..State::default()
            },
        );
        let es: Vec<_> = fixtures[h.name]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|v| s.parse(v))
            .collect();
        if h == &CLAUDE {
            assert_eq!(s.state.session_kind, SessionKind::Subagent);
            assert_eq!(s.state.session_kind_source, "isSidechain");
            assert_eq!(
                es.iter()
                    .flat_map(|e| &e.denials)
                    .filter(|d| d.source == "classifier")
                    .count(),
                1
            );
            assert_eq!(
                es.iter()
                    .flat_map(|e| &e.denials)
                    .filter(|d| d.source == "hook" && d.reason_id == "rg_include")
                    .count(),
                1
            );
            assert!(
                es.iter()
                    .filter(|e| &*e.role == "user")
                    .all(|e| e.denials.is_empty())
            );
        } else if h == &CODEX {
            assert_eq!(&*s.state.session_id, "child-thread");
            assert_eq!(s.state.parent_id.as_deref(), Some("parent-thread"));
            assert_eq!(es.iter().filter(|e| &*e.role == "assistant").count(), 2);
        } else {
            assert_eq!(s.state.parent_id.as_deref(), Some("pi-parent"));
            assert_eq!(
                es.iter()
                    .flat_map(|e| &e.denials)
                    .filter(|d| d.source == "guard" && d.reason_id == "rg_include")
                    .count(),
                1
            );
            assert_eq!(
                es.iter().filter(|e| e.kind == EventKind::ToolCall).count(),
                0
            );
        }
    }
}

#[test]
fn native_copy_ownership_uses_origin_time_before_filename() {
    let (_dir, mut store, roots) = indexed_files(
        &CLAUDE,
        &[(
            "origin",
            "{\"type\":\"user\",\"uuid\":\"shared-native\",\"sessionId\":\"origin\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"same\"}}\n",
        )],
    );
    fs::write(roots[0].path.join("aaa-copy.jsonl"), "{\"type\":\"system\",\"timestamp\":\"2026-02-01T00:00:00Z\"}\n{\"type\":\"user\",\"uuid\":\"shared-native\",\"sessionId\":\"copy\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"same\"}}\n{\"type\":\"user\",\"uuid\":\"new-native\",\"sessionId\":\"copy\",\"timestamp\":\"2026-02-01T00:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"new\"}}\n").unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(
        store
            .db
            .query_row(
                "SELECT count(*) FROM canonical_events WHERE session_id='origin'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn inherited_models_change_retrospective_group_counts() {
    for (agent, content, model, kind, role) in [
        (
            &CLAUDE,
            include_str!("../fixtures/claude.jsonl"),
            "claude-sonnet",
            "message",
            "user",
        ),
        (
            &CODEX,
            include_str!("../fixtures/codex.jsonl"),
            "gpt-fixture",
            "tool_call",
            "assistant",
        ),
        (
            &PI,
            include_str!("../fixtures/pi.jsonl"),
            "pi-model",
            "tool_result",
            "tool",
        ),
    ] {
        let (_, store, _) = indexed(agent, content);
        let n: i64 = store
            .db
            .query_row(
                "SELECT count(*) FROM canonical_events WHERE model=? AND kind=? AND role=?",
                [model, kind, role],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{agent:?}");
    }
}

#[test]
fn a_copied_codex_call_counts_once_and_distinct_pi_calls_sharing_a_short_id_do_not_merge() {
    let call = r#"{"timestamp":"2026-10-01T00:00:00Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"call_copied","arguments":"{\"cmd\":\"ls\"}"}}"#;
    let output = r#"{"timestamp":"2026-10-01T00:00:01Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_copied","output":"ok"}}"#;
    let rollout = |id: &str| {
        format!(
            "{{\"timestamp\":\"2026-10-01T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"source\":\"cli\"}}}}\n{call}\n{output}\n"
        )
    };
    let (_dir, codex, _) = indexed_files(
        &CODEX,
        &[
            ("rollout-a", &rollout("thread-a")),
            ("rollout-b", &rollout("thread-b")),
        ],
    );
    // Pi writes parallel calls as blocks of one record.
    let pi_calls = |record: &str, commands: &[&str]| {
        let blocks: Vec<_> = commands
            .iter()
            .map(|c| serde_json::json!({"type":"toolCall","id":"abc123","name":"bash","arguments":{"command":c}}))
            .collect();
        serde_json::json!({"type":"message","id":record,"timestamp":"2026-10-01T00:00:00Z","message":{"role":"assistant","content":blocks}}).to_string() + "\n"
    };
    // A later call in the same session can reuse the ID, so each result
    // answers the call before it.
    let pi_result = |record: &str, failed: bool| {
        serde_json::json!({"type":"message","id":record,"message":{"role":"toolResult","toolCallId":"abc123","toolName":"bash","isError":failed,"content":[]}}).to_string() + "\n"
    };
    let (_dir, pi, _) = indexed_files(
        &PI,
        &[
            ("pi-a", &pi_calls("rec00001", &["ls"])),
            ("pi-b", &pi_calls("rec00002", &["pwd", "date"])),
            (
                "pi-c",
                &[
                    pi_calls("rec00003", &["false"]),
                    pi_result("rec00004", true),
                    pi_calls("rec00005", &["true"]),
                    pi_result("rec00006", false),
                ]
                .concat(),
            ),
        ],
    );
    let canonical = |store: &sessidx::store::Store, kind: &str| -> i64 {
        store
            .db
            .query_row(
                "SELECT count(*) FROM canonical_events WHERE kind=?",
                [kind],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(canonical(&codex, "tool_call"), 1);
    assert_eq!(canonical(&codex, "tool_result"), 1);
    assert_eq!(canonical(&pi, "tool_call"), 5);
    let outcomes: Vec<Option<i64>> = pi
        .db
        .prepare("SELECT ok FROM call_outcomes WHERE path LIKE '%pi-c%' ORDER BY line_no")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(outcomes, [Some(0), Some(1)]);
}

#[test]
fn a_codex_review_thread_stores_no_quoted_conversation() {
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/codex-review.json")).unwrap();
    let lines = |name: &str| -> Vec<String> {
        let records = fixture[name].as_array().unwrap();
        records.iter().map(|r| format!("{r}\n")).collect()
    };
    let (review, ordinary) = (lines("review"), lines("ordinary"));
    // Up to the request that leaves a quotation open: a later refresh still
    // knows the thread and that the quotation goes on.
    let (_dir, mut store, roots) = indexed_files(
        &CODEX,
        &[
            ("review", &review[..7].concat()),
            ("ordinary", &ordinary.concat()),
        ],
    );
    fs::write(roots[0].path.join("review.jsonl"), review.concat()).unwrap();
    store.refresh(&roots, false, None).unwrap();

    let stored: Vec<(String, bool)> = store
        .db
        .prepare("SELECT text,text_truncated FROM events WHERE kind='message' ORDER BY ts,line_no")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let whole = |text: &str| (text.to_owned(), false);
    let cut = |text: &str| (text.to_owned(), true);
    assert_eq!(
        stored,
        [
            cut("Assess the planned action, first request."),
            whole("A note between two quotations."),
            whole(">>> TRANSCRIPT START\n\nThe verdict: verdictword."),
            cut("Assess the planned action, follow-up."),
            whole("A note without a quotation.\nIts second part: plainsecond."),
            cut("Assess the planned action, split request."),
            cut(""),
            cut(""),
            whole("A note after the quotation."),
            whole("Look at what I pasted.\n>>> TRANSCRIPT START\n\nuser: pastedword\n"),
            whole("And a note after it."),
        ]
    );
    for word in [
        "quotedfirst",
        "quotedplan",
        "quotedretained",
        "quoteddelta",
        "quotedopen",
        "quotedmiddle",
        "quotedclosing",
        "quotedaction",
    ] {
        let hits = search_hits(&mut store.db, word, &Filters::default(), 10).unwrap();
        assert!(hits.is_empty(), "{word}");
    }

    let target = format!("{}:2", roots[0].path.join("review.jsonl").display());
    let (messages, _) =
        query::show_messages_snapshot(&store.db, &target, 0, None, 10, None, None, i64::MAX)
            .unwrap();
    assert!(matches!(
        messages[0].body,
        query::Body::Message {
            truncated: true,
            ..
        }
    ));
    let (whole, _) = query::show(&store.db, &target, 0, 10, None).unwrap();
    assert!(body(&whole[0]).contains("quotedplan"));

    // The messages that only continue a quotation are still there to read.
    let thread = roots[0].path.join("review.jsonl").display().to_string();
    let (messages, _) =
        query::show_messages_snapshot(&store.db, &thread, 0, None, 20, None, None, i64::MAX)
            .unwrap();
    let empty: Vec<bool> = (messages.iter())
        .filter_map(|m| match &m.body {
            query::Body::Message { text, truncated } if text.is_empty() => Some(*truncated),
            _ => None,
        })
        .collect();
    assert_eq!(empty, [true, true]);
}
