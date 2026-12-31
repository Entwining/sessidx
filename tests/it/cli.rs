use crate::common::{indexed_files, serial, sessidx, shell, stream, text, three_agents};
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

// Rules: static_help
#[test]
fn cli_static_help_and_version_preserve_locators_and_errors_redact_values() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let invoke = |args: &[&str]| sessidx(&serial, &db, &[], args).output().unwrap();
    let help = invoke(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&help.stdout).contains("sessidx show SESSION:42"));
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
    // An error that comes after the arguments were read, in both forms.
    let statement = format!("SELECT '{value}' FROM requests one two");
    for args in [["sql", &statement], ["show", value]] {
        let (printed, code) = text(&serial, &db, &[], &args);
        assert_eq!(code, Some(2), "{printed}");
        assert!(printed.contains("[REDACTED]"), "{printed}");
        assert!(!printed.contains(value), "{printed}");
    }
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

// Rules: writer_lock_wait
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

// Rules: count_duplicate_group, root_empty_path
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
            vec!["grep", "x", "--limit", "1001"],
            vec!["'--limit <LIMIT>'", "1..=1000"],
        ),
        (
            vec!["show", "x", "--limit", "10"],
            vec!["show SESSION:A-B prints the lines from A to B; unexpected argument '--limit'"],
        ),
        (
            vec!["show", "x", "--from", "4", "--to=9"],
            vec!["show SESSION:A-B prints", "unexpected argument '--to'"],
        ),
        (
            vec!["show", "x", "--program", "rg"],
            vec!["unexpected argument '--program'"],
        ),
        (
            vec!["show", "x", "--messages"],
            vec!["--messages is gone", "show SESSION", "--full"],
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
            vec!["'--since <TIME>'", "YYYY-MM-DDTHH:MM[:SS] in UTC"],
        ),
        (
            vec!["search", "x", "--until", "2026-10-01T08"],
            vec!["'--until <TIME>'", "or RFC 3339"],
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
        for part in &expected {
            assert!(error.contains(part), "{args:?}: {error}");
        }
        assert!(!error.contains('\u{1b}'), "{args:?}: {error}");
        assert!(out.stderr.is_empty());
        let advice = "SESSION:A-B prints";
        let advised = expected.iter().any(|part| part.contains(advice));
        assert_eq!(error.contains(advice), advised, "{error}");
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
        vec!["show", "claude-session", "--role", "assistant"],
        vec!["count", "commands", "--agent", "pi"],
        vec!["sql", "SELECT 1 AS n WHERE 0"],
    ] {
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            1,
        );
        // Of a session without such a message, `show` prints what names it.
        assert_eq!(rows.len(), if args[0] == "show" { 2 } else { 1 });
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], true, "{args:?}");
        assert!(end.get("error").is_none(), "{args:?}");
    }
}

/// Agents pass the first characters of an ID. They are never taken for it, but
/// the error saves the search for the whole one.
// Rules: unmatched_selector
#[test]
fn the_error_for_the_start_of_an_id_names_the_only_session_that_begins_so() {
    let serial = serial();
    // Subagents of two sessions can have one ID.
    let logs = [
        ("one", "a1-one"),
        ("two", "a1-one"),
        ("three", "b1-one"),
        ("four", "b1-two"),
    ];
    let logs = logs.map(|(parent, id)| {
        let record = json!({"type":"user","uuid":parent,"agentId":id,"sessionId":parent,"message":{"role":"user","content":"kumquat"}});
        (parent, format!("{record}\n"))
    });
    let sessions = logs.each_ref().map(|(file, log)| (*file, &**log));
    let (_dir, store, roots) = indexed_files(&CLAUDE, &sessions);
    let find = |args: &[&str], code: i32| {
        let (page, exit) = text(&serial, &store.path, &roots, args);
        assert_eq!(exit, Some(code), "{page}");
        page
    };
    let named = "the only indexed one that begins with it is a1-one";
    for args in [
        &["show", "a1-o"][..],
        &["show", "a1-o:1"],
        &["search", "kumquat", "--session", "a1-o"],
        &["sql", "--bind-session", "a1-o", "SELECT :session_id"],
    ] {
        let page = find(args, 2);
        assert!(
            page.contains("selector a1-o names no indexed transcript"),
            "{page}"
        );
        assert!(page.contains(named), "{page}");
        assert!(page.contains("pass the path of the one you mean"), "{page}");
    }
    let page = find(&["show", "b1-one:1", "a1-o:1"], 0);
    assert!(page.contains(named), "{page}");
    // Two begin so, or none does for that agent.
    for start in ["b1", "b1-p", "codex://threads/a1-o"] {
        let page = find(&["show", start], 2);
        assert!(!page.contains("begins with it"), "{page}");
        assert!(page.contains("not a prefix"), "{page}");
    }
}

// Rules: unmatched_selector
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
    fs::remove_file(deleted).unwrap();
    let absent = roots[0].path.join("absent.jsonl");
    let absent = absent.to_str().unwrap();
    let absent_ref = format!("{absent}:1");
    for (selector, args) in [
        // An ID that nothing indexed has.
        ("claude-other", vec!["show", "claude-other"]),
        (
            "claude-other",
            vec![
                "sql",
                "--bind-session",
                "claude-other",
                "SELECT :transcript_id",
            ],
        ),
        (
            "claude-other",
            vec!["search", "sharedneedle", "--session", "claude-other"],
        ),
        (absent, vec!["show", &absent_ref]),
        (deleted, vec!["show", deleted]),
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

// Rules: sql_provenance_labels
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
        .filter(|r| r.get("sessidx").is_none())
        .map(Clone::clone)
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

// Rules: sql_freshness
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
    assert_eq!(rows[0]["max_ts"], "2026-10-02T00:00:00.000Z");
    assert_eq!(rows[1]["stale"], false);
}

// Rules: sql_bind_session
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
    assert_eq!(single[0]["path"], json!(first));
    // A second transcript of the same parent: parts of one session.
    fs::write(&second, fixture).unwrap();
    let rows = sql(&["sql", "--bind-session", link, by_session], 0);
    assert_eq!(rows[1], json!({"path": second, "id": "codex-fixture"}));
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
        assert_eq!(rows[0]["path"], path);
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
    assert_eq!(rows[0], json!({"agent":"claude","role":"user","events":1}));
    assert_eq!(rows[1]["complete"], true);
    // The index holds Chinese spaced, so the raw phrase matches nothing while
    // the result is complete.
    let (rows, exit) = count("'\"权限拒绝\"'");
    assert_eq!(exit, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["complete"], true);
}

/// `search` and `fts_query` read one grammar, and what they refuse says how to
/// write it instead.
// Rules: search_grammar
#[test]
fn search_and_fts_query_read_one_grammar() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let run = |args: &[&str], exit| {
        let out = sessidx(&serial, &store.path, &roots, args)
            .output()
            .unwrap();
        stream(&out, exit)
    };
    for (query, sessions) in [
        ("sharedneedle OR other", 3),
        ("other OR absent sharedneedle OR sharedneedle", 3),
        ("sharedneedle AND other", 0),
        ("sharedneedle => sharedneedle", 3),
        ("\"OR\"", 0),
        ("sharedneedle()", 3),
        ("sharedneedle (other OR absent)", 0),
        ("(absent OR sharedneedle) (sharedneedle OR other)", 3),
        ("(sharedneedle other) OR sharedneedle", 3),
        ("(sharedneedle", 3),
    ] {
        let found = run(&["search", query], i32::from(sessions == 0));
        assert_eq!(found.last().unwrap()["matched_sessions"], sessions);
        let sql = "SELECT count(DISTINCT transcript_id) AS n FROM events WHERE id IN (SELECT rowid FROM fts WHERE fts MATCH fts_query('QUERY'))";
        assert_eq!(
            run(&["sql", &sql.replace("QUERY", query)], 0)[0]["n"],
            sessions,
            "{query}"
        );
    }
    let read = |query: &str| run(&["search", query], 0)[0].clone();
    assert!(read("sharedneedle")["type"] == "session");
    let end = run(&["search", "sharedneedle AND a OR sharedneedle"], 0)
        .pop()
        .unwrap();
    assert_eq!(end["read_as"], "(sharedneedle AND a) OR sharedneedle");
    for (query, parts) in [
        (
            "sharedneedle NOT other",
            ["NOT is not an operator", "quote it as \"NOT\""],
        ),
        (
            "(sharedneedle OR other a",
            [
                "no other half, at (sharedneedle OR other a;",
                "`A (B OR C)`",
            ],
        ),
        (
            "sharedneedle OR other) a",
            ["no other half, at other);", "`A (B OR C)`"],
        ),
        (
            "sharedneedle ( OR other)",
            ["OR needs a term on both sides", "quote it as \"OR\""],
        ),
        (
            "(a OR b) (a OR b) (a OR b) (a OR b) (a OR b) (a OR b) (a OR b)",
            ["more than 64 alternatives", "give fewer in each"],
        ),
        (
            "sharedneedle OR",
            ["OR needs a term on both sides", "quote it as \"OR\""],
        ),
        (
            "OR sharedneedle",
            ["OR needs a term on both sides", "quote it as \"OR\""],
        ),
        (
            "=> --",
            [
                "holds no letter or digit",
                "sessidx grep matches punctuation",
            ],
        ),
        (" ", ["the query is empty", "leave them out"]),
    ] {
        let sql = format!("SELECT fts_query('{query}') AS q");
        for args in [["search", query], ["sql", &sql]] {
            let error = run(&args, 2)[0]["error"].as_str().unwrap().to_owned();
            for part in parts {
                assert!(error.contains(part), "{args:?}: {error}");
            }
        }
    }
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

/// A record names the message that asked for it.
// Rules: asked_message
#[test]
fn a_record_links_to_the_message_that_asked_for_it() {
    let guard = serial();
    let lines = [
        ("user", "原来的要求是保留所有记录。"),
        ("assistant", "The first plan was temporary."),
        ("assistant", "API权限 Keep temporary access"),
        ("assistant", "Checking the implementation."),
        ("user", "改主意了。Revoke it instead."),
        ("user", "Please confirm the change."),
    ];
    let data: String = (lines.iter().enumerate())
        .map(|(i, (role, text))| {
            let message = json!({"role":role,"content":text});
            let record =
                json!({"type":role,"uuid":format!("m{i}"),"sessionId":"plan","message":message});
            format!("{record}\n")
        })
        .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("plan", &data)]);
    let invoke = |args: &[&str], exit| {
        stream(
            &sessidx(&guard, &store.path, &roots, args).output().unwrap(),
            exit,
        )
    };
    for words in ["权限", "api权限", r#""keep temporary""#, "权限 access"] {
        let hits = invoke(&["search", words], 0);
        assert_eq!(hits[0]["hits"][0]["ref"], "plan:3");
    }
    assert_eq!(invoke(&["search", "限权"], 1)[0]["matched_sessions"], 0);
    let read = invoke(&["show", "plan:3"], 0);
    assert_eq!(
        read[0]["asked"],
        json!({"ref": "plan:1", "text": lines[0].1})
    );
    assert_eq!(read[1]["text"], lines[2].1);
    // The user's own message was asked for by none.
    let read = invoke(&["show", "plan:5"], 0);
    assert_eq!(read[0]["asked"], Value::Null);
    let read = invoke(&["show", "plan:3", "--around", "1"], 0);
    let shown: Vec<_> = read[1..4].iter().map(|event| &event["ref"]).collect();
    assert_eq!(shown, ["plan:2", "plan:3", "plan:4"]);
}

/// The error names the flag and the choices, not only the encoding.
#[test]
fn an_agent_name_that_is_not_utf8_is_refused_with_the_names() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = sessidx(&serial, &dir.path().join("index.db"), &[], &["search", "x"])
        .arg("--agent")
        .arg(OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    let error = stream(&out, 2)[0]["error"].as_str().unwrap().to_owned();
    for part in ["'--agent <AGENT>'", "claude, codex, pi"] {
        assert!(error.contains(part), "{error}");
    }
}

// Rules: utc_time
#[test]
fn a_time_without_a_zone_is_in_utc() {
    for (given, meant) in [
        ("2026-10-01", "2026-10-01T00:00:00Z"),
        ("2026-10-01T08:36", "2026-10-01T08:36:00Z"),
        ("2026-10-01T08:36:07", "2026-10-01T08:36:07Z"),
        ("2026-10-01T08:36:07+08:00", "2026-10-01T00:36:07Z"),
    ] {
        let time = sessidx::query::date(given).unwrap();
        assert_eq!(time.to_string(), meant);
    }
}
