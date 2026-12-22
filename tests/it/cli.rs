use crate::common::{indexed_files, serial, sessidx, shell, stream, three_agents};
use serde_json::{Value, json};
use sessidx::adapters::{ADAPTERS, CLAUDE, CODEX};
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    process::Stdio,
    time::{Duration, Instant},
};

#[test]
fn cli_static_help_and_version_preserve_locators_and_errors_redact_values() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let invoke = |args: &[&str]| sessidx(&serial, &db, &[], args).output().unwrap();
    let help = invoke(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stderr.is_empty());
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("sessidx show /path/to/session.jsonl:42")
    );
    // With no arguments the same help is printed, exiting 2; a global option
    // without a command is still an argument error.
    let bare = shell(&serial, &format!("'{}'", env!("CARGO_BIN_EXE_sessidx")))
        .env("HOME", dir.path())
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(2));
    assert_eq!(bare.stdout, help.stdout);
    assert!(bare.stderr.is_empty());
    let no_command = stream(&invoke(&[]), 2);
    assert!(
        no_command[0]["error"]
            .as_str()
            .unwrap()
            .contains("requires a subcommand")
    );
    let version = invoke(&["--version"]);
    assert_eq!(version.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&version.stdout),
        concat!("sessidx ", env!("CARGO_PKG_VERSION"), "\n")
    );
    let value = "zQ8vN2rK7xP4mT9aF6wH3cS5uD1jL0eB_yGqR1";
    let error = invoke(&["search", "needle", "--agent", value]);
    let rows = stream(&error, 2);
    assert!(rows[0]["error"].as_str().unwrap().contains("[REDACTED]"));
    assert!(!String::from_utf8_lossy(&error.stdout).contains(value));
    assert!(error.stderr.is_empty());
    assert!(!db.exists());
}

#[test]
fn cli_validates_enum_values_and_unions_agents() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let agents = ADAPTERS.iter().map(|a| a.name).collect::<Vec<_>>();
    for (flag, bad, values) in [
        ("--agent", "claude_code", agents),
        (
            "--role",
            "toolResult",
            vec![
                "user",
                "assistant",
                "tool",
                "system",
                "developer",
                "unknown",
            ],
        ),
        (
            "--session-kind",
            "delegated",
            vec!["main", "subagent", "unknown"],
        ),
    ] {
        let rows = stream(
            &sessidx(
                &serial,
                &store.path,
                &roots,
                &["search", "sharedneedle", flag, bad],
            )
            .output()
            .unwrap(),
            2,
        );
        let error = rows[0]["error"].as_str().unwrap();
        for value in values {
            assert!(error.contains(value));
        }
        let listed = if flag == "--agent" {
            "It reads "
        } else {
            "possible values"
        };
        assert!(error.contains(listed), "{error}");
    }
    let rows = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[
                "search",
                "sharedneedle",
                "--agent",
                "claude",
                "--agent",
                "pi",
                "--role",
                "user",
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    let data = &rows[..rows.len() - 1];
    assert_eq!(data.len(), 2);
    assert!(
        data.iter()
            .all(|v| v["agent"] == "claude" || v["agent"] == "pi")
    );
    let rows = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[
                "search",
                "sharedneedle",
                "--session",
                roots[0].path.to_str().unwrap(),
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(rows.len(), 2);
    assert!(
        rows[..1]
            .iter()
            .all(|r| r["path"] == roots[0].path.to_str().unwrap())
    );
}

#[test]
fn a_closed_stdout_ends_quietly() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    // Output larger than the pipe buffer forces a write after the reader is gone.
    let query = "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<5000) SELECT i, printf('%040d', i) AS pad FROM n";
    let mut child = sessidx(&serial, &store.path, &roots, &["sql", query])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_writer_contention_waits_within_the_refresh_budget() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let search = || {
        sessidx(&serial, &store.path, &roots, &["search", "sharedneedle"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    // A writer that releases the lock within the budget delays the query
    // instead of making it stale.
    let lock = store.lock(None).unwrap().unwrap();
    let child = search();
    std::thread::sleep(Duration::from_millis(300));
    drop(lock);
    let rows = stream(&child.wait_with_output().unwrap(), 0);
    let end = rows.last().unwrap();
    assert_eq!(end["complete"], true);
    assert_eq!(end["refresh"]["writer_busy"], false);
    // A writer that holds it past the budget leaves the query stale once the
    // budget is spent, and SQLite's own write lock does not block the read.
    let _lock = store.lock(None).unwrap().unwrap();
    store.db.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let start = Instant::now();
    let mut child = search();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(5) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("query waited on the writer lock past its budget");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let waited = start.elapsed();
    assert!(
        (Duration::from_secs(2)..Duration::from_secs(4)).contains(&waited),
        "{waited:?}"
    );
    let rows = stream(&child.wait_with_output().unwrap(), 0);
    let end = rows.last().unwrap();
    assert_eq!(end["stale"], true);
    assert_eq!(end["complete"], false);
    assert_eq!(end["refresh"]["writer_busy"], true);
}

#[test]
fn cli_rejects_malformed_values_in_one_end_record_naming_the_flag() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    for (args, expected) in [
        (
            vec!["search", "x", "--limit", "0"],
            vec!["'--limit <LIMIT>'", "1..=1000"],
        ),
        (
            vec!["show", "x", "--limit", "1001"],
            vec!["'--limit <LIMIT>'", "1..=1000"],
        ),
        (
            vec!["count", "commands", "--by", "agent,week,foo"],
            vec!["'foo' for '--by", "agent, model, role, week, session_kind"],
        ),
        (
            vec!["--root", "claude_code=/synthetic", "sql", "SELECT 1"],
            vec![
                "'--root <SOURCE=PATH>'",
                "'claude_code'",
                "claude, codex, pi",
                ", shell",
            ],
        ),
        (
            vec!["--root", "/synthetic", "index"],
            vec!["'--root <SOURCE=PATH>'", "SOURCE=PATH"],
        ),
        // An unset variable expanded into the flag.
        (
            vec!["--root", "shell=", "sql", "SELECT 1"],
            vec!["'--root <SOURCE=PATH>'", "PATH in SOURCE=PATH is empty"],
        ),
        // The measure example's candidate probe, which fails the run before
        // its report.
        (
            vec!["--root", "shell=", "--version"],
            vec!["'--root <SOURCE=PATH>'", "PATH in SOURCE=PATH is empty"],
        ),
        (
            vec!["grep", "x", "--since", "2026-13-01"],
            vec!["'--since <TIME>'", "RFC 3339 or YYYY-MM-DD"],
        ),
        (
            vec!["search", "x", "--until", "yesterday"],
            vec!["'--until <TIME>'", "RFC 3339 or YYYY-MM-DD"],
        ),
        (
            vec!["count", "commands", "--by", "agent", "--by", "model"],
            vec!["'--by [<BY>]' cannot be used multiple times"],
        ),
        (
            vec!["count", "commands", "--by", "model,role,model"],
            vec!["--by repeats model"],
        ),
        (
            vec!["count", "usage", "--by", "agent,role"],
            vec!["--by role applies to count commands, failures, and denials, not usage"],
        ),
        (
            vec!["count", "compactions", "--role", "user"],
            vec!["--role applies to", "not compactions"],
        ),
        (
            vec!["count", "usage", "--program", "rg"],
            vec!["--program applies to", "not usage"],
        ),
    ] {
        let out = sessidx(&serial, &db, &[], &args).output().unwrap();
        assert!(!db.exists(), "{args:?} opened the store");
        let rows = stream(&out, 2);
        let error = rows[0]["error"].as_str().unwrap();
        for part in expected {
            assert!(error.contains(part), "{args:?}: {error}");
        }
        assert!(!error.contains('\u{1b}'), "{args:?}: {error}");
        assert!(out.stderr.is_empty());
    }
}

#[test]
fn cli_count_groupings_and_date_bounds_parse_at_the_boundary() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let count = |args: &[&str], exit| {
        let mut args = args.to_vec();
        args.insert(0, "count");
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            exit,
        );
        rows[..rows.len() - 1].to_vec()
    };
    let keys = |row: &serde_json::Value| {
        let mut keys: Vec<_> = ["agent", "model", "role", "week", "session_kind"]
            .into_iter()
            .filter(|k| row.get(k).is_some())
            .collect();
        keys.sort();
        keys
    };
    let grouped = count(&["commands"], 0);
    assert_eq!(grouped.len(), 1);
    assert_eq!(keys(&grouped[0]), ["agent", "model", "role", "week"]);
    assert_eq!(grouped[0]["agent"], "claude");
    let total = count(&["commands", "--by"], 0);
    assert_eq!(total.len(), 1);
    assert!(keys(&total[0]).is_empty());
    assert_eq!(total[0]["sites"], 1);
    let chosen = count(&["commands", "--by", "session_kind,agent"], 0);
    assert_eq!(keys(&chosen[0]), ["agent", "session_kind"]);
    let search = |bound: &[&str], exit| {
        let mut args = vec!["search", "sharedneedle"];
        args.extend(bound);
        let out = sessidx(&serial, &store.path, &roots, &args)
            .output()
            .unwrap();
        stream(&out, exit).len() - 1
    };
    // Every synthetic message is at 2026-10-01T00:00:00Z.
    assert_eq!(search(&["--since", "2026-10-01"], 0), 3);
    assert_eq!(search(&["--since", "2026-10-01T00:00:00.001Z"], 1), 0);
    assert_eq!(search(&["--until", "2026-10-01T02:00:00+02:00"], 1), 0);
    assert_eq!(search(&["--until", "2026-10-01T02:00:01+02:00"], 0), 3);
}

#[test]
fn empty_grep_show_count_and_sql_results_exit_one_with_a_complete_end() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    for args in [
        vec!["grep", "absentneedle", "--agent", "claude"],
        vec!["show", "claude-session", "--messages", "--role", "system"],
        vec!["count", "commands", "--agent", "pi"],
        vec!["sql", "SELECT 1 AS n WHERE 0"],
    ] {
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            1,
        );
        assert_eq!(rows.len(), 1, "{args:?}");
        assert_eq!(rows[0]["complete"], true, "{args:?}");
        assert!(rows[0].get("error").is_none(), "{args:?}");
    }
}

#[test]
fn unmatched_session_selectors_fail_naming_the_selector() {
    let serial = serial();
    let records: String = (0..2)
        .map(|i| format!("{}\n", json!({"type":"user","uuid":format!("u-{i}"),"sessionId":"deleted-session","message":{"role":"user","content":"sharedneedle"}})))
        .collect();
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[("claude-session", &records), ("deleted-session", &records)],
    );
    let deleted = roots[0].path.join("deleted-session.jsonl");
    let deleted = deleted.to_str().unwrap();
    let first = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &["show", deleted, "--limit", "1"],
        )
        .output()
        .unwrap(),
        0,
    );
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    fs::remove_file(deleted).unwrap();
    let absent = roots[0].path.join("absent.jsonl");
    let absent = absent.to_str().unwrap();
    let absent_ref = format!("{absent}:1");
    for (selector, args) in [
        // A prefix of a session ID.
        ("claude-sess", vec!["show", "claude-sess"]),
        (
            "claude-sess",
            vec![
                "sql",
                "--bind-session",
                "claude-sess",
                "SELECT :transcript_id",
            ],
        ),
        (
            "claude-sess",
            vec!["search", "sharedneedle", "--session", "claude-sess"],
        ),
        (absent, vec!["show", &absent_ref]),
        (
            deleted,
            vec!["show", deleted, "--limit", "1", "--cursor", &cursor],
        ),
    ] {
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            2,
        );
        let error = rows.last().unwrap()["error"].as_str().unwrap();
        assert!(
            error.contains(&format!("selector {selector} names no indexed transcript")),
            "{args:?}: {error}"
        );
        assert!(error.contains("sessidx index finishes"), "{error}");
        assert!(error.contains("sessidx search"), "{error}");
    }
    // A refresh that could not take the writer lock still leaves the selector
    // an error rather than an empty incomplete result.
    let _lock = store.lock(None).unwrap().unwrap();
    let rows = stream(
        &sessidx(&serial, &store.path, &roots, &["show", "claude-sess"])
            .output()
            .unwrap(),
        2,
    );
    let error = rows.last().unwrap()["error"].as_str().unwrap();
    assert!(
        error.contains("selector claude-sess names no indexed transcript"),
        "{error}"
    );
}

#[test]
fn provenance_labels_are_unredacted_and_none_when_absent() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let query = "SELECT DISTINCT kind,ok_source FROM events ORDER BY 1,2";
    let rows = stream(
        &sessidx(&serial, &store.path, &roots, &["sql", query])
            .output()
            .unwrap(),
        0,
    );
    let shown: Vec<Value> = rows
        .iter()
        .filter(|r| r["type"] == "row")
        .map(|r| r["data"].clone())
        .collect();
    let stored: Vec<Value> = store
        .db
        .prepare(query)
        .unwrap()
        .query_map([], |r| {
            Ok(json!({
                "kind": r.get::<_, String>(0)?,
                "ok_source": r.get::<_, Option<String>>(1)?,
            }))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(shown, stored);
    // A call or result names its evidence, `none` without any; no other kind
    // has an outcome to name.
    assert!(stored.iter().any(|r| r["ok_source"] == "none"));
    for row in stored {
        let outcome = row["kind"] == "tool_call" || row["kind"] == "tool_result";
        assert_eq!(row["ok_source"].is_null(), !outcome, "{row}");
    }
}

#[test]
fn sql_answers_after_refreshing_the_index() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let later = json!({"type":"user","uuid":"c-later","sessionId":"claude-session","timestamp":"2026-10-02T00:00:00Z","message":{"role":"user","content":"laterneedle"}});
    fs::OpenOptions::new()
        .append(true)
        .open(&roots[0].path)
        .unwrap()
        .write_all(format!("{later}\n").as_bytes())
        .unwrap();
    let rows = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[
                "sql",
                "SELECT max_ts FROM sessions WHERE session_id = 'claude-session'",
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(rows[0]["data"]["max_ts"], "2026-10-02T00:00:00.000Z");
    assert_eq!(rows[1]["stale"], false);
}

#[test]
fn sql_binds_one_session_and_refuses_ambiguous_or_unused_bindings() {
    let serial = serial();
    let fixture = include_str!("../fixtures/codex.jsonl");
    let (_dir, store, roots) = indexed_files(&CODEX, &[("one", fixture)]);
    let sql = |args: &[&str], exit| {
        let out = sessidx(&serial, &store.path, &roots, args)
            .output()
            .unwrap();
        stream(&out, exit)
    };
    let link = "codex://threads/codex-fixture";
    let query = "SELECT DISTINCT path, :transcript_id AS id FROM events WHERE transcript_id = :transcript_id";
    let by_session = "SELECT DISTINCT path, :session_id AS id FROM events WHERE session_id = :session_id ORDER BY path";
    let first = roots[0].path.join("one.jsonl");
    let second = roots[0].path.join("two.jsonl");
    let single = sql(&["sql", "--bind-session", link, query], 0);
    assert_eq!(single[0]["data"]["path"], json!(first));
    // A second transcript of the same parent: parts of one session.
    fs::write(&second, fixture).unwrap();
    let rows = sql(&["sql", "--bind-session", link, by_session], 0);
    assert_eq!(
        rows[1]["data"],
        json!({"path": second, "id": "codex-fixture"})
    );
    let parts = sql(&["sql", "--bind-session", link, query], 2);
    let error = parts[0]["error"].as_str().unwrap();
    assert!(
        error.contains("parts of one session")
            && error.ends_with(&format!("{}, {}", first.display(), second.display())),
        "{error}"
    );
    for path in [&first, &second] {
        let path = path.to_str().unwrap();
        let rows = sql(&["sql", "--bind-session", path, query], 0);
        assert_eq!(rows[0]["data"]["path"], path);
        assert_eq!(rows.len(), 2);
    }
    // Under another parent the ID names two sessions, whatever is read.
    let child = fixture.replacen(
        r#""id":"codex-fixture","#,
        r#""id":"codex-fixture","source":{"subagent":{"thread_spawn":{"parent_thread_id":"other"}}},"#,
        1,
    );
    assert_ne!(child, fixture);
    fs::write(&second, child).unwrap();
    let two = sql(&["sql", "--bind-session", link, by_session], 2);
    let error = two[0]["error"].as_str().unwrap();
    assert!(
        error.contains("different sessions") && error.contains(second.to_str().unwrap()),
        "{error}"
    );
    let path = first.to_str().unwrap();
    for args in [
        &["sql", query][..],
        &["sql", "--bind-session", path, "SELECT ':transcript_id'"],
        &["sql", "--bind-session", path, "SELECT :other"],
        &["sql", "--bind-session", path, "SELECT :transcript_id, ?"],
    ] {
        let rows = sql(args, 2);
        let error = rows[0]["error"].as_str().unwrap();
        assert!(
            error.contains("--bind-session") && error.contains(":transcript_id"),
            "{error}"
        );
    }
}

#[test]
fn a_search_session_states_an_unknown_cwd_and_parent_as_null() {
    let serial = serial();
    let record = r#"{"type":"user","uuid":"u","sessionId":"bare","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"quokka"}}"#;
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("bare", &format!("{record}\n"))]);
    let out = sessidx(&serial, &store.path, &roots, &["search", "quokka"])
        .output()
        .unwrap();
    let session = stream(&out, 0).remove(0);
    for field in ["cwd", "parent_session_id"] {
        assert_eq!(session.get(field), Some(&json!(null)), "{field}: {session}");
    }
}

#[test]
fn sql_counts_chinese_words_through_fts_query() {
    let serial = serial();
    let records = [
        json!({"type":"user","uuid":"u1","sessionId":"cjk","message":{"role":"user","content":"部署时出现权限拒绝"}}),
        json!({"type":"user","uuid":"u2","sessionId":"cjk","message":{"role":"user","content":"部署成功"}}),
    ];
    let content: String = records.iter().map(|r| format!("{r}\n")).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("cjk", &content)]);
    let count = |matched: &str| {
        let sql = format!(
            "SELECT agent, role, count(*) AS events FROM events WHERE id IN (SELECT rowid FROM fts WHERE fts MATCH {matched}) GROUP BY agent, role"
        );
        let out = sessidx(&serial, &store.path, &roots, &["sql", &sql])
            .output()
            .unwrap();
        let exit = out.status.code().unwrap();
        (stream(&out, exit), exit)
    };
    let (rows, exit) = count("fts_query('权限拒绝')");
    assert_eq!(exit, 0, "{rows:?}");
    assert_eq!(
        rows[0]["data"],
        json!({"agent":"claude","role":"user","events":1})
    );
    assert_eq!(rows[1]["complete"], true);
    // The index holds Chinese spaced, so the raw phrase matches nothing while
    // the result is complete.
    let (rows, exit) = count("'\"权限拒绝\"'");
    assert_eq!(exit, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["complete"], true);
}

#[test]
fn search_and_fts_query_refuse_bare_operator_words() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let refused = |args: &[&str], word: &str| {
        let records = stream(
            &sessidx(&serial, &store.path, &roots, args)
                .output()
                .unwrap(),
            2,
        );
        let error = records[0]["error"].as_str().unwrap().to_owned();
        for part in [
            "joined with AND".to_owned(),
            "run one search per alternative".to_owned(),
            format!("quote the word as \"{word}\""),
        ] {
            assert!(error.contains(&part), "{error}");
        }
    };
    for word in ["OR", "AND", "NOT"] {
        refused(&["search", &format!("sharedneedle {word} other")], word);
    }
    refused(
        &["sql", "SELECT fts_query('sharedneedle OR other') AS q"],
        "OR",
    );
}

#[test]
fn sql_reads_without_holding_the_writer_lock() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    // Runs until the two-second limit stops it.
    let mut child = sessidx(
        &serial,
        &store.path,
        &roots,
        &[
            "sql",
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n) SELECT count(*) AS n FROM n",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let lock = store.lock(None).unwrap();
    assert!(child.try_wait().unwrap().is_none(), "sql ended early");
    assert!(lock.is_some(), "sql held the lock while reading");
    drop(lock);
    stream(&child.wait_with_output().unwrap(), 2);
}

#[test]
fn a_complete_window_links_to_the_question_and_a_later_correction() {
    let guard = serial();
    let lines = [
        ("user", "原来的要求是保留所有记录。"),
        ("assistant", "The first plan was temporary."),
        ("assistant", "API权限 Keep temporary access"),
        ("assistant", "Checking the implementation."),
        ("user", "改主意了。Revoke it instead."),
        ("user", "Please confirm the change."),
    ];
    let data: String = lines
        .iter()
        .enumerate()
        .map(|(i, (role, text))| {
            format!(
                "{}\n",
                json!({
                    "type":role,"uuid":format!("m{i}"),"sessionId":"plan",
                    "message":{"role":role,"content":text}
                })
            )
        })
        .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("plan", &data)]);
    let invoke = |args: &[&str], exit| {
        stream(
            &sessidx(&guard, &store.path, &roots, args).output().unwrap(),
            exit,
        )
    };
    let path = roots[0].path.join("plan.jsonl");
    let reference = |n| format!("{}:{n}", path.display());
    for words in ["权限", "api权限", r#""keep temporary""#, "权限 access"] {
        let hits = invoke(&["search", words], 0);
        assert_eq!(hits[0]["hits"][0]["ref"], reference(3));
    }
    assert_eq!(invoke(&["search", "限权"], 1)[0]["matched_sessions"], 0);
    let window = json!({"first_line":2,"last_line":4,"last_event_line":6,"previous_user":reference(1),"next_user":reference(5)});
    for args in [
        &[][..],
        &["--messages", "--role", "assistant"],
        &["--messages", "--role", "user"],
    ] {
        let target = reference(3);
        let mut cmd = vec!["show", &target, "--around", "1"];
        cmd.extend_from_slice(args);
        let page = invoke(&cmd, if args.last() == Some(&"user") { 1 } else { 0 });
        let end = page.last().unwrap();
        assert_eq!(end["complete"], true);
        assert_eq!(end["window"], window);
    }
    let page = invoke(&["show", &reference(3), "--around", "2", "--limit", "1"], 0);
    let end = page.last().unwrap();
    assert_eq!(end["window"]["previous_user"], Value::Null);
    assert_eq!(end["window"]["next_user"], reference(6));
    let next = invoke(&["show", &reference(5), "--messages", "--around", "0"], 0);
    assert_eq!(next[0]["text"], lines[4].1);
    assert!(
        invoke(&["show", "plan"], 0)
            .last()
            .unwrap()
            .get("window")
            .is_none()
    );
    let overview = invoke(
        &[
            "sql",
            "--bind-session",
            "plan",
            "SELECT DISTINCT line_no FROM events WHERE transcript_id=:transcript_id AND role='user' AND synthetic=0 ORDER BY line_no",
        ],
        0,
    );
    assert_eq!(
        overview[..3]
            .iter()
            .map(|r| r["data"]["line_no"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 5, 6]
    );

    // Appends are visible to a new request but never leak into a cursor's
    // user-line anchors or the last indexed event it reports.
    let start = invoke(&["show", &reference(3), "--limit", "1"], 0);
    let end = start.last().unwrap();
    assert_eq!(end["window"]["next_user"], Value::Null);
    let append = json!({"type":"user","uuid":"late","sessionId":"plan","message":{"role":"user","content":"Another change"}});
    writeln!(
        fs::OpenOptions::new().append(true).open(&path).unwrap(),
        "{append}"
    )
    .unwrap();
    let more = invoke(
        &[
            "show",
            &reference(3),
            "--cursor",
            end["next"].as_str().unwrap(),
        ],
        0,
    );
    assert_eq!(more.last().unwrap()["window"], end["window"]);
    let fresh = invoke(&["show", &reference(3)], 0);
    let window = &fresh.last().unwrap()["window"];
    assert_eq!(window["last_event_line"], 7);
    assert_eq!(window["next_user"], reference(7));
}

/// The error names the flag and the choices, not only the encoding.
#[test]
fn an_agent_name_that_is_not_utf8_is_refused_with_the_names() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = sessidx(
        &serial,
        &dir.path().join("index.db"),
        &[],
        &["search", "x", "--agent"],
    )
    .arg(OsStr::from_bytes(b"\xff"))
    .output()
    .unwrap();
    let error = stream(&out, 2)[0]["error"].as_str().unwrap().to_owned();
    for part in ["'--agent <AGENT>'", "claude, codex, pi"] {
        assert!(error.contains(part), "{error}");
    }
}
