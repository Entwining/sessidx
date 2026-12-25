//! What an answer says of its sources: the `source_` rows of docs/formats.md.

use crate::common::{serial, sessidx, stream};
use serde_json::{Value, json};
use sessidx::{
    adapters::{ADAPTERS, names},
    sources::{USED_BEFORE, WINDOW},
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const RECORD: &str = include_str!("../fixtures/codex.jsonl");

/// A home whose default roots are those a test creates.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, below: &str) -> String {
        self.dir.path().join(below).display().to_string()
    }

    fn write(&self, file: &str, content: &str) {
        let path = self.dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn run(&self, args: &[&str], exit: i32) -> Vec<Value> {
        let serial = serial();
        let db = self.dir.path().join("index.db");
        stream(&sessidx(&serial, &db, &[], args).output().unwrap(), exit)
    }

    /// The `end` record of a command that may or may not return data.
    fn end(&self, args: &[&str]) -> Value {
        let serial = serial();
        let db = self.dir.path().join("index.db");
        let out = sessidx(&serial, &db, &[], args).output().unwrap();
        let code = out.status.code().unwrap();
        stream(&out, code).pop().unwrap()
    }
}

/// The (source, status) of each source an `end` record names.
fn named(end: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    end["refresh"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| (text(&s["source"]), text(&s["status"])))
        .collect()
}

fn one(source: &str, status: &str) -> Vec<(String, String)> {
    vec![(source.to_owned(), status.to_owned())]
}

#[track_caller]
fn assert_status(end: &Value, complete: bool) {
    assert_eq!(
        (&end["complete"], &end["stale"]),
        (&json!(complete), &json!(!complete)),
        "{end}"
    );
}

const CLAUDE_LOG: &str = ".claude/projects/p/session.jsonl";
const CODEX_LOG: &str = ".codex/sessions/2026/10/01/rollout.jsonl";
const PI_LOG: &str = ".pi/agent/sessions/p/pi.jsonl";

#[test]
fn a_home_that_uses_some_agents_names_no_source() {
    let home = Home::new();
    let logs = [
        (CLAUDE_LOG, include_str!("../fixtures/claude.jsonl")),
        (CODEX_LOG, RECORD),
        (PI_LOG, include_str!("../fixtures/pi.jsonl")),
    ];
    for (log, content) in logs {
        home.write(log, content);
        for args in [
            &["index"][..],
            &["search", "needle"],
            &["grep", "needle", "--since", "2000-01-01"],
            &["count", "commands"],
            &["sql", "SELECT count(*) FROM events"],
            &["doctor"],
        ] {
            let end = home.end(args);
            assert!(end["refresh"].get("sources").is_none(), "{args:?}: {end}");
            assert_eq!(end["stale"], false, "{args:?}: {end}");
        }
    }
}

// Rules: source_given
#[test]
fn a_path_given_with_root_that_is_not_there_is_missing() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    for (source, args) in [
        ("claude", "claude=/nowhere/projects"),
        ("shell", "shell=/nowhere/commands.tsv"),
    ] {
        let end = home.end(&["--root", args, "sql", "SELECT 1"]);
        assert_status(&end, false);
        assert_eq!(named(&end), one(source, "missing"));
        let reason = end["refresh"]["sources"][0]["reason"].as_str().unwrap();
        assert!(
            reason.contains("correct the path or leave that --root out"),
            "{reason}"
        );
    }
}

#[test]
fn a_root_that_held_sessions_and_is_gone_is_missing() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    home.run(&["index"], 0);
    fs::rename(home.path(".codex/sessions"), home.path("moved")).unwrap();
    let end = home.end(&["sql", "SELECT path FROM sessions"]);
    assert_status(&end, false);
    assert_eq!(named(&end), one("codex", "missing"));
    assert_eq!(
        end["refresh"]["sources"][0]["path"],
        home.path(".codex/sessions")
    );
}

// Rules: source_agent_absent
#[test]
fn an_agent_asked_for_that_has_no_history_here_is_missing() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    let end = home.end(&["search", "needle", "--agent", "pi"]);
    assert_status(&end, false);
    assert_eq!(named(&end), one("pi", "missing"));
    let end = home.end(&["count", "commands", "--agent", "pi", "--agent", "codex"]);
    assert_status(&end, false);
    assert_eq!(named(&end), one("pi", "missing"));
}

#[test]
fn an_unused_archive_of_an_agent_asked_for_is_no_trouble() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    for args in [
        &["search", "needle", "--agent", "codex"][..],
        &["count", "commands", "--agent", "codex"],
    ] {
        let end = home.end(args);
        assert_eq!(named(&end), [], "{end}");
        assert_eq!(end["stale"], false);
    }
}

// Rules: source_agent_scope
#[test]
fn only_the_sources_of_the_agents_asked_for_leave_an_answer_incomplete() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    home.write(PI_LOG, include_str!("../fixtures/pi.jsonl"));
    home.run(&["index"], 0);
    fs::rename(home.path(".pi"), home.path("moved")).unwrap();
    let end = home.end(&["count", "commands", "--agent", "codex"]);
    assert_status(&end, true);
    assert_eq!(named(&end), []);
    for args in [
        &["count", "commands", "--agent", "pi"][..],
        &["count", "commands"],
        &["sql", "SELECT 1"],
    ] {
        assert_status(&home.end(args), false);
    }
}

// Rules: source_unreadable
#[test]
fn what_cannot_be_read_is_named_and_keeps_its_rows() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    home.write(CLAUDE_LOG, include_str!("../fixtures/claude.jsonl"));
    home.run(&["index"], 0);
    let sessions = "SELECT count(*) AS n FROM sessions";
    let mode = |path: &str, mode| {
        fs::set_permissions(
            Path::new(&home.path(path)),
            fs::Permissions::from_mode(mode),
        )
        .unwrap();
    };
    // A log, a directory below a root, and a root itself.
    for (shut, source, restore) in [
        (CODEX_LOG, "codex", 0o600),
        (".codex/sessions/2026/10", "codex", 0o700),
        (".claude/projects", "claude", 0o700),
    ] {
        mode(shut, 0);
        let records = home.run(&["sql", sessions], 0);
        let full = home.run(&["index"], 2);
        mode(shut, restore);
        assert_eq!(records[0]["n"], 2, "{shut}");
        let end = records.last().unwrap();
        assert_status(end, false);
        assert_eq!(named(end), one(source, "unreadable"), "{shut}: {end}");
        let reason = end["refresh"]["sources"][0]["reason"].as_str().unwrap();
        // What cannot be read is named, and once.
        let culprit = home.path(shut);
        assert!(
            reason.starts_with(&format!("cannot read {culprit}: "))
                && reason.matches(&culprit).count() == 1,
            "{reason}"
        );
        assert!(
            reason.contains("ermission denied") && reason.contains("Make it readable"),
            "{reason}"
        );
        assert_eq!(named(full.last().unwrap()), one(source, "unreadable"));
        assert_status(&home.end(&["sql", sessions]), true);
    }
}

// Rules: source_shell
#[test]
fn the_shell_log_is_named_only_to_a_statement_that_reads_it() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    for args in [
        &["sql", "SELECT count(*) FROM events"][..],
        &["search", "needle"],
        &["count", "commands"],
        &["doctor"],
    ] {
        assert_eq!(named(&home.end(args)), [], "{args:?}");
    }
    for statement in [
        "SELECT count(*) FROM typed_commands",
        "WITH t AS (SELECT command FROM typed_commands) SELECT count(*) FROM t",
        "SELECT (SELECT max(day) FROM typed_commands) AS newest",
    ] {
        let end = home.end(&["sql", statement]);
        assert_eq!(named(&end), one("shell", "missing"), "{statement}");
        assert_status(&end, false);
    }
}

// Rules: source_doctor
#[test]
fn doctor_lists_every_source_well_or_not() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    let records = home.run(&["doctor"], 0);
    let sources: Vec<_> = records[0]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            json!([
                s["source"],
                s["product"],
                s["level"],
                s["status"],
                s["files"],
                s["sessions"],
                s["newest"].is_string(),
                s["not_recorded"],
            ])
        })
        .collect();
    // One entry for each default root of each agent, then the shell log and
    // the archive.
    let held = home.path(".codex/sessions");
    let mut expected = Vec::new();
    for adapter in ADAPTERS {
        for root in adapter.roots {
            let (status, count) = if home.path(root) == held {
                ("ok", 1)
            } else {
                ("not_found", 0)
            };
            expected.push(json!([
                adapter.name,
                adapter.product,
                adapter.level,
                status,
                count,
                count,
                count == 1,
                adapter.not_recorded,
            ]));
        }
    }
    for (source, product) in [("shell", "shell log"), ("archive", "packs of old logs")] {
        expected.push(json!([source, product, null, "not_found", 0, 0, false, []]));
    }
    assert_eq!(sources, expected);
    let ok = records[0]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["status"] == "ok")
        .unwrap();
    assert_eq!(ok["path"], held);
    assert_eq!(named(records.last().unwrap()), []);
}

// Rules: agent_name
#[test]
fn an_agent_sessidx_does_not_read_is_refused_by_name() {
    let home = Home::new();
    for args in [
        &["search", "x", "--agent", "gemini"][..],
        &["memory", "x", "--agent", "gemini"],
    ] {
        let records = home.run(args, 2);
        let error = records[0]["error"].as_str().unwrap();
        let read = format!("Sessidx does not read gemini. It reads {}.", names());
        assert!(error.contains(&read), "{error}");
    }
}

#[test]
fn help_names_every_product_sessidx_reads() {
    let serial = serial();
    let home = Home::new();
    let db = home.dir.path().join("index.db");
    let out = sessidx(&serial, &db, &[], &["--help"]).output().unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    for adapter in ADAPTERS {
        assert!(help.contains(adapter.product), "{help}");
    }
}

#[test]
fn several_unreadable_files_under_a_root_make_one_entry_with_their_number() {
    let home = Home::new();
    let logs = [".codex/sessions/b.jsonl", ".codex/sessions/a.jsonl"];
    for log in logs {
        home.write(log, RECORD);
        fs::set_permissions(home.path(log), fs::Permissions::from_mode(0o0)).unwrap();
    }
    let end = home.end(&["sql", "SELECT 1"]);
    assert_eq!(named(&end), one("codex", "unreadable"), "{end}");
    let reason = end["refresh"]["sources"][0]["reason"].as_str().unwrap();
    let expected = format!(
        "2 files under {}, the first {}",
        home.path(".codex/sessions"),
        home.path(logs[1])
    );
    assert!(reason.contains(&expected), "{reason}");
}

/// What a synthetic Claude Code session holds; a form that changed drops one.
#[derive(Clone, Copy, PartialEq)]
enum Lacks {
    Nothing,
    UserText,
    Reply,
    Results,
    Usage,
    /// Its only request failed, so it has no reply, call or usage.
    Answer,
}

/// Writes a session of `records` lines, begun on `day` of September 2026.
fn session(home: &Home, name: &str, day: u32, lacks: Lacks, records: usize) {
    let at = format!("2026-09-{day:02}T00:00:00Z");
    let record = |kind: &str, message: Value| {
        json!({"type": kind, "uuid": format!("{name}-{kind}-{}", message), "sessionId": name,
               "cwd": "/synthetic", "timestamp": at, "message": message})
        .to_string()
    };
    let mut lines = Vec::new();
    if lacks != Lacks::UserText {
        lines.push(record("user", json!({"role": "user", "content": "hello"})));
    }
    if lacks == Lacks::Answer {
        lines.push(
            json!({"type": "system", "subtype": "api_error", "uuid": format!("{name}-failed"),
                   "sessionId": name, "cwd": "/synthetic", "timestamp": at,
                   "error": {"status": 429}, "retryAttempt": 1})
            .to_string(),
        );
    }
    if !matches!(lacks, Lacks::Reply | Lacks::Answer) {
        let mut reply = json!({"role": "assistant", "id": format!("m-{name}"), "model": "claude-sonnet",
            "content": [{"type": "tool_use", "id": format!("call-{name}"), "name": "Bash",
                         "input": {"command": "true"}}]});
        if lacks != Lacks::Usage {
            reply["usage"] = json!({"input_tokens": 1, "output_tokens": 1});
        }
        lines.push(record("assistant", reply));
    }
    if !matches!(lacks, Lacks::Results | Lacks::Answer) {
        lines.push(record(
            "user",
            json!({"role": "user", "content": [{"type": "tool_result",
                "tool_use_id": format!("call-{name}"), "content": "done"}]}),
        ));
    }
    while lines.len() < records {
        lines.push(json!({"type": "padding"}).to_string());
    }
    home.write(
        &format!(".claude/projects/p/{name}.jsonl"),
        &(lines.join("\n") + "\n"),
    );
}

/// The entry an answer has for a changed form, after indexing.
fn changed(home: &Home) -> Option<String> {
    let end = home.end(&["sql", "SELECT 1"]);
    // Rows are current: only completeness is lost.
    assert_eq!(end["stale"], false, "{end}");
    let entry = end["refresh"]["sources"].get(0);
    assert_eq!(end["complete"], entry.is_none(), "{end}");
    entry.map(|entry| {
        assert_eq!(
            (&entry["source"], &entry["status"]),
            (&"claude".into(), &"changed".into())
        );
        entry["reason"].as_str().unwrap().to_owned()
    })
}

// Rules: source_changed
#[test]
fn five_newest_sessions_that_lack_what_an_agent_leaves_are_a_changed_form() {
    for (lacks, sign) in [
        (Lacks::UserText, "no message from a user"),
        (Lacks::Reply, "no reply and no call"),
        (Lacks::Results, "calls and never a result"),
        (Lacks::Usage, "no token usage"),
    ] {
        let home = Home::new();
        // Usage is missed only by an agent that stated it before.
        session(&home, "old", 1, Lacks::Nothing, 10);
        for n in 0..4 {
            session(&home, &format!("new{n}"), 10 + n, lacks, 10);
        }
        assert_eq!(changed(&home), None, "{sign}: four sessions");
        session(&home, "short", 20, lacks, 9);
        assert_eq!(changed(&home), None, "{sign}: nine records");
        session(&home, "fifth", 14, lacks, 10);
        let reason = changed(&home).unwrap();
        assert!(
            reason.starts_with("the newest five sessions of Claude Code have")
                && reason.contains(sign)
                && reason.contains("may write a form")
                && reason.contains("Look for a newer Sessidx"),
            "{reason}"
        );
        session(&home, "fine", 25, Lacks::Nothing, 10);
        assert_eq!(changed(&home), None, "{sign}: the newest is fine");
    }
}

#[test]
fn a_failed_request_stands_for_a_reply_and_its_usage() {
    let home = Home::new();
    session(&home, "old", 1, Lacks::Nothing, 10);
    for n in 0..5 {
        session(&home, &format!("s{n}"), 10 + n, Lacks::Answer, 10);
    }
    assert_eq!(changed(&home), None);
}

#[test]
fn an_old_log_indexed_late_is_not_among_the_newest() {
    let home = Home::new();
    for n in 0..5 {
        session(&home, &format!("new{n}"), 10 + n, Lacks::Nothing, 10);
    }
    home.run(&["index"], 0);
    for n in 0..5 {
        session(&home, &format!("old{n}"), 1 + n, Lacks::Results, 10);
    }
    assert_eq!(changed(&home), None);
}

#[test]
fn an_agent_that_never_stated_usage_is_not_missing_it() {
    let home = Home::new();
    for n in 0..6 {
        session(&home, &format!("s{n}"), 1 + n, Lacks::Usage, 10);
    }
    assert_eq!(changed(&home), None);
}

#[test]
fn a_changed_form_is_named_by_index_and_doctor() {
    let home = Home::new();
    for n in 0..5 {
        session(&home, &format!("s{n}"), 1 + n, Lacks::Results, 10);
    }
    let index = home.run(&["index"], 0);
    assert_eq!(index.last().unwrap()["complete"], false);
    assert_eq!(named(index.last().unwrap()), one("claude", "changed"));
    let doctor = &home.run(&["doctor"], 0)[0]["sources"];
    let claude = &doctor[0];
    assert_eq!(claude["status"], "changed", "{doctor}");
    assert!(
        claude["reason"]
            .as_str()
            .unwrap()
            .contains("Look for a newer Sessidx")
    );
}

// Rules: source_root_left_out
#[test]
fn an_agent_that_the_roots_given_leave_out_is_refused_before_anything_is_read() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    let root = format!("codex={}", home.path(".codex/sessions"));
    let records = home.run(
        &[
            "--root", &root, "search", "x", "--agent", "codex", "--agent", "pi",
        ],
        2,
    );
    assert_eq!(
        records[0]["error"],
        "--agent pi, but no --root given is for pi; add --root pi=DIR"
    );
    assert!(!home.dir.path().join("index.db").exists());
}

#[test]
fn the_look_for_a_changed_form_reads_an_agents_newest_sessions_by_index() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    home.run(&["index"], 0);
    let db = rusqlite::Connection::open(home.dir.path().join("index.db")).unwrap();
    for query in [WINDOW, USED_BEFORE] {
        let plan: Vec<String> = db
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .unwrap()
            .query_map(
                rusqlite::params_from_iter(["x"; 2].iter().take(query.matches('?').count())),
                |r| r.get(3),
            )
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("SEARCH t USING") && step.contains("transcripts_agent")),
            "{plan:?}"
        );
        assert!(
            plan.iter().all(|step| !step.starts_with("SCAN t")),
            "{plan:?}"
        );
    }
}

#[test]
fn a_task_from_another_agent_counts_as_a_message() {
    let home = Home::new();
    let record = |kind: &str, payload: Value| {
        json!({"type": kind, "timestamp": "2026-09-01T00:00:00Z", "payload": payload}).to_string()
    };
    for n in 0..5 {
        let mut lines = vec![
            record(
                "session_meta",
                json!({"id": format!("sub-{n}"), "cwd": "/synthetic"}),
            ),
            record(
                "response_item",
                json!({"type": "agent_message", "id": format!("task-{n}"), "role": "assistant",
                    "content": [{"type": "input_text", "text": "A task."}]}),
            ),
            record(
                "response_item",
                json!({"type": "message", "id": format!("reply-{n}"), "role": "assistant",
                    "content": [{"type": "output_text", "text": "Done."}]}),
            ),
        ];
        lines.resize(10, json!({"type": "padding"}).to_string());
        home.write(
            &format!(".codex/sessions/2026/09/01/rollout-{n}.jsonl"),
            &(lines.join("\n") + "\n"),
        );
    }
    let end = home.end(&[
        "sql",
        "SELECT count(*) FROM events WHERE kind='communication'",
    ]);
    assert_eq!(named(&end), [], "{end}");
}

#[test]
fn a_changed_form_has_one_entry_beside_the_other_troubles_of_its_agent() {
    let home = Home::new();
    for n in 0..5 {
        session(&home, &format!("s{n}"), 1 + n, Lacks::Results, 10);
    }
    fs::create_dir_all(home.path(".codex/sessions")).unwrap();
    home.run(&["index"], 0);
    // Both of Codex's directories are there, and its sessions changed.
    for n in 0..5 {
        let record = |kind: &str, payload: Value| {
            json!({"type": kind, "timestamp": "2026-09-01T00:00:00Z", "payload": payload})
                .to_string()
        };
        let mut lines = vec![
            record(
                "session_meta",
                json!({"id": format!("c{n}"), "cwd": "/synthetic"}),
            ),
            record(
                "response_item",
                json!({"type": "message", "id": format!("u{n}"), "role": "user",
                    "content": [{"type": "input_text", "text": "hello"}]}),
            ),
        ];
        lines.resize(10, json!({"type": "padding"}).to_string());
        home.write(
            &format!(".codex/archived_sessions/rollout-{n}.jsonl"),
            &(lines.join("\n") + "\n"),
        );
    }
    let both = [
        ("claude".to_owned(), "changed".to_owned()),
        ("codex".to_owned(), "changed".to_owned()),
    ];
    let end = home.end(&["sql", "SELECT 1"]);
    assert_eq!(named(&end), both, "{end}");
    let asked = home.end(&["count", "commands", "--agent", "codex"]);
    assert_eq!(named(&asked), one("codex", "changed"), "{asked}");
    // What was not read says more, and a root has one entry.
    let shut = home.path(".claude/projects/p/shut.jsonl");
    fs::write(&shut, "{}\n").unwrap();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o0)).unwrap();
    let end = home.end(&["sql", "SELECT 1"]);
    let claude: Vec<_> = named(&end)
        .into_iter()
        .filter(|(source, _)| source == "claude")
        .collect();
    assert_eq!(claude, one("claude", "unreadable"), "{end}");
}

/// One session of each of the three agents with a log here.
fn three_agents() -> Home {
    let home = Home::new();
    home.write(CLAUDE_LOG, include_str!("../fixtures/claude.jsonl"));
    home.write(CODEX_LOG, RECORD);
    home.write(PI_LOG, include_str!("../fixtures/pi.jsonl"));
    home
}

#[test]
fn an_answer_names_the_agents_that_never_write_what_it_read() {
    let home = three_agents();
    for (args, named) in [
        (vec!["sql", "SELECT count(*) FROM events"], Value::Null),
        (
            vec![
                "sql",
                "SELECT agent,count(*) FROM request_errors GROUP BY 1",
            ],
            json!({"request_errors": ["codex"]}),
        ),
        (
            vec![
                "sql",
                "WITH x AS (SELECT trigger FROM compactions) SELECT max(trigger) FROM x",
            ],
            json!({"compactions.trigger": ["codex", "pi"]}),
        ),
        (
            vec!["sql", "SELECT (SELECT max(exit_code) FROM events)"],
            json!({"events.exit_code": ["claude", "pi"]}),
        ),
        (
            vec![
                "sql",
                "SELECT sum(cache_write_5m_tokens) FROM request_passes",
            ],
            json!({"request_passes.cache_write_5m_tokens": ["codex", "pi"]}),
        ),
        (vec!["count", "failures"], Value::Null),
        (
            vec!["count", "compactions", "--agent", "codex"],
            json!({"compactions.trigger": ["codex"], "compactions.tokens_before": ["codex"],
                   "compactions.tokens_after": ["codex"]}),
        ),
        (
            vec!["count", "compactions", "--session", "pi-fixture"],
            json!({"compactions.trigger": ["pi"], "compactions.tokens_after": ["pi"]}),
        ),
        (
            vec!["count", "compactions", "--agent", "claude"],
            Value::Null,
        ),
    ] {
        let end = home.end(&args);
        assert_eq!(end["not_recorded"], named, "{args:?}: {end}");
    }
}

#[test]
fn an_agent_without_a_session_is_not_named_for_what_it_never_writes() {
    let home = Home::new();
    home.write(PI_LOG, include_str!("../fixtures/pi.jsonl"));
    let end = home.end(&["sql", "SELECT count(*) FROM request_errors"]);
    assert_eq!(end.get("not_recorded"), None, "{end}");
}

#[test]
fn a_statement_on_typed_commands_is_refused_when_the_roots_given_leave_the_shell_log_out() {
    let home = Home::new();
    home.write(CODEX_LOG, RECORD);
    let root = format!("codex={}", home.path(".codex/sessions"));
    let records = home.run(
        &[
            "--root",
            &root,
            "sql",
            "SELECT count(*) FROM typed_commands",
        ],
        2,
    );
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0]["error"],
        "typed_commands is read, but no --root given is for the shell log; add --root shell=PATH"
    );
    let end = home.end(&["--root", &root, "sql", "SELECT count(*) FROM events"]);
    assert_eq!(end["complete"], true, "{end}");
}

#[test]
fn the_look_for_a_changed_form_reads_a_bounded_number_of_sessions() {
    let steps: Vec<i32> = [100, 1000]
        .into_iter()
        .map(|sessions| {
            let home = Home::new();
            for n in 0..sessions {
                session(&home, &format!("s{n}"), 1, Lacks::Reply, 1);
            }
            home.run(&["index"], 0);
            let db = rusqlite::Connection::open(home.dir.path().join("index.db")).unwrap();
            let mut window = db.prepare(WINDOW).unwrap();
            let found: i64 = window.query_row(["claude"], |r| r.get(0)).unwrap();
            assert_eq!(found, 0);
            window.get_status(rusqlite::StatementStatus::VmStep)
        })
        .collect();
    assert_eq!(steps[0], steps[1]);
}
