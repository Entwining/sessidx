use crate::common::{
    indexed, indexed_files, search, search_hits, serial, sessidx, stored, stream, text,
};
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::{
    counting,
    query::{self, Filters},
    redaction,
};
use std::{fs, time::Duration};

fn assert_canaries_absent_from_storage(dir: &std::path::Path, values: &[&str]) {
    for name in ["index.db", "index.db-wal", "index.db-shm"] {
        let bytes = match fs::read(dir.join(name)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && name != "index.db" => continue,
            Err(e) => panic!("cannot check {name}: {e}"),
        };
        for value in values {
            assert!(
                !bytes.windows(value.len()).any(|b| b == value.as_bytes()),
                "canary leaked to {name}"
            );
        }
    }
}

fn canaries() -> Vec<String> {
    (0..6)
        .map(|n| {
            if n % 2 == 0 {
                format!("syntheticCanaryToken{n}ZaQwSxEdCvRfTgBhYj")
            } else {
                format!("zQ8vN2rK7xP4mT9aF6wH3cS5uD1jL0eB_yGqR{o}", o = n)
            }
        })
        .collect()
}

// Rules: symbol_runs, slash_run, credential_name, key_field, url_segments, url_identifier
// Rules: email_identifier
#[test]
fn synthetic_secret_canaries_absent_from_storage_and_lookup_outputs() {
    let serial = serial();
    let mut values = canaries();
    let line = |id: &str, typ: &str, value: serde_json::Value| {
        serde_json::json!({"type":typ,"uuid":id,"sessionId":"canary-session","cwd":"/synthetic","message":value}).to_string()+"\n"
    };
    let mut data = String::new();
    for (i, value) in values.iter().enumerate() {
        let text = if i % 2 == 0 {
            format!("Bearer {value}")
        } else {
            value.clone()
        };
        let m = match i / 2 {
            0 => serde_json::json!({"role":"user","content":format!("needle {text}")}),
            1 => {
                serde_json::json!({"role":"assistant","model":"model","content":[{"type":"tool_use","id":format!("call-{i}"),"name":"Bash","input":{"command":format!("printf 'needle {text}'")}}]})
            }
            _ => {
                serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"call-2","is_error":false,"content":format!("needle {text}")}]})
            }
        };
        data += &line(
            &format!("event-{i}"),
            if i / 2 == 1 { "assistant" } else { "user" },
            m,
        );
    }
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/credential-context.json")).unwrap();
    for (i, f) in fixture["labels"].as_array().unwrap().iter().enumerate() {
        let label = f["label"].as_str().unwrap();
        let value = f["value"].as_str().unwrap();
        values.push(value.into());
        let mut input = serde_json::json!({"command":format!("printf 'needle {label}={value}'")});
        input
            .as_object_mut()
            .unwrap()
            .insert(label.into(), value.into());
        for (kind, message) in [
            (
                "user",
                serde_json::json!({"role":"user","content":format!("needle {label}: {value}")}),
            ),
            (
                "assistant",
                serde_json::json!({"role":"assistant","content":[{"type":"tool_use","id":format!("label-{i}"),"name":"Bash","input":input}]}),
            ),
            (
                "user",
                serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":format!("label-{i}"),"is_error":false,"content":format!("needle {label}={value}")}]}),
            ),
        ] {
            data += &line(&format!("label-{i}-{kind}"), kind, message);
        }
    }
    for (i, case) in fixture["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let text = case["input"].as_str().unwrap();
        values.extend(
            case["canaries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned()),
        );
        for (kind, message) in [
            (
                "user",
                serde_json::json!({"role":"user","content":format!("needle {text}")}),
            ),
            (
                "assistant",
                serde_json::json!({"role":"assistant","content":[{"type":"tool_use","id":format!("assignment-{i}"),"name":"Bash","input":{"command":text}}]}),
            ),
            (
                "user",
                serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":format!("assignment-{i}"),"is_error":false,"content":format!("needle {text}")}]}),
            ),
        ] {
            data += &line(&format!("assignment-{i}-{kind}"), kind, message);
        }
    }
    for key in ["symbol", "slash", "url_path", "url_query", "uuid_layout"] {
        let value = fixture[key].as_str().unwrap();
        values.push(value.into());
        let carrier = match key {
            "url_path" => format!("https://hooks.slack.com/services/T123/B456/{value}"),
            "url_query" => format!("https://a.io/?ref={value}"),
            _ => value.to_owned(),
        };
        data += &line(
            key,
            "user",
            serde_json::json!({"role":"user","content":format!("needle my password is {carrier} ok")}),
        );
        data += &line(
            &format!("{key}-input"),
            "assistant",
            serde_json::json!({"role":"assistant","content":[{"type":"tool_use","id":key,"name":"Bash","input":{"command":format!("printf 'needle {carrier}'")}}]}),
        );
        data += &line(
            &format!("{key}-result"),
            "user",
            serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":key,"is_error":false,"content":format!("needle {carrier}")}]}),
        );
    }
    data += &line(
        "public-identifiers",
        "user",
        serde_json::json!({"role":"user","content":format!("needle {}",fixture["identifiers"].as_array().unwrap().iter().map(|v|v.as_str().unwrap()).collect::<Vec<_>>().join(" "))}),
    );
    let (dir, mut store, roots) = indexed_files(&CLAUDE, &[("canary-session", &data)]);
    assert_canaries_absent_from_storage(
        dir.path(),
        &values.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    for v in fixture["identifiers"].as_array().unwrap() {
        let value = v.as_str().unwrap();
        let hits = search_hits(&mut store.db, value, &Filters::default(), 20).unwrap();
        assert!(
            hits.iter().any(|h| stored(&store.db, h).contains(value)),
            "public identifier lost"
        );
    }
    let mut outputs = Vec::new();
    for args in [
        vec!["index"],
        vec!["search", "needle"],
        vec![
            "grep",
            "needle",
            "--session",
            "canary-session",
            "--limit",
            "1000",
        ],
        vec!["show", "canary-session", "--full"],
        vec!["show", "canary-session", "--raw"],
        vec!["show", "canary-session:1-1000"],
        vec!["grep", "needle"],
        vec!["count", "commands"],
        vec!["count", "failures"],
        vec!["count", "denials"],
        vec!["doctor"],
        vec!["sql", "SELECT * FROM events"],
        vec!["sql", "SELECT * FROM commands"],
    ] {
        let output = sessidx(&serial, &store.path, &roots, &args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        outputs.extend_from_slice(&output.stdout);
        outputs.extend_from_slice(&output.stderr);
    }
    for v in &values {
        assert!(
            !outputs.windows(v.len()).any(|b| b == v.as_bytes()),
            "canary leaked to command output"
        );
    }
    assert_canaries_absent_from_storage(
        dir.path(),
        &values.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

// Rules: body_entropy, basic_auth, credential_assignments
#[test]
fn adversarial_hex_fragments_basic_and_passphrase_canaries_are_removed() {
    let values: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/privacy.json")).unwrap();
    let text = format!(
        "needle {} token={} Authorization: Basic {} password = \"{}\" https://example.invalid/?token={} https://example.invalid/?page=2&key={} https://example.invalid/?access_token={}",
        values["unmarked"].as_str().unwrap(),
        values["hex"].as_str().unwrap(),
        values["basic"].as_str().unwrap(),
        values["passphrase"].as_str().unwrap(),
        values["query_short"].as_str().unwrap(),
        values["query_short"].as_str().unwrap(),
        values["query_short"].as_str().unwrap()
    );
    let data=serde_json::json!({"type":"user","uuid":"privacy-user","sessionId":"privacy","message":{"role":"user","content":text}}).to_string()+"\n"+&serde_json::json!({"type":"assistant","uuid":"privacy-input","sessionId":"privacy","message":{"role":"assistant","content":[{"type":"tool_use","id":"privacy-call","name":"Bash","input":{"command":"printf needle","part_one":values["part_one"],"part_two":values["part_two"]}}]}}).to_string()+"\n";
    let (dir, store, _) = indexed_files(&CLAUDE, &[("privacy", &data)]);
    let output = crate::common::records(&store.db, "privacy", 0)
        .unwrap()
        .0
        .into_iter()
        .map(|h| h.text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(output.contains("needle"), "{output}");
    for value in values
        .as_object()
        .unwrap()
        .values()
        .filter_map(|v| v.as_str())
    {
        assert!(
            !output.contains(value),
            "adversarial canary leaked on display"
        );
        assert_canaries_absent_from_storage(dir.path(), &[value]);
    }
}

#[test]
fn grep_keeps_a_hit_whose_match_redaction_removed_and_marks_it() {
    let serial = serial();
    let values: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/privacy.json")).unwrap();
    let secret = values["unmarked"].as_str().unwrap();
    let line = |uuid: &str, content: String| {
        serde_json::json!({"type":"user","uuid":uuid,"sessionId":"redacted","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":content}}).to_string() + "\n"
    };
    // The text is written anew, without the space that this record has.
    let spaced = line("spaced", "needle".into()).replace("\"timestamp\":", "\"timestamp\": ");
    let data = line("short", format!("needle {secret}"))
        + &line("long", format!("needle {secret} {}", "pad ".repeat(200)))
        + &spaced;
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("redacted", &data)]);
    let out = sessidx(
        &serial,
        &store.path,
        &roots,
        &["grep", secret, "--session", "redacted"],
    )
    .output()
    .unwrap();
    assert!(
        !out.stdout
            .windows(secret.len())
            .any(|b| b == secret.as_bytes()),
        "canary leaked to grep output"
    );
    let rows = stream(&out, 0);
    assert_eq!(rows.len(), 3);
    for row in &rows[..2] {
        assert_eq!(row["match_located"], false, "{row}");
        assert!(row["text"].as_str().unwrap().contains("needle"), "{row}");
    }
    assert!(rows[0].get("cut").is_none());
    // The longer record shows its prefix.
    let shown = rows[1]["text"].as_str().unwrap();
    let cut = &rows[1]["cut"][0];
    assert_eq!(cut["field"], "/text");
    assert_eq!(cut["offset"], 0);
    assert_eq!(cut["kept"], shown.len());
    assert!(shown.len() > query::EXCERPT_BYTES - 4 && shown.len() <= query::EXCERPT_BYTES);
    assert!(cut["bytes"].as_u64().unwrap() > query::EXCERPT_BYTES as u64);
    // Neither cause is told from the other.
    let label = " · matched in the log, not in the text shown";
    for (pattern, hits, elsewhere) in [(secret, 2, 2), ("\"timestamp\": ", 1, 1), ("needle", 3, 0)]
    {
        let args = ["grep", pattern, "--session", "redacted"];
        let (page, _) = text(&serial, &store.path, &roots, &args);
        assert_eq!(page.matches("\nredacted:").count(), hits, "{page}");
        assert_eq!(page.matches(label).count(), elsewhere, "{page}");
    }
}

// Rules: known_token_prefix, key_label, body_identifiers, identifier_atoms, path_locator
#[test]
fn body_identifiers_are_searchable_and_credential_context_stays_redacted() {
    let (_, mut store, _) = indexed_files(
        &CLAUDE,
        &[("identifiers", include_str!("../fixtures/identifiers.jsonl"))],
    );
    for value in [
        "0123456789abcdef1032547698badcfe89abcdef",
        "0xabcdef0123456789abcdef0123456789abcdef01",
        "01234567-89ab-cdef-0123-456789abcdef",
        "/synthetic/long-project-directory/source.rs",
        "tools.exec_command",
        "os.path.join",
        "std::fs::File::try_lock",
        "a.b.c_d2",
        "_module_42::Foo_Bar1/Item99",
        "tools.exec_command:",
        "std::fs::File::try_lock.",
        "--max-output-tokens",
        "--dangerously-skip-permissions",
        "/path/to/session.jsonl:42",
        "/path/to/session.jsonl:42:7",
        "src/redaction.rs:83",
        "a/b.rs:12:5",
        "crates/core/src/main.rs:107",
        ".github/workflows/check.yml",
        "./scripts/upload.sh",
        "../../sessidx/src/main.rs",
        "node_modules/.bin/eslint",
        ".cargo/mutants.toml",
        "docs/releases/0.0.2.md",
        "claude-sonnet-4-5-20250929",
        "@types/node/index.d.ts",
        "/synthetic/node_modules/@scope/pkg/index.js",
        "react-dom@18.2.0-beta.4",
        "@/components/ui/SearchBox.tsx",
        "...ponentSearchBoxHeader",
        "..SearchOptions::default",
        "/compact_summary_handoff",
        "alphaBetaGammaDelta/../omegaPsi",
        "2026-10-08T15:23:34.928Z",
        "2026-09-17T23:58:46.731942+08:00",
        "release...feature-login",
        "HEAD:src/redaction.rs",
        "helpers:pinGitHubActionDigests",
        "PostToolUseFailure:Bash",
        "/synthetic/project/src/",
        "src/redaction/module/",
        "3f9c2a71-5d4e-4b8a-9c06-e2d1b7a4f580.jsonl",
        "x86_64-apple-darwin",
        "codex://threads/01234567-89ab-cdef-0123-456789abcdef",
        "rollout-2026-10-06T15-11-28-01234567-89ab-cdef-0123-456789abcdef.jsonl",
        "rollout-2026-10-06T15-11-28-01a2b3c4-d5e6-7f80-9a1b-2c3d4e5f6a7b.jsonl",
        "2026-10-12T07-20-15-738Z_01a2b3c4-d5e6-7f80-9a1b-2c3d4e5f6a7b.jsonl",
        "crates/core/src/main.rs:107:4:8",
        "alphaBetaGammaDelta/.../omegaPsi",
        "order:9182736455647382",
        "/synthetic/vR9xT6qA2nL8cP4hY0sD7f/main.rs:12",
        "/synthetic/vR9xT6qA2nL8cP4hY0sD7f/",
    ] {
        let hits = search_hits(
            &mut store.db,
            &format!("identifierneedle {value}"),
            &Filters::default(),
            20,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(stored(&store.db, &hits[0]).contains(value));
    }
    // `sql` prints stored text as stored.
    let rows = counting::sql(
        &mut store.db,
        "SELECT ts FROM events WHERE session_id='identifiers' AND ts IS NOT NULL",
        None,
    )
    .unwrap();
    assert_eq!(
        rows,
        [serde_json::json!({"ts": "2026-10-08T15:23:34.928Z"})]
    );
    let context = search_hits(&mut store.db, "contextneedle", &Filters::default(), 20).unwrap();
    assert_eq!(context.len(), 1);
    for value in [
        "0123456789abcdef1032547698badcfe89abcdef",
        "0xabcdef0123456789abcdef0123456789abcdef01",
        "01234567-89ab-cdef-0123-456789abcdef",
        "vR9xT6qA2nL8cP4hY0sD7fG3jK5mB1wZ",
        "tools.exec_command",
        "std::fs::File::try_lock",
        "ghp_AlphabeticSyntheticToken",
        "_module_42::Foo_Bar1/Item99",
        "a1b2.c3d4_e5F6.g7H8",
        "src/redaction.rs:83",
        "vR9xT6qA2nL8cP4hY0sD7fG3jK5mB1wZ:83",
        "vR9xT6qA2nL8cP4hY0sD7fG3jK5mB1wZ:12:5",
        "./vR9xT6qA2nL8cP4hY0sD7f/G3jK5mB1wZ",
        ".vR9xT6qA2nL8cP4hY0sD7fG3jK5",
        "/vR9xT6qA2nL8cP4hY0sD7fG3jK5mB",
        "2026/10/10/vR9xT6qA2nL8cP4hY0",
        "0123456789.0123456789-0123456789/0123456789",
        "0123456789/0123456789/0123456789/_",
        "2026-10-08T15:23:34.928Zq7Xk9Lm2",
        "HEAD:q7Zx9Lm2Pw4Rt8Vb",
        "src/vR9xT6qA2nL8cP4hY0sD7f/",
        "vR9xT6qA2nL8cP4hY0sD7fG3jK5.jsonl",
        "/synthetic/vR9xT6qA2nL8+cP4hY0sD7fG3jK5",
    ] {
        assert!(
            !stored(&store.db, &context[0]).contains(value),
            "synthetic context control survived: {value}"
        );
    }
    let input = search_hits(&mut store.db, "identifierinput", &Filters::default(), 20).unwrap();
    assert_eq!(input.len(), 1);
    assert!(stored(&store.db, &input[0]).contains("tools.exec_command"));
    assert!(!stored(&store.db, &input[0]).contains("std::fs::File::try_lock"));
    let stored: String = store
        .db
        .query_row("SELECT text FROM events WHERE kind='tool_call'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let args: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        args["namespace_members"],
        "01234567-89ab-cdef-0123-456789abcdef"
    );
    assert_eq!(
        args["schema_properties"],
        "0123456789abcdef1032547698badcfe89abcdef"
    );
    let withheld = "identifierinput 0xabcdef0123456789abcdef0123456789abcdef01";
    let found = search(&mut store.db, withheld, &Filters::default(), 20).unwrap();
    assert_eq!(found.ranked.matched_across, Some(found.sessions.len()));
    assert!(stored.contains("0123456789abcdef1032547698badcfe89abcdef"));
    assert!(!stored.contains("0xabcdef0123456789abcdef0123456789abcdef01"));
    assert!(!stored.contains("vR9xT6qA2nL8cP4hY0sD7fG3jK5mB1wZ"));
}

// Rules: identifier_structure_randomness
#[test]
fn path_and_version_structure_never_exempts_random_pieces() {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut piece = || {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut bytes: Vec<u8> = (0..12)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ALPHABET[(state % ALPHABET.len() as u64) as usize]
            })
            .collect();
        // A digit between letters, as in generated tokens, keeps the piece out of the identifier shape.
        bytes[4..7].copy_from_slice(b"q7Z");
        String::from_utf8(bytes).unwrap()
    };
    for layout in [
        "./<1>/<2>",
        "../<1>/<2>",
        ".<1><2>",
        "<1>/.<2>",
        "@<1>/<2>",
        "@/<1>/<2>",
        "...<1><2>",
        "..<1>::<2>",
        "/<1><2>",
        "<1>/<2>/0.0.2",
        "<1>-<2>-20250929",
        "<1>@<2>",
    ] {
        for _ in 0..200 {
            let token = layout.replace("<1>", &piece()).replace("<2>", &piece());
            assert_eq!(redaction::redact(&token), "[REDACTED]", "{layout}");
        }
    }
}

// Rules: pi_sections
#[test]
fn pi_sections_share_the_native_message_and_are_redacted() {
    let (dir, mut store, _) = indexed(&PI, include_str!("../fixtures/pi-sections.jsonl"));
    for term in ["contentneedle", "sectionneedle", "TypeSafe", "sectiontail"] {
        let hits = search_hits(&mut store.db, term, &Filters::default(), 20).unwrap();
        assert_eq!(hits.len(), 1, "{term}");
        assert_eq!(hits[0].what.role, "system");
    }
    let messages: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM events WHERE canonical=1 AND kind='message'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(messages, 1);
    assert_canaries_absent_from_storage(dir.path(), &["Q8vN2rK7xP4mT9aF6wH3cS5uD1jL0eB"]);
}

// Rules: raw_scan
#[test]
fn scan_matches_original_ranges_before_redacting_display() {
    let token = "zQ8vN2rK7xP4mT9aF6wH3cS5uD1jL0eB_yGqR1";
    let data=serde_json::json!({"type":"user","uuid":"scan-before-redaction","sessionId":"scan-private","message":{"role":"user","content":format!("needle {token}")}}).to_string()+"\n";
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &[("scan-private", &data)]);
    let (hits, c) = query::scan(
        &mut store.db,
        token,
        &Filters {
            session: Some("scan-private".into()),
            ..Filters::default()
        },
        20,
        None,
        crate::common::ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(!hits[0].text.contains(token));
    assert!(!c.incomplete);
}

// Rules: credential_value_only, cookie_header, credential_name_last_word, identifier_values
// Rules: json_key_collisions, stored_text_output
#[test]
fn names_decide_whether_a_value_is_a_credential_an_identifier_or_text() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/credential-context.json")).unwrap();
    let failures: Vec<_> = fixture["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, case)| {
            redaction::redact(case["input"].as_str().unwrap()) != case["expected"].as_str().unwrap()
        })
        .map(|(i, _)| i)
        .collect();
    assert!(
        failures.is_empty(),
        "assignment fixture cases failed: {failures:?}"
    );
    for (text, expected) in [
        (
            r#"id=thread_id="q7Zx9Lm2Pw4Rt8Vb api_key=abc123""#,
            r#"id=thread_id="q7Zx9Lm2Pw4Rt8Vb api_key=[REDACTED]""#,
        ),
        (
            r#"{"db_password":"hunter2","kept":1} api_key: abc123"#,
            r#"{"db_password":"[REDACTED]","kept":1} api_key: [REDACTED]"#,
        ),
        (
            "https://example.invalid/?api_key=abc&kept=1",
            "https://example.invalid/?api_key=[REDACTED]&kept=1",
        ),
        (
            "https://example.invalid/?kept=1&api_key=abc&tail=2",
            "https://example.invalid/?kept=1&api_key=[REDACTED]&tail=2",
        ),
        (
            "mysql --password hunter2hunter2 -u root",
            "mysql --password [REDACTED] -u root",
        ),
        (
            "thread_id=q7Zx9Lm2Pw4Rt8Vb request_id: req_011CzQ8vN2rK7xP4mT9aF6wH",
            "thread_id=q7Zx9Lm2Pw4Rt8Vb request_id: req_011CzQ8vN2rK7xP4mT9aF6wH",
        ),
        (r#"{"password":""#, r#"{"password":"[REDACTED]"#),
        ("password=alpha&bravo", "password=[REDACTED]"),
        ("password=alpha&bravo=charlie", "password=[REDACTED]"),
        ("password=&bravo=charlie", "password=[REDACTED]"),
        (
            r#"id="api_key=abc123" password_confirmation: abc123 apiKeyValue=abc123"#,
            r#"id="api_key=[REDACTED]" password_confirmation: [REDACTED] apiKeyValue=[REDACTED]"#,
        ),
        (
            "time_to_first_token_ms=5 tokenizer: q7Zx9Lm2",
            "time_to_first_token_ms=5 tokenizer: q7Zx9Lm2",
        ),
        (
            r#"id="thread_id='synthetic" q7Zx9Lm2Pw4Rt8Vb"#,
            r#"id="thread_id='synthetic" [REDACTED]"#,
        ),
    ] {
        assert_eq!(redaction::redact(text), expected);
    }
    assert_eq!(
        redaction::Redacted::argv(&[
            "curl".into(),
            "--cookie".into(),
            "session=small; theme=light".into()
        ])
        .iter()
        .map(|a| &**a)
        .collect::<Vec<_>>(),
        ["curl", "--cookie", "[REDACTED]"]
    );
    let identifiers = "id=".repeat(8192);
    assert_eq!(
        redaction::redact(&format!("{identifiers}api_key=0123456789abcdef")),
        format!("{identifiers}api_key=[REDACTED]")
    );
    let query = format!(
        "https://example.invalid/?{}kept=1",
        "api_key=abc&".repeat(8192)
    );
    assert_eq!(
        redaction::redact(&query),
        format!(
            "https://example.invalid/?{}kept=1",
            "api_key=[REDACTED]&".repeat(8192)
        )
    );
    let serial = serial();
    let input = serde_json::json!({
        "command": "mysql --password hunter2hunter2 -u root",
        "ephemeral_1h_input_count": 1,
        "ephemeral_5m_input_count": 2,
        "input_tokens": 12,
        "password": 123456,
        "api_key_value": "0123456789abcdef",
        "tool_use_id": "toolu_01AbCdEfGhIjKlMnOpQrStUv",
        "sessionId": "vR9xT6qA2nL8cP4hY0sD7fG3jK5",
        "toolUseID": "vR9xT6qA2nL8cP4hY0sD7fG3jK5",
        "thread_ids": ["vR9xT6qA2nL8cP4hY0sD7fG3jK5"],
        "parent_id": "sk-SyntheticKeyThree3",
        "AWSAccessKey": "plain",
        "cookies": [{"name": "session", "value": "tiny"}],
        "cookie": "small",
        "session": "public-session",
        "description": "vR9xT6qA2nL8cP4hY0sD7fG3jK5",
        "sk-SyntheticKeyOne1": 1,
        "sk-SyntheticKeyTwo2": 2
    });
    let data = serde_json::json!({"type":"assistant","uuid":"names","sessionId":"session-q7Zx9Lm2Pw4Rt8Vb","message":{"role":"assistant","content":[{"type":"tool_use","id":"names-call","name":"Bash","input":input}]}}).to_string() + "\n";
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("session-q7Zx9Lm2Pw4Rt8Vb", &data)]);
    let expected = serde_json::json!({
        "command": "mysql --password [REDACTED] -u root",
        "ephemeral_1h_input_count": 1,
        "ephemeral_5m_input_count": 2,
        "input_tokens": 12,
        "password": "[REDACTED]",
        "api_key_value": "[REDACTED]",
        "tool_use_id": "toolu_01AbCdEfGhIjKlMnOpQrStUv",
        "sessionId": "vR9xT6qA2nL8cP4hY0sD7fG3jK5",
        "toolUseID": "vR9xT6qA2nL8cP4hY0sD7fG3jK5",
        "thread_ids": ["vR9xT6qA2nL8cP4hY0sD7fG3jK5"],
        "parent_id": "[REDACTED]",
        "AWSAccessKey": "[REDACTED]",
        "cookies": "[REDACTED]",
        "cookie": "[REDACTED]",
        "session": "public-session",
        "description": "[REDACTED]",
        "[REDACTED]": 1,
        "[REDACTED]#2": 2
    });
    let rows = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[
                "sql",
                "SELECT session_id, text AS \"token=abc\" FROM events WHERE kind='tool_call'",
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    let row = &rows[0];
    assert_eq!(row["session_id"], "session-q7Zx9Lm2Pw4Rt8Vb");
    let stored: serde_json::Value =
        serde_json::from_str(row["token=abc"].as_str().unwrap()).unwrap();
    assert_eq!(stored, expected);
    let (shown, _) = crate::common::records(&store.db, "session-q7Zx9Lm2Pw4Rt8Vb", 0).unwrap();
    let record: serde_json::Value = serde_json::from_str(&shown[0].text).unwrap();
    assert_eq!(record["message"]["content"][0]["input"], expected);
    let argv: String = store
        .db
        .query_row("SELECT argv_json FROM commands", [], |r| r.get(0))
        .unwrap();
    assert_eq!(argv, r#"["mysql","--password","[REDACTED]","-u","root"]"#);
}

#[test]
fn native_identifiers_and_cwd_remain_queryable_with_body_entropy_redaction() {
    let session = "rollout-2026-05-01T10-30-00-syntheticId7QwX9rTbM3k";
    let cwd = "/synthetic/Code/GitHub/project-with-native-identifiers";
    let data=serde_json::json!({"type":"session_meta","payload":{"id":session,"cwd":cwd}}).to_string()+"\n"+&serde_json::json!({"type":"turn_context","payload":{"model":"claude-haiku-4-5-20251001"}}).to_string()+"\n"+&serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"needle"}]}}).to_string()+"\n";
    let (_, mut store, _) = indexed(&CODEX, &data);
    let hits = search_hits(
        &mut store.db,
        "needle",
        &Filters {
            session: Some(session.into()),
            cwd: Some(cwd.into()),
            ..Filters::default()
        },
        20,
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].model.as_deref(), Some("claude-haiku-4-5-20251001"));
}

// Rules: stored_strings
#[test]
fn labels_take_credential_patterns_but_not_the_run_verdict() {
    let values = canaries();
    let random = &values[1];
    assert_ne!(redaction::redact(random), *random);
    assert_eq!(&*redaction::Label::new(random), random);
    assert_eq!(
        &*redaction::Label::new(&format!("Bearer {}", values[0])),
        "[REDACTED]"
    );
    assert_eq!(
        &*redaction::Label::new(&format!("route?api_key={}", values[0])),
        "route?api_key=[REDACTED]"
    );
}

// Rules: private_key_block
#[test]
fn private_key_blocks_are_redacted_through_their_end_line_or_the_text_end() {
    // Alphabetic body lines are identifier-shaped, so entropy redaction keeps them.
    let body = "SyntheticPemBodyFirstLine\nSyntheticPemBodySecondLine";
    let mut failures = Vec::new();
    for (input, expected) in [
        (
            format!(
                "before\n-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\nafter"
            ),
            "before\n[REDACTED]\nafter",
        ),
        (
            format!("before\n-----BEGIN OPENSSH PRIVATE KEY-----\n{body}"),
            "before\n[REDACTED]",
        ),
        (
            format!(
                "before\n-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\nafter"
            ),
            "before\n[REDACTED]\nafter",
        ),
    ] {
        let actual = redaction::redact(&input);
        if actual != expected {
            failures.push(actual);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// Rules: fixed_length_token
#[test]
fn fixed_length_tokens_redact_only_their_exact_shape() {
    // Built at run time so the source holds no token-shaped literal for secret scanners.
    // Alphabetic bodies escape entropy redaction, so only the token rules can mask them.
    let letters = "abcdefghijklmnopqrstuvwxyz".repeat(3);
    let body = |n: usize| &letters[..n];
    let mut failures = Vec::new();
    for (token, redacted) in [
        (format!("hf_{}", body(34)), true),
        (format!("hf_{}", body(33)), false),
        (format!("hf_{}", body(35)), false),
        (format!("hf_{}1", body(33)), false),
        ("hf_hub_download".to_owned(), false),
        (format!("SG.{}.{}", body(22), body(43)), true),
        (format!("SG.{}.{}", body(21), body(43)), false),
        (format!("SG.{}.{}", body(22), body(42)), false),
        (format!("SG.{}.{}", body(22), body(44)), false),
        (format!("SG.{}.{}9", body(22), body(43)), false),
        (format!("SG.{}.{}_", body(22), body(43)), false),
    ] {
        let input = format!("needle {token} tail");
        let expected = if redacted {
            "needle [REDACTED] tail".to_owned()
        } else {
            input.clone()
        };
        if redaction::redact(&input) != expected {
            failures.push(token);
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

// Rules: token_prefix_list
#[test]
fn known_token_prefixes_redact_alphabetic_bodies_of_eight_or_more() {
    // Bodies are alphabetic and runs stay short or identifier-shaped, so only
    // the prefix pattern can redact them.
    let mut failures = Vec::new();
    for (token, redacted) in [
        ("sk-abcdefgh", true),
        ("sk-abcdefg", false),
        ("sk-abcdefghijkl", true),
        ("gho_abcdefgh", true),
        ("gho_abcdefghijkl", true),
        ("ghu_abcdefgh", true),
        ("ghs_abcdefgh", true),
        ("ghr_abcdefgh", true),
        ("github_pat_abcdefgh", true),
        ("xoxb-abcdefgh", true),
        ("xoxa-abcdefgh", true),
        ("xoxp-abcdefgh", true),
        ("xoxr-abcdefgh", true),
        ("xoxs-abcdefgh", true),
        ("AKIAabcdefgh", true),
        ("ASIAabcdefgh", true),
        ("AKIAabcdefg", false),
    ] {
        let input = format!("needle {token} tail");
        let expected = if redacted {
            "needle [REDACTED] tail".to_owned()
        } else {
            input.clone()
        };
        if redaction::redact(&input) != expected {
            failures.push(token);
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
