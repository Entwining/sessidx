use crate::common::{indexed, items, parse_one, results, transcript};
use serde_json::{Value, json};
use sessidx::adapters;
use sessidx::adapters::{Adapter, CLAUDE, CODEX, PI, Reader};
use sessidx::discovery::RootKind;
use sessidx::normalize::output_prefix;
use sessidx::redaction::Redacted;
use sessidx::{
    discovery::Root,
    model::{Item, State},
    query::{self, Filters, Role},
    store::Store,
};
use std::fs;

/// Which variant an item is, and whose.
fn kind(item: &Item) -> &'static str {
    match item {
        Item::Message { .. } => "message",
        Item::Call { server: false, .. } => "call",
        Item::Call { server: true, .. } => "server_call",
        Item::Result {
            outcome: Some(_), ..
        } => "result",
        Item::Result { outcome: None, .. } => "server_result",
        Item::Output { .. } => "output",
        Item::Communication { .. } => "communication",
        Item::Request { .. } => "request",
        Item::RequestError { .. } => "request_error",
        Item::Compaction { .. } => "compaction",
    }
}

fn count(items: &[Item], wanted: &str) -> usize {
    items.iter().filter(|item| kind(item) == wanted).count()
}

fn flagged_failures(items: &[Item]) -> usize {
    results(items)
        .iter()
        .filter(|(o, _)| o.ok == Some(false) && o.source == "flag")
        .count()
}

fn outputs_kept(items: &[Item]) -> bool {
    items.iter().all(|item| match item {
        Item::Result { output, .. } => output_prefix(output).0.is_some(),
        _ => true,
    })
}

#[test]
fn claude_blocks_flags_and_synthetic_model() {
    let (s, items) = items(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    assert_eq!(count(&items, "call"), 1);
    assert_eq!(flagged_failures(&items), 1);
    assert_eq!(s.model.as_deref(), Some("claude-sonnet"));
    let users = items.iter().filter(|item| {
        matches!(
            item,
            Item::Message {
                role: Role::User,
                ..
            }
        )
    });
    assert_eq!(users.count(), 1);
    assert!(outputs_kept(&items));
}

// Rules: json_arguments, codex_agent_message, codex_tool_search, shell_array
#[test]
fn codex_context_arguments_and_telemetry() {
    let (s, items) = items(&CODEX, include_str!("../fixtures/codex.jsonl"));
    assert_eq!(s.model.as_deref(), Some("gpt-fixture"));
    let commands = items.iter().filter_map(|item| match item {
        Item::Call { tool, input, .. } => CODEX.command(tool, input),
        _ => None,
    });
    assert_eq!(commands.filter(|c| c == "rg word src").count(), 1);
    assert_eq!(count(&items, "message"), 1);
    assert!(outputs_kept(&items));
    let mut state = transcript(&CODEX);
    let (_, search) = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"tool_search_call","call_id":"search"}}));
    assert!(matches!(&search[..], [Item::Call { tool, .. }] if &**tool == "tool_search"));
    let (_, found) = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"tool_search_output","call_id":"search","tools":[]}}));
    assert!(matches!(&found[..], [Item::Result { .. }]));
    let (_, sent) = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"agent_message","id":"synthetic-id","recipient":"synthetic-name","content":[{"type":"input_text","text":"synthetic-text"}]}}));
    assert!(matches!(&sent[..], [Item::Communication { text, .. }] if &**text == "synthetic-text"));
    let (_, array) = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":{"command":["printf", "literal quote's"]}}}));
    let [Item::Call { tool, input, .. }] = &array[..] else {
        panic!("{array:?}");
    };
    let sites = CODEX.sites(tool, input, None, false);
    assert_eq!(sites[0].program.as_deref(), Some("printf"));
    assert_eq!(
        sites[0].argv.iter().map(|a| &**a).collect::<Vec<_>>(),
        ["'printf'", "'literal quote'\\''s'"]
    );
}

// Rules: pi_call, pi_system, pi_flag
#[test]
fn pi_model_tool_call_and_camel_case_flag() {
    let (s, items) = items(&PI, include_str!("../fixtures/pi.jsonl"));
    assert_eq!(s.model.as_deref(), Some("pi-model"));
    assert_eq!(count(&items, "call"), 1);
    assert_eq!(flagged_failures(&items), 1);
    let system = parse_one(
        &PI,
        &serde_json::json!({"type":"message","id":"pi-system","message":{"role":"system","content":"synthetic system"}}),
    );
    assert!(matches!(
        &system[..],
        [Item::Message {
            role: Role::System,
            ..
        }]
    ));
}

// Rules: unread_records
#[test]
fn records_no_rule_reads_have_a_row_and_no_event() {
    // A record type an agent added, Codex telemetry, and a command the user ran in Pi.
    for (agent, record) in [
        (
            &CLAUDE,
            serde_json::json!({"type":"api-request-blob","hash":"synthetic-hash","sessionId":"synthetic-session","message":{"role":"user","content":"copied request text"}}),
        ),
        (
            &CODEX,
            serde_json::json!({"type":"event_msg","payload":{"type":"agent_reasoning","text":"telemetry text"}}),
        ),
        (
            &PI,
            serde_json::json!({"type":"message","id":"synthetic-id","message":{"role":"bashExecution","command":"ls","output":"synthetic-text"}}),
        ),
    ] {
        assert!(parse_one(agent, &record).is_empty(), "{record}");
        let (_dir, store, _) = indexed(agent, &format!("{record}\n"));
        let stored: (i64, i64) = store
            .db
            .query_row(
                "SELECT (SELECT count(*) FROM records),(SELECT count(*) FROM event_rows)",
                [],
                |r| r.try_into(),
            )
            .unwrap();
        assert_eq!(stored, (1, 0), "{record}");
    }
}

/// What a record states of an event itself is in the event's row.
#[test]
fn an_event_keeps_what_its_own_record_states() {
    // No agent's file marks a message as synthetic yet, so this one does.
    struct Injected;
    impl Reader for Injected {
        fn read(&mut self, _: &Value, _: &mut State) -> Vec<Item> {
            vec![Item::Message {
                role: Role::User,
                synthetic: true,
                text: Redacted::new("word"),
                truncated: false,
                id: None,
                model: None,
            }]
        }
        fn save(&self) -> serde_json::Result<Value> {
            Ok(Value::Null)
        }
    }
    static INJECTS: Adapter = Adapter {
        reader: |_| Ok(Box::new(Injected)),
        ..CLAUDE
    };
    for (agent, record, column, stated) in [
        (&INJECTS, json!({}), "synthetic", "1"),
        (
            &PI,
            json!({"type":"message","id":"p","message":{"role":"toolResult","toolCallId":"call","toolName":"bash","content":[]}}),
            "tool",
            "bash",
        ),
        (
            &CODEX,
            json!({"type":"response_item","payload":{"type":"agent_message","id":"x","content":[{"type":"input_text","text":"word"}]}}),
            "text",
            "word",
        ),
    ] {
        let (_dir, store, _) = indexed(agent, &format!("{record}\n"));
        let row = format!(
            "SELECT cast({column} AS TEXT) FROM event_rows LEFT JOIN event_texts ON event_id=id"
        );
        let held: String = store.db.query_row(&row, [], |r| r.get(0)).unwrap();
        assert_eq!(held, stated, "{column}");
    }
}

// Rules: claude_message, textless_record, server_call_kind, server_result_kind
#[test]
fn content_blocks_become_their_items() {
    let assistant = |block: serde_json::Value| serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[block]}});
    let user = |block: serde_json::Value| serde_json::json!({"type":"user","message":{"role":"user","content":[block]}});
    let pi = |role: &str, block: serde_json::Value| serde_json::json!({"type":"message","message":{"role":role,"content":[block]}});
    let call = serde_json::json!({"id":"synthetic-call","name":"Bash","input":{"command":"rg needle src"}});
    let with_type = |typ: &str, mut v: serde_json::Value| {
        v["type"] = typ.into();
        v
    };
    let mut failures = Vec::new();
    for (agent, record, expected) in [
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"text","text":"synthetic-text"})),
            vec!["message"],
        ),
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"thinking","thinking":"synthetic-text"})),
            vec![],
        ),
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"fallback"})),
            vec![],
        ),
        (
            &CLAUDE,
            assistant(with_type("tool_use", call.clone())),
            vec!["call"],
        ),
        (
            &CLAUDE,
            assistant(with_type("server_tool_use", call.clone())),
            vec!["server_call"],
        ),
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"advisor_tool_result","content":"synthetic-text"})),
            vec!["server_result"],
        ),
        (
            &CLAUDE,
            user(serde_json::json!({"type":"text","text":"synthetic-text"})),
            vec!["message"],
        ),
        (
            &CLAUDE,
            user(
                serde_json::json!({"type":"image","source":{"type":"synthetic-type","data":"synthetic-data"}}),
            ),
            vec![],
        ),
        (
            &CLAUDE,
            user(
                serde_json::json!({"type":"tool_result","tool_use_id":"synthetic-id","content":"synthetic-text"}),
            ),
            vec!["result"],
        ),
        (
            &PI,
            pi(
                "user",
                serde_json::json!({"type":"text","text":"synthetic-text"}),
            ),
            vec!["message"],
        ),
        (
            &PI,
            pi(
                "user",
                serde_json::json!({"type":"image","data":"synthetic-data"}),
            ),
            vec![],
        ),
        (
            &PI,
            pi(
                "assistant",
                serde_json::json!({"type":"thinking","thinking":"synthetic-text"}),
            ),
            vec![],
        ),
        (
            &PI,
            pi(
                "assistant",
                serde_json::json!({"type":"toolCall","id":"synthetic-call","name":"bash","arguments":{"command":"rg needle src"}}),
            ),
            vec!["call"],
        ),
    ] {
        let items = parse_one(agent, &record);
        let kinds: Vec<_> = items.iter().map(kind).collect();
        let text_kept = record.pointer("/message/content/0/type") != Some(&"text".into())
            || items.iter().any(
                |item| matches!(item, Item::Message { text, .. } if &**text == "synthetic-text"),
            );
        if kinds != expected || !text_kept {
            failures.push(format!("{record} -> {kinds:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// Rules: opaque_payload, fallback_payload
#[test]
fn opaque_blocks_are_not_materialized_and_normalized_counts_are_preserved() {
    let raw = include_bytes!("../fixtures/opaque.jsonl");
    let original: serde_json::Value = serde_json::from_slice(raw).unwrap();
    let filtered = sessidx::normalize::record_without_opaque_blocks(raw).unwrap();
    let payload_fields: usize = filtered["message"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| matches!(b["type"].as_str(), Some("thinking" | "image" | "fallback")))
        .map(|b| b.as_object().unwrap().len() - 1)
        .sum();
    assert_eq!(payload_fields, 0);
    let original = parse_one(&PI, &original);
    let filtered = parse_one(&PI, &filtered);
    assert_eq!(format!("{original:?}"), format!("{filtered:?}"));
    let scalar = b"true";
    assert_eq!(
        sessidx::normalize::record_without_opaque_blocks(scalar).unwrap(),
        serde_json::json!(true)
    );
    assert_eq!(
        sessidx::normalize::record_without_opaque_blocks(br#"{"message":"plain"}"#).unwrap(),
        serde_json::json!({"message":"plain"})
    );
    assert!(
        sessidx::normalize::record_without_opaque_blocks(
            b"{\"message\":{\"content\":[{\"type\":\"thinking\",\"thinkingSignature\":invalid}]}}"
        )
        .is_err()
    );
    // Real thinkingSignature records reach 16 MiB; only records above the
    // limit are skipped as parse errors.
    let record = |id: &str, len: usize| {
        let head = format!(
            "{{\"type\":\"message\",\"id\":\"{id}\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"thinking\",\"thinkingSignature\":\""
        );
        let tail = "\"}]}}\n";
        format!("{head}{}{tail}", "a".repeat(len - head.len() - tail.len()))
    };
    let dir = tempfile::tempdir().unwrap();
    let large = record("large", 2 << 20)
        + &record("oversized", sessidx::store::MAX_RECORD + 1)
        + &record("after", 300);
    let path = dir.path().join("large.jsonl");
    fs::write(&path, large).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&PI),
        path: dir.path().into(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let r = store.refresh(&roots, false, None).unwrap();
    assert_eq!((r.records, r.parse_errors), (3, 1));
    let filters = Filters {
        agent: vec![&PI],
        ..Filters::default()
    };
    let budget = std::time::Duration::from_secs(60);
    let (hits, coverage) = query::scan(
        &mut store.db,
        "assistant",
        &filters,
        10,
        None,
        crate::common::ROOM,
        budget,
    )
    .unwrap();
    assert_eq!((hits.len(), coverage.records), (2, 2));
    let after = format!("{}:3", path.display());
    let (shown, coverage) = crate::common::records(&store.db, &after, 1).unwrap();
    let shown: Vec<_> = shown.iter().map(|hit| hit.reference.as_str()).collect();
    // The record that is too long stands in its place with why it is not read.
    let expected = (vec!["large:2", "large:3"], 1);
    assert_eq!((shown, coverage.unavailable_ranges), expected);
    let reference = format!("{}:2", path.display());
    let refused = crate::common::records(&store.db, &reference, 0)
        .err()
        .unwrap();
    assert_eq!(
        format!("{refused:#}"),
        "cannot show large:2: the record has 16777217 bytes, more than the 16777216 that are read of one"
    );
}

// Rules: codex_parent
#[test]
fn codex_parent_fields_follow_their_precedence() {
    let spawn =
        serde_json::json!({"subagent":{"thread_spawn":{"parent_thread_id":"spawn-parent"}}});
    let history = serde_json::json!({"thread_id":"history-parent"});
    let mut failures = Vec::new();
    for (payload, expected) in [
        (
            serde_json::json!({"parent_thread_id":"top-parent","forked_from_id":"fork-parent","source":spawn.clone(),"history_base":history.clone()}),
            Some("top-parent"),
        ),
        (
            serde_json::json!({"forked_from_id":"fork-parent","source":spawn.clone(),"history_base":history.clone()}),
            Some("fork-parent"),
        ),
        (
            serde_json::json!({"forked_from_id":"fork-parent","history_base":history.clone()}),
            Some("fork-parent"),
        ),
        (
            serde_json::json!({"source":spawn,"history_base":history}),
            Some("spawn-parent"),
        ),
        // An undone turn: the new file builds on an earlier file of its thread.
        (
            serde_json::json!({"id":"resumed","history_base":{"thread_id":"earlier-rollout"}}),
            None,
        ),
    ] {
        let mut s = transcript(&CODEX);
        s.parse(&serde_json::json!({"type":"session_meta","payload":payload}));
        if s.state.parent_id.as_deref() != expected {
            failures.push(format!("{payload} -> {:?}", s.state.parent_id));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn no_source_outside_the_adapters_spells_an_agent_name() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files: Vec<_> = walkdir::WalkDir::new(src)
        .into_iter()
        .filter_entry(|e| e.file_name() != "adapters")
        .map(|e| e.unwrap().into_path())
        .filter(|path| path.extension().is_some_and(|e| e == "rs"))
        .collect();
    assert!(files.len() > 10);
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        for adapter in adapters::ADAPTERS {
            for spelled in [
                format!("\"{}\"", adapter.name),
                format!("'{}'", adapter.name),
            ] {
                assert!(
                    !text.contains(&spelled),
                    "{} spells {spelled}; take the name from the adapter",
                    path.display()
                );
            }
        }
    }
}

// Rules: shell_tools
#[test]
fn a_shell_tool_and_its_command_field_are_each_agents_own() {
    use serde_json::json;
    let inputs = [
        json!({"command":"rg a"}),
        json!({"cmd":"rg a"}),
        json!({"command":["rg","a"]}),
    ];
    // Per agent, each shell tool with the input above that states its command.
    let own = [
        (&CLAUDE, &[("Bash", 0), ("bash", 0)][..]),
        (
            &CODEX,
            &[("exec_command", 1), ("shell_command", 0), ("shell", 2)],
        ),
        (&PI, &[("bash", 0)]),
    ];
    for (agent, shells) in own {
        for tool in ["Bash", "bash", "exec_command", "shell_command", "shell"] {
            for (shape, input) in inputs.iter().enumerate() {
                let record = match agent.name {
                    "claude" => {
                        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"c","name":tool,"input":input}]}})
                    }
                    "codex" => {
                        json!({"type":"response_item","payload":{"type":"function_call","call_id":"c","name":tool,"arguments":input}})
                    }
                    _ => {
                        json!({"type":"message","id":"r","message":{"role":"assistant","content":[{"type":"toolCall","id":"c","name":tool,"arguments":input}]}})
                    }
                };
                let items = parse_one(agent, &record);
                let Some(Item::Call {
                    tool: called,
                    input: read,
                    ..
                }) = items.iter().find(|item| kind(item) == "call")
                else {
                    panic!("{items:?}");
                };
                let command = agent.command(called, read);
                let sites = agent.sites(called, read, None, false);
                let shell = shells.iter().find(|(name, _)| *name == tool);
                let states = shell.is_some_and(|(_, stated)| *stated == shape);
                let at = format!("{} {tool} {input}", agent.name);
                assert_eq!(command.is_some(), states, "{at}");
                assert_eq!(sites.len(), usize::from(shell.is_some()), "{at}");
                assert_eq!(sites.iter().any(|s| s.program.is_some()), states, "{at}");
                assert!(sites.iter().all(|s| s.parsed == states), "{at}");
            }
        }
    }
}
