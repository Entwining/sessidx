use crate::common::{denials, indexed, indexed_files, parse_one, search_hits, transcript};
use serde_json::{Value, json};
use sessidx::adapters::{CLAUDE, CODEX, PI, Transcript};
use sessidx::{
    model::{Item, SessionKind, State},
    query::{self, Filters, Role},
    store::Store,
};
use std::fs;

// Rules: claude_compaction, native_history_dedup
#[test]
fn native_message_fragments_empty_replies_summary_and_history_dedup() {
    let (_dir, mut store, roots) = indexed(&CLAUDE, include_str!("../fixtures/structure.jsonl"));
    let scalar =
        |store: &Store, sql: &str| store.db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM events WHERE canonical=1 AND kind='message' AND role='assistant'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM events WHERE model='<synthetic>'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM events WHERE canonical=1 AND kind='message' AND role='user'"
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
            "SELECT count(*) FROM events WHERE canonical=1 AND kind='message' AND role='user'"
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
fn full_text_rows_hold_each_record_text() {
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
    // The text's own row is canonical, so the index and the stored text give
    // one row, also after a record of the reply that holds no text.
    for filter in [matched, "text LIKE '%visible%'"] {
        assert_eq!(
            rows(&format!(
                "SELECT line_no, canonical FROM events WHERE canonical=1 AND {filter}"
            )),
            [(2, 1)]
        );
    }
}

// Rules: claude_fragment_id
#[test]
fn canonical_rows_keep_every_text_of_a_reply_and_drop_copies() {
    let fragments = include_str!("../fixtures/fragments.jsonl");
    let resumed = format!(
        "{fragments}{}\n",
        r#"{"type":"assistant","uuid":"r1","sessionId":"fragments","timestamp":"2026-10-01T00:00:08Z","message":{"id":"msg-thinking-first","role":"assistant","model":"claude-x","content":[{"type":"text","text":"copy only"}]}}"#
    );
    let (_dir, store, _) =
        indexed_files(&CLAUDE, &[("fragments", fragments), ("resumed", &resumed)]);
    let rows = store
        .db
        .prepare("SELECT path, line_no, text FROM events WHERE canonical=1 AND ((kind='message' AND role='assistant') OR kind='tool_result') ORDER BY line_no")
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
    // Two texts of one message are two rows, and a text the copy alone holds
    // under the message's ID is no copy.
    assert_eq!(
        rows,
        [
            (true, 2, "the visible answer".to_owned()),
            (true, 3, "text first".to_owned()),
            (true, 5, "same output".to_owned()),
            (true, 7, "part one".to_owned()),
            (true, 8, "part two".to_owned()),
            (false, 11, "copy only".to_owned()),
        ]
    );
}

// Rules: pi_message_model, pi_message
#[test]
fn pi_empty_response_and_explicit_message_model_override() {
    let records = [
        serde_json::json!({"type":"model_change","modelId":"last-model"}),
        serde_json::json!({"type":"message","id":"empty-attempt","message":{"role":"assistant","model":"new-model","content":[],"stopReason":"error","usage":{"input":5,"output":0}}}),
        serde_json::json!({"type":"message","id":"retry-attempt","message":{"role":"assistant","content":[{"type":"text","text":"retry"}],"usage":{"input":5,"output":2}}}),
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
            "SELECT count(*) FROM events WHERE canonical=1 AND kind='message' AND model='new-model'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    // The attempt without text is no message, and it keeps its failure and
    // its request.
    assert_eq!(count, 1);
    let (errors, requests): (i64, i64) = store
        .db
        .query_row(
            "SELECT (SELECT count(*) FROM request_errors),(SELECT count(*) FROM requests)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((errors, requests), (1, 2));
}

// Rules: claude_classifier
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
            .flat_map(|v| s.parse(v).1)
            .collect();
        if h == &CLAUDE {
            assert_eq!(s.state.session_kind, SessionKind::Subagent);
            assert_eq!(denials(&es).filter(|d| d.source == "classifier").count(), 1);
            assert_eq!(
                denials(&es)
                    .filter(|d| d.source == "hook" && d.reason_id == "rg_include")
                    .count(),
                1
            );
        } else if h == &CODEX {
            assert_eq!(&*s.state.session_id, "child-thread");
            assert_eq!(s.state.parent_id.as_deref(), Some("parent-thread"));
            let replies = es.iter().filter(|item| {
                matches!(
                    item,
                    Item::Message {
                        role: Role::Assistant,
                        ..
                    } | Item::Call { .. }
                )
            });
            assert_eq!(replies.count(), 2);
        } else {
            assert_eq!(s.state.parent_id.as_deref(), Some("pi-parent"));
            assert_eq!(
                denials(&es)
                    .filter(|d| d.source == "guard" && d.reason_id == "rg_include")
                    .count(),
                1
            );
            assert!(!es.iter().any(|item| matches!(item, Item::Call { .. })));
        }
    }
}

// Rules: first_record_time, native_origin_order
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
                "SELECT count(*) FROM events WHERE canonical=1 AND session_id='origin'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

// Rules: claude_model, codex_model, pi_model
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
            &CLAUDE,
            include_str!("../fixtures/claude.jsonl"),
            "<synthetic>",
            "message",
            "assistant",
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
                "SELECT count(*) FROM events WHERE canonical=1 AND model=? AND kind=? AND role=?",
                [model, kind, role],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{agent:?}");
    }
}

// Rules: native_call_identity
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
                "SELECT count(*) FROM events WHERE canonical=1 AND kind=?",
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
        .prepare("SELECT ok FROM events WHERE kind='tool_call' AND canonical=1 AND path LIKE '%pi-c%' ORDER BY line_no")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(outcomes, [Some(0), Some(1)]);
}

// Rules: codex_review_quote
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
    let shown = crate::common::show(&store.db, &target).unwrap();
    assert!(shown.blocks.iter().any(|block| matches!(
        block,
        query::Block::Event(message) if message.truncated && message.what.synthetic
    )));
    let (whole, _) = crate::common::records(&store.db, &target, 0).unwrap();
    assert!(whole[0].text.contains("quotedplan"));

    // The messages that only continue a quotation are still there to read.
    let thread = roots[0].path.join("review.jsonl").display().to_string();
    let shown = crate::common::show(&store.db, &format!("{thread}:1-1000")).unwrap();
    let empty: Vec<bool> = (shown.blocks.iter())
        .filter_map(|block| match block {
            query::Block::Event(m) if m.text.is_empty() => Some(m.truncated),
            _ => None,
        })
        .collect();
    assert_eq!(empty, [true, true]);
}

/// The `synthetic` of each message among the items.
fn synthetics(items: &[Item]) -> Vec<bool> {
    (items.iter())
        .filter_map(|item| match item {
            Item::Message { synthetic, .. } => Some(*synthetic),
            _ => None,
        })
        .collect()
}

/// A Claude Code `user` record with `fields` beside its content.
fn claude_user(content: Value, fields: Value) -> Value {
    let mut record = json!({"type": "user", "uuid": "u",
        "message": {"role": "user", "content": content}});
    for (key, value) in fields.as_object().unwrap() {
        record[key] = value.clone();
    }
    record
}

// Rules: claude_synthetic
#[test]
fn claude_text_is_synthetic_only_where_the_record_shows_it() {
    let text = |text: &str| json!([{"type": "text", "text": text}]);
    let wrapped = "<local-command-stdout>invented</local-command-stdout>";
    let system = json!({"promptSource": "system"});
    let cases = [
        (claude_user(json!("invented words"), json!({})), false),
        (
            claude_user(json!("<command-name>/invented</command-name>"), json!({})),
            false,
        ),
        (claude_user(json!("invented words"), system.clone()), true),
        // A person's prompt says so, whatever its text starts with.
        (
            claude_user(text(wrapped), json!({"promptSource": "typed"})),
            false,
        ),
        (
            claude_user(text(wrapped), json!({"promptSource": "queued"})),
            false,
        ),
        (
            claude_user(text(wrapped), json!({"promptSource": "sdk"})),
            false,
        ),
        (
            claude_user(
                text(wrapped),
                json!({"origin": {"kind": "human"}, "isMeta": true}),
            ),
            false,
        ),
        // A plugin's prompt, as the user's and as its own.
        (
            claude_user(
                json!("invented words"),
                json!({"promptSource": "system", "isMeta": true,
            "origin": {"kind": "plugin", "asUser": true}}),
            ),
            false,
        ),
        (
            claude_user(
                json!("invented words"),
                json!({"origin": {"kind": "plugin"}}),
            ),
            true,
        ),
        // Two signs.
        (
            claude_user(
                text(wrapped),
                json!({"promptSource": "system",
            "origin": {"kind": "task-notification"}}),
            ),
            true,
        ),
        (
            claude_user(json!("invented words"), json!({"isMeta": true})),
            true,
        ),
        (
            claude_user(text("[Request interrupted by user]"), json!({})),
            true,
        ),
        (claude_user(text(wrapped), json!({})), true),
        (
            claude_user(json!("<local-command-stderr>invented"), json!({})),
            true,
        ),
        (claude_user(json!("<bash-stdout>invented"), json!({})), true),
        (
            claude_user(json!("<task-notification>invented"), json!({})),
            true,
        ),
        (
            claude_user(json!("Base directory for this skill: /invented"), json!({})),
            true,
        ),
        (claude_user(json!("Tool loaded."), json!({})), true),
        (
            claude_user(json!("Tool loaded. invented words"), json!({})),
            false,
        ),
        // A person's own words follow the wrapper.
        (
            claude_user(
                json!([{"type": "text", "text": wrapped},
            {"type": "text", "text": "invented words"}]),
                json!({}),
            ),
            false,
        ),
        (
            json!({"type": "assistant", "uuid": "a", "isMeta": true,
            "message": {"role": "assistant", "content": text(wrapped)}}),
            false,
        ),
        // A queued prompt.
        (
            json!({"type": "attachment", "uuid": "q", "isMeta": true, "attachment":
            {"type": "queued_command", "commandMode": "prompt", "prompt": wrapped}}),
            false,
        ),
    ];
    for (record, synthetic) in cases {
        assert_eq!(
            synthetics(&parse_one(&CLAUDE, &record)),
            [synthetic],
            "{record}"
        );
    }
}

/// Only a subagent's first user-role message can be the task it was given.
// Rules: claude_task_prompt
#[test]
fn claude_task_of_a_subagent_is_not_synthetic() {
    for (task, later) in [
        ("<teammate-message teammate_id=\"a\">invented", "agent"),
        ("Base directory for this skill: /i", "program"),
    ] {
        let record = claude_user(
            json!(task),
            json!({"agentId": "agent", "isSidechain": true}),
        );
        let mut reader = transcript(&CLAUDE);
        assert_eq!(authors(&reader.parse(&record).1), ["unmarked"], "{task}");
        let saved = reader.save().unwrap();
        let mut resumed = Transcript::resume(&CLAUDE, &saved).unwrap();
        assert_eq!(authors(&resumed.parse(&record).1), [later], "{task}");
    }
}

/// Whom each text among the items is from.
fn authors(items: &[Item]) -> Vec<&'static str> {
    (items.iter())
        .map(|item| match item {
            Item::Message {
                synthetic: true, ..
            } => "program",
            Item::Message { .. } => "unmarked",
            Item::Communication { .. } => "agent",
            _ => "none",
        })
        .collect()
}

// Rules: claude_agent_message
#[test]
fn claude_text_of_another_agent_is_a_communication() {
    let peer = json!({"origin": {"kind": "peer"}, "promptSource": "system", "isMeta": true});
    let queued = |origin: &str, mode: Value| {
        json!({"type": "attachment", "uuid": "q", "attachment": {"type": "queued_command",
            "commandMode": mode, "origin": {"kind": origin}, "prompt": "invented words"}})
    };
    let teammate = "<teammate-message teammate_id=\"a\">invented</teammate-message>";
    let cases = [
        (claude_user(json!("invented words"), peer), vec!["agent"]),
        (
            claude_user(
                json!("invented words"),
                json!({"origin": {"kind": "coordinator"}, "isMeta": true}),
            ),
            vec!["agent"],
        ),
        // Older versions name no origin.
        (claude_user(json!(teammate), json!({})), vec!["agent"]),
        (
            claude_user(
                json!([{"type": "text",
                    "text": "Another Claude session sent a message:\ninvented"}]),
                json!({}),
            ),
            vec!["agent"],
        ),
        // A person's prompt can quote one.
        (
            claude_user(json!(teammate), json!({"promptSource": "typed"})),
            vec!["unmarked"],
        ),
        (queued("peer", json!("prompt")), vec!["agent"]),
        // In a subagent's transcript the attachment names no mode.
        (queued("coordinator", Value::Null), vec!["agent"]),
        (queued("unclassified", Value::Null), vec![]),
        (queued("task-notification", json!("prompt")), vec![]),
    ];
    for (record, expected) in cases {
        assert_eq!(authors(&parse_one(&CLAUDE, &record)), expected, "{record}");
    }
}

/// A Codex user-role message with the kinds Codex names for its items.
fn codex_user(texts: &[&str], kinds: Value) -> Value {
    let content: Vec<Value> = (texts.iter())
        .map(|text| json!({"type": "input_text", "text": text}))
        .collect();
    json!({"type": "response_item", "payload": {"type": "message", "role": "user",
        "content": content,
        "internal_chat_message_metadata_passthrough": {"content_item_kinds": kinds}}})
}

// Rules: codex_synthetic
#[test]
fn codex_text_is_synthetic_by_its_kinds_else_by_every_item() {
    let wrapped = "<environment_context>invented</environment_context>";
    let mut developer = codex_user(&[wrapped], json!([]));
    developer["payload"]["role"] = json!("developer");
    let mut cases = vec![
        // Two signs.
        (codex_user(&[wrapped], json!(["environment_context"])), true),
        (
            codex_user(&["invented words"], json!(["invented.kind"])),
            true,
        ),
        (codex_user(&[wrapped], json!(["user.text"])), false),
        (
            codex_user(
                &[wrapped, "invented words"],
                json!(["invented.kind", "user.text"]),
            ),
            false,
        ),
        (codex_user(&[wrapped], json!(["unknown"])), true),
        (codex_user(&["invented words"], json!(["unknown"])), false),
        // A person's own words follow the wrapper.
        (codex_user(&[wrapped, "invented words"], Value::Null), false),
        (codex_user(&["<heartbeat>invented"], Value::Null), false),
        (developer, false),
    ];
    for wrapper in [
        "# AGENTS.md instructions",
        "<environment_context>",
        "<skill>",
        "<recommended_plugins>",
        "<subagent_notification>",
        "<codex_internal_context",
        "<turn_aborted>",
        "<goal_context>",
    ] {
        cases.push((
            codex_user(&[&format!("{wrapper} invented")], Value::Null),
            true,
        ));
    }
    for (record, synthetic) in cases {
        assert_eq!(
            synthetics(&parse_one(&CODEX, &record)),
            [synthetic],
            "{record}"
        );
    }
}

/// Codex's own program writes what its reviewer is asked, whatever the kinds
/// say, and also where the quoted text is not stored.
// Rules: codex_review_synthetic
#[test]
fn codex_review_thread_requests_are_synthetic() {
    let mut reader = transcript(&CODEX);
    reader.parse(&json!({"type": "session_meta", "payload":
        {"id": "review", "source": {"subagent": {"other": "guardian"}}}}));
    for record in [
        codex_user(&["invented words"], json!(["user.text"])),
        codex_user(&["", ">>> TRANSCRIPT START\n"], Value::Null),
    ] {
        assert_eq!(synthetics(&reader.parse(&record).1), [true], "{record}");
    }
    // One that only continues the open quotation is stored without text.
    let record = codex_user(&["invented quoted line"], Value::Null);
    let (_, items) = reader.parse(&record);
    assert!(
        matches!(&items[..], [Item::Message { text, .. }] if text.is_empty()),
        "{items:?}"
    );
    assert_eq!(synthetics(&items), [true]);
}
