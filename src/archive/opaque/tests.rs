use super::*;

/// Stands for every value to empty: with a quote and a backslash, as in Pi's.
const VALUE: &str = r#"{\"data\":\"Zm9v\\\\\"}"#;

// `VALUE` is where a rule applies, `kept` where a neighbour or a record of
// another type has a value like it.
const CLAUDE_LINES: &str = r#"
{"type":"assistant", "cost":1.0,"message":{"content":[{"type":"text","text":"caf\u00e9","signature":"kept"},{"type":"thinking","thinking":"plan","signature":"VALUE"},{"signature": "VALUE" ,"type":"thinking"},{"type":"advisor_tool_result","content":{"type":"advisor_redacted_result","encrypted_content":"kept"}}]},"signature":"kept"}
{"type":"api-request-blob","message":{"role":"assistant","content":[{"type":"thinking","signature":"VALUE"}]}}
{"type":"user","message":{"content":[{"type":"thinking","signature":"kept"}]}}
{"type":"assistant","message":{"content":[{"type":"thinking","signature":""},{"type":"thinking","signature":null}]}}
{"type":"assistant","message":{"content":"signature"}}
{"type":"assistant","message":{"content":[{"type":"thinking","signature":"kept"},{"type":"text","text":"\ud83d"}]}}
{"type":"assistant","message":{"content":[{"type":"thinking","signature":"kept"}]
"#;
const CODEX_LINES: &str = r#"
{"type":"response_item","payload":{"type":"reasoning","summary":[],"encrypted_content":"VALUE"}}
{"type":"response_item","payload":{"type":"compaction","encrypted_content":"kept"}}
{"type":"response_item","payload":{"type":"agent_message","content":[{"type":"encrypted_content","encrypted_content":"kept"}]}}
{"type":"compacted","payload":{"guardian_history":[{"type":"reasoning","encrypted_content":"VALUE"}],"replacement_history":[{"type":"reasoning","encrypted_content":"VALUE"},{"type":"compaction","encrypted_content":"kept"}]}}
{"type":"event_msg","payload":{"type":"reasoning","encrypted_content":"kept"}}
"#;
const PI_LINES: &str = r#"
{"type":"message","message":{"role":"assistant","content":[{"type":"thinking","thinking":"plan","thinkingSignature":"VALUE"},{"type":"text","text":"done","textSignature":"kept","thinkingSignature":"kept"}]}}
{"type":"custom","message":{"content":[{"type":"thinking","thinkingSignature":"kept"}]}}
"#;

const COPILOT_LINES: &str = r#"
{"type":"assistant.message","data":{"content":"done","encryptedContent":"VALUE","reasoningOpaque":"VALUE","reasoningText":"plan","reasoningBlocks":{"provider":"p","blocks":[{"type":"thinking","thinking":"plan","signature":"VALUE"},{"type":"reasoning","id":"rs_1","encrypted_content":"VALUE"},{"type":"text","signature":"kept","encrypted_content":"kept"}]},"toolRequests":[{"arguments":{"reasoningOpaque":"kept"}}]},"reasoningOpaque":"kept"}
{"type":"user.message","data":{"content":"why","encryptedContent":"kept"}}
"#;

/// The last line has no end, as in a log that was cut off.
fn original(lines: &str) -> String {
    lines.trim().replace("VALUE", VALUE)
}

fn empty_all(agent: &Adapter, data: &str) -> (String, u64) {
    let mut emptying = Emptying::new(data.as_bytes(), rules(agent.name));
    let mut stored = String::new();
    emptying.read_to_string(&mut stored).unwrap();
    (stored, emptying.values)
}

/// Rule: docs/formats.md `archive_emptied`.
#[test]
fn only_the_opaque_reasoning_of_each_agent_is_emptied() {
    for (agent, lines, values) in [
        (&CLAUDE, CLAUDE_LINES, 3),
        (&CODEX, CODEX_LINES, 3),
        (&PI, PI_LINES, 1),
        (&COPILOT, COPILOT_LINES, 4),
    ] {
        let original = original(lines);
        let expected = original.replace(VALUE, "");
        assert_eq!(empty_all(agent, &original), (expected.clone(), values));
        let prove = |stored: &str| {
            prove(original.as_bytes(), stored.as_bytes(), &rules(agent.name)).unwrap()
        };
        assert_eq!(prove(&expected), Some(values));
    }
}

/// Rule: docs/formats.md `archive_proof`.
#[test]
fn the_proof_refuses_any_other_difference() {
    let original = original(CLAUDE_LINES);
    let (stored, _) = empty_all(&CLAUDE, &original);
    let prove =
        |stored: &str| prove(original.as_bytes(), stored.as_bytes(), &rules(CLAUDE.name)).unwrap();
    for (from, to) in [
        // Another value emptied, or one of the values only shortened or left.
        (
            r#""signature":"kept"},{"type":"thinking""#,
            r#""signature":""},{"type":"thinking""#,
        ),
        (r#""plan","signature":"""#, r#""plan","signature":"Zm9v""#),
        (
            r#"{"signature": "" "#,
            &format!(r#"{{"signature": "{VALUE}" "#),
        ),
        // The same record written in another way.
        ("1.0", "1.00"),
        (r"caf\u00e9", "café"),
        (r#""type":"assistant", "#, r#""type":"assistant","#),
        // Text changed, added, or missing in a line, and lines missing.
        ("plan", "plane"),
        ("plan", "plam"),
        (r#""signature":"kept"}"#, r#""signature":"kept"} "#),
        (r#""signature":"kept"}"#, r#""signature":"kept""#),
        (stored.lines().last().unwrap(), ""),
    ] {
        let other = stored.replacen(from, to, 1);
        assert_ne!(other, stored, "{from}");
        assert_eq!(prove(&other), None, "{from} to {to}");
    }
}
