use crate::common::events;
use crate::common::{parse_one, transcript};
use sessidx::adapters;
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::discovery::RootKind;
use sessidx::{discovery::Root, model::EventKind, store::Store};
use std::fs;

#[test]
fn claude_blocks_flags_and_synthetic_model() {
    let (s, es) = events(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    assert_eq!(
        es.iter().filter(|e| e.kind == EventKind::ToolCall).count(),
        1
    );
    assert_eq!(
        es.iter()
            .filter(|e| e.ok == Some(false) && e.ok_source == "flag")
            .count(),
        1
    );
    assert_eq!(s.model.as_deref(), Some("claude-sonnet"));
    assert_eq!(es.iter().filter(|e| &*e.role == "user").count(), 1);
    assert!(
        es.iter()
            .filter(|e| e.kind == EventKind::ToolResult)
            .all(|e| e.text.as_ref().is_some_and(|s| !s.is_empty()))
    );
}

#[test]
fn codex_context_arguments_and_telemetry() {
    let (s, es) = events(&CODEX, include_str!("../fixtures/codex.jsonl"));
    assert_eq!(s.model.as_deref(), Some("gpt-fixture"));
    assert_eq!(
        es.iter()
            .filter(|e| e.command.as_deref() == Some("rg word src"))
            .count(),
        1
    );
    assert_eq!(
        es.iter().filter(|e| e.kind == EventKind::Message).count(),
        1
    );
    let mut state = transcript(&CODEX);
    let search = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"tool_search_call","call_id":"search"}}));
    assert_eq!(search[0].tool.as_deref(), Some("tool_search"));
    let found = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"tool_search_output","call_id":"search","tools":[]}}));
    assert_eq!(found[0].kind, EventKind::ToolResult);
    let sent = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"agent_message","id":"synthetic-id","recipient":"synthetic-name","role":"assistant","content":[{"type":"input_text","text":"synthetic-text"}]}}));
    assert_eq!(
        (sent[0].kind, &*sent[0].role),
        (EventKind::Communication, "assistant")
    );
    assert_eq!(sent[0].text.as_deref(), Some("synthetic-text"));
    let array = state.parse(&serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":{"command":["printf", "literal quote's"]}}}));
    assert_eq!(array[0].sites[0].program.as_deref(), Some("printf"));
    assert_eq!(
        array[0].sites[0]
            .argv
            .iter()
            .map(|a| &**a)
            .collect::<Vec<_>>(),
        ["'printf'", "'literal quote'\\''s'"]
    );
    assert!(
        es.iter()
            .filter(|e| e.kind == EventKind::ToolResult)
            .all(|e| e.text.as_ref().is_some_and(|s| !s.is_empty()))
    );
}

#[test]
fn pi_model_tool_call_and_camel_case_flag() {
    let (s, es) = events(&PI, include_str!("../fixtures/pi.jsonl"));
    assert_eq!(s.model.as_deref(), Some("pi-model"));
    assert_eq!(
        es.iter().filter(|e| e.kind == EventKind::ToolCall).count(),
        1
    );
    assert_eq!(
        es.iter()
            .filter(|e| e.ok == Some(false) && e.ok_source == "flag")
            .count(),
        1
    );
    assert_eq!(es.iter().filter(|e| e.ok.is_none()).count(), 5);
    let system = parse_one(
        &PI,
        &serde_json::json!({"type":"message","id":"numeric-system","message":{"role":"system","timestamp":1234,"content":"synthetic system"}}),
    );
    assert_eq!(system[0].kind, EventKind::Message);
    assert_eq!(&*system[0].role, "system");
    assert_eq!(system[0].ts.as_deref(), Some("1970-01-01T00:00:01.234Z"));
}

#[test]
fn records_no_rule_reads_keep_only_a_context_pointer() {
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
        let events = parse_one(agent, &record);
        assert_eq!(events.len(), 1, "{record}");
        assert_eq!(events[0].kind, EventKind::Context, "{record}");
        assert!(events[0].text.is_none(), "{record}");
        assert!(events[0].request.is_none(), "{record}");
        assert!(events[0].compaction.is_none(), "{record}");
        assert_eq!(
            events[0].native_id.is_some(),
            record["id"].is_string(),
            "{record}"
        );
    }
}

#[test]
fn content_blocks_become_their_event_kinds() {
    use EventKind::*;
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
            vec![Message],
        ),
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"thinking","thinking":"synthetic-text"})),
            vec![Message],
        ),
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"fallback"})),
            vec![Message],
        ),
        (
            &CLAUDE,
            assistant(with_type("tool_use", call.clone())),
            vec![Message, ToolCall],
        ),
        (
            &CLAUDE,
            assistant(with_type("server_tool_use", call.clone())),
            vec![Message, ServerToolCall],
        ),
        (
            &CLAUDE,
            assistant(serde_json::json!({"type":"advisor_tool_result","content":"synthetic-text"})),
            vec![Message, ServerToolResult],
        ),
        (
            &CLAUDE,
            user(serde_json::json!({"type":"text","text":"synthetic-text"})),
            vec![Message],
        ),
        (
            &CLAUDE,
            user(
                serde_json::json!({"type":"image","source":{"type":"synthetic-type","data":"synthetic-data"}}),
            ),
            vec![Message],
        ),
        (
            &CLAUDE,
            user(
                serde_json::json!({"type":"tool_result","tool_use_id":"synthetic-id","content":"synthetic-text"}),
            ),
            vec![ToolResult],
        ),
        (
            &PI,
            pi(
                "user",
                serde_json::json!({"type":"text","text":"synthetic-text"}),
            ),
            vec![Message],
        ),
        (
            &PI,
            pi(
                "user",
                serde_json::json!({"type":"image","data":"synthetic-data"}),
            ),
            vec![Message],
        ),
        (
            &PI,
            pi(
                "assistant",
                serde_json::json!({"type":"thinking","thinking":"synthetic-text"}),
            ),
            vec![Message],
        ),
        (
            &PI,
            pi(
                "assistant",
                serde_json::json!({"type":"toolCall","id":"synthetic-call","name":"bash","arguments":{"command":"rg needle src"}}),
            ),
            vec![Message, ToolCall],
        ),
    ] {
        let events = parse_one(agent, &record);
        let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
        let text_kept = record.pointer("/message/content/0/type") != Some(&"text".into())
            || events
                .iter()
                .any(|e| e.kind == Message && e.text.as_deref() == Some("synthetic-text"));
        if kinds != expected || !text_kept {
            failures.push(format!("{record} -> {kinds:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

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
    let snapshot = |events: Vec<sessidx::model::Event>| {
        events
            .into_iter()
            .map(|e| (e.kind, e.role, e.text, e.command, e.sites.len()))
            .collect::<Vec<_>>()
    };
    assert_eq!(snapshot(original), snapshot(filtered));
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
    let large = record("large", 2 << 20) + &record("oversized", sessidx::store::MAX_RECORD + 1);
    fs::write(dir.path().join("large.jsonl"), large).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&PI),
        path: dir.path().into(),
    }];
    let r = Store::open(&dir.path().join("index.db"))
        .unwrap()
        .refresh(&roots, false, None)
        .unwrap();
    assert_eq!((r.records, r.parse_errors), (2, 1));
}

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
                let events = parse_one(agent, &record);
                let call = events.iter().find(|e| e.kind == EventKind::ToolCall);
                let call = call.unwrap();
                let shell = shells.iter().find(|(name, _)| *name == tool);
                let states = shell.is_some_and(|(_, stated)| *stated == shape);
                let at = format!("{} {tool} {input}", agent.name);
                assert_eq!(call.command.is_some(), states, "{at}");
                assert_eq!(call.sites.len(), usize::from(shell.is_some()), "{at}");
                assert_eq!(
                    call.sites.iter().any(|s| s.program.is_some()),
                    states,
                    "{at}"
                );
                assert!(call.sites.iter().all(|s| s.parsed == states), "{at}");
            }
        }
    }
}
