use crate::common::{indexed_files, serial, sessidx, stream, three_agents};
use serde_json::json;
use sessidx::model::Agent;
use std::fs;

#[test]
fn cli_streams_end_coverage_and_query_bound_cursors() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    for (args, kind, exit) in [
        (vec!["search", "sharedneedle"], "session", 0),
        (vec!["grep", "sharedneedle", "--agent", "claude"], "hit", 0),
        (vec!["show", "claude-session"], "record", 0),
        (vec!["count", "commands"], "count", 0),
        (vec!["sql", "SELECT 'row' AS type, 1 AS n"], "row", 0),
        (vec!["index"], "index", 0),
        (vec!["doctor"], "doctor", 0),
    ] {
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            exit,
        );
        assert!(rows[..rows.len() - 1].iter().all(|v| v["type"] == kind));
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], true);
        assert_eq!(end.get("stale"), Some(&json!(false)), "{args:?}");
        if kind == "record" {
            assert_eq!(rows[0]["record"]["message"]["content"], "sharedneedle");
        }
        if kind == "row" {
            assert_eq!(rows[0]["data"]["type"], "row");
        }
    }
    let rows = stream(
        &sessidx(&serial, &store.path, &roots, &["search", "absentneedle"])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["complete"], true);
    assert!(rows[0]["next"].is_null());
    assert_eq!(rows[0]["matched_sessions"], 0);
    // search has no cursor: its end counts the sessions it matched and names
    // what returned fewer. Rule: docs/formats.md `search_matched_sessions`.
    for (limit, returned, ended_by) in [("3", 3, None), ("1", 1, Some("limit"))] {
        let rows = stream(
            &sessidx(
                &serial,
                &store.path,
                &roots,
                &["search", "sharedneedle", "--limit", limit],
            )
            .output()
            .unwrap(),
            0,
        );
        let end = rows.last().unwrap();
        assert_eq!(rows.len() - 1, returned);
        assert_eq!(end["matched_sessions"], 3);
        assert_eq!(end.get("ended_by"), ended_by.map(|e| json!(e)).as_ref());
        assert_eq!(end["complete"], ended_by.is_none());
    }
    for args in [
        vec!["grep", "sharedneedle", "--agent", "claude"],
        vec!["show", "claude-session"],
    ] {
        let mut first = args.clone();
        first.extend(["--limit", "1"]);
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &first)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(rows.last().unwrap()["complete"], false);
        let cursor = rows.last().unwrap()["next"].as_str().unwrap();
        let mut second = first.clone();
        second.extend(["--cursor", cursor]);
        let page = stream(
            &sessidx(&serial, &store.path, &roots, &second)
                .output()
                .unwrap(),
            0,
        );
        assert_ne!(page[0]["ref"], rows[0]["ref"]);
        if args[0] == "grep" {
            second[1] = "changedneedle";
            stream(
                &sessidx(&serial, &store.path, &roots, &second)
                    .output()
                    .unwrap(),
                2,
            );
        }
    }
    stream(
        &sessidx(&serial, &store.path, &roots, &["grep", "absentneedle"])
            .output()
            .unwrap(),
        2,
    );
    stream(
        &sessidx(&serial, &store.path, &roots, &["sql", "DELETE FROM files"])
            .output()
            .unwrap(),
        2,
    );
    let mut final_cursor = String::new();
    for verb in ["grep", "show"] {
        let mut args = match verb {
            "show" => vec!["show", "claude-session"],
            _ => vec!["grep", "sharedneedle", "--agent", "claude"],
        };
        args.extend(["--limit", "1"]);
        let first = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            0,
        );
        let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
        *args.last_mut().unwrap() = "1000";
        args.extend(["--cursor", &cursor]);
        let expected = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            0,
        );
        let record = json!({"type":"user","uuid":format!("added-{verb}"),"sessionId":"claude-session","timestamp":"2030-01-01T00:00:00Z","message":{"role":"user","content":"sharedneedle"}});
        let mut data = fs::read_to_string(&roots[0].path).unwrap();
        data.push_str(&format!("{record}\n"));
        fs::write(&roots[0].path, data).unwrap();
        let appended = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(
            &appended[..appended.len() - 1],
            &expected[..expected.len() - 1]
        );
        final_cursor = cursor;
    }
    fs::write(&roots[0].path, "{\"type\":\"user\",\"uuid\":\"replacement\",\"sessionId\":\"claude-session\",\"message\":{\"role\":\"user\",\"content\":\"sharedneedle\"}}\n").unwrap();
    let invalid = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[
                "show",
                "claude-session",
                "--limit",
                "1",
                "--cursor",
                &final_cursor,
            ],
        )
        .output()
        .unwrap(),
        2,
    );
    assert!(
        invalid[0]["error"]
            .as_str()
            .unwrap()
            .contains("restart without --cursor")
    );
    let grep = [
        "grep",
        "sharedneedle",
        "--since",
        "2000-01-01",
        "--limit",
        "1",
    ];
    let fresh = stream(
        &sessidx(&serial, &store.path, &roots, &grep)
            .output()
            .unwrap(),
        0,
    );
    let cursor = fresh.last().unwrap()["next"].as_str().unwrap();
    stream(
        &sessidx(&serial, &store.path, &roots, &["index", "--full"])
            .output()
            .unwrap(),
        0,
    );
    let rebuilt = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[&grep[..], &["--cursor", cursor]].concat(),
        )
        .output()
        .unwrap(),
        2,
    );
    assert!(
        rebuilt[0]["error"]
            .as_str()
            .unwrap()
            .contains("restart without --cursor")
    );
}

#[test]
fn garbage_and_edited_cursor_fields_are_rejected() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let grep = [
        "grep",
        "sharedneedle",
        "--since",
        "2000-01-01",
        "--limit",
        "1",
    ];
    let resume = |cursor: &str, exit| {
        let out = sessidx(
            &serial,
            &store.path,
            &roots,
            &[&grep[..], &["--cursor", cursor]].concat(),
        )
        .output()
        .unwrap();
        stream(&out, exit)
    };
    let first = stream(
        &sessidx(&serial, &store.path, &roots, &grep)
            .output()
            .unwrap(),
        0,
    );
    let cursor = first.last().unwrap()["next"].as_str().unwrap();
    let garbage = resume("not-a-cursor", 2);
    assert!(
        garbage[0]["error"]
            .as_str()
            .unwrap()
            .contains("invalid cursor")
    );
    let original: serde_json::Value = serde_json::from_str(cursor).unwrap();
    resume(&original.to_string(), 0);
    let revision = original["revision"].as_i64().unwrap();
    for (field, value) in [
        ("version", json!(3)),
        ("after", json!([-1, 0, 0])),
        ("position", json!(0)),
        ("high_water", json!(-1)),
        ("revision", json!(-1)),
        ("revision", json!(revision + 1)),
    ] {
        let label = format!("{field}={value}");
        let mut edited = original.clone();
        edited[field] = value;
        let rows = resume(&edited.to_string(), 2);
        assert!(
            rows[0]["error"]
                .as_str()
                .unwrap()
                .contains("without --cursor"),
            "{label}"
        );
    }
}

#[test]
fn cursors_survive_changes_to_files_they_already_read() {
    let serial = serial();
    let line = |session: &str| {
        format!(
            "{}\n",
            json!({"type":"user","uuid":format!("{session}-1"),"sessionId":session,"timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"pageneedle"}})
        )
    };
    let (_dir, store, roots) = indexed_files(
        Agent::Claude,
        &[("a", &line("a")), ("b", &line("b")), ("c", &line("c"))],
    );
    let root = roots[0].path.clone();
    let run = |args: &[&str], exit| {
        stream(
            &sessidx(&serial, &store.path, &roots, args)
                .output()
                .unwrap(),
            exit,
        )
    };
    let refused = |rows: &[serde_json::Value]| {
        rows[0]["error"]
            .as_str()
            .unwrap()
            .contains("restart without --cursor")
    };
    // grep reads transcripts in file ID order, here a, b, then c.
    let grep = ["grep", "pageneedle", "--agent", "claude", "--limit"];
    let first = run(&[&grep[..], &["2"]].concat(), 0);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    fs::remove_file(root.join("a.jsonl")).unwrap();
    let rest = run(&[&grep[..], &["2", "--cursor", &cursor]].concat(), 0);
    assert_eq!(rest.len(), 2);
    assert!(rest[0]["ref"].as_str().unwrap().contains("/c.jsonl:"));
    assert_eq!(rest[1]["complete"], true);
    let first = run(&[&grep[..], &["1"]].concat(), 0);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    fs::remove_file(root.join("c.jsonl")).unwrap();
    assert!(refused(&run(
        &[&grep[..], &["1", "--cursor", &cursor]].concat(),
        2
    )));
}
