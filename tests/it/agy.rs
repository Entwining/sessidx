//! What the Antigravity CLI reader does with records that no store holds, and
//! how it finds conversations; the store its program wrote is read by `stores`.

use crate::common::{show, texts};
use serde_json::{Value, json};
use sessidx::adapters::{AGY, CLAUDE, Transcript};
use sessidx::discovery::{Root, RootKind};
use sessidx::model::{Item, State, name};
use sessidx::query::Role;
use sessidx::redaction::Label;
use sessidx::sources::{self, Status};
use sessidx::store::{Refresh, Store};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

fn transcript(id: &str) -> Transcript {
    let state = State {
        session_id: Label::new(id),
        ..State::default()
    };
    Transcript::new(&AGY, state)
}

fn step(index: i64, kind: &str, fields: Value) -> Value {
    let source = match kind {
        "USER_INPUT" => "USER_EXPLICIT",
        "PLANNER_RESPONSE" | "GENERIC" => "MODEL",
        _ => "SYSTEM",
    };
    let mut record = json!({"step_index": index, "source": source, "type": kind, "status": "DONE"});
    record
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    record
}

fn items(records: &[Value]) -> Vec<Item> {
    let mut transcript = transcript("synthetic");
    records.iter().flat_map(|r| transcript.parse(r).1).collect()
}

fn calls_and_results(records: &[Value]) -> (Vec<[u8; 16]>, Vec<[u8; 16]>) {
    let (mut calls, mut results) = (Vec::new(), Vec::new());
    for item in items(records) {
        match item {
            Item::Call { call, .. } => calls.push(call.unwrap().0),
            Item::Result { call, .. } => results.push(call.unwrap().0),
            _ => {}
        }
    }
    (calls, results)
}

// Rules: agy_rewind_round
#[test]
fn agy_results_find_their_calls_out_of_order_and_after_a_rewind() {
    let run = json!({"name": "run_command", "args": {"CommandLine": "true"}});
    let two = json!({"tool_calls": [run, run]});
    let prompt = json!({"content": "<USER_REQUEST>\nagain\n</USER_REQUEST>"});
    let (calls, results) = calls_and_results(&[
        step(0, "USER_INPUT", prompt.clone()),
        step(1, "PLANNER_RESPONSE", two.clone()),
        step(3, "GENERIC", json!({})),
        step(2, "GENERIC", json!({})),
        // A rewind to the first prompt uses the numbers again.
        step(1, "PLANNER_RESPONSE", two),
        step(2, "GENERIC", json!({})),
        step(3, "GENERIC", json!({})),
    ]);
    assert_eq!(results, [calls[1], calls[0], calls[2], calls[3]]);
    assert_eq!(BTreeSet::from_iter(&calls).len(), 4);
}

// Rules: agy_outcome
#[test]
fn agy_outcomes_and_denials_come_from_the_step_itself() {
    let read: Vec<(Option<bool>, usize)> = items(&[
        step(1, "GENERIC", json!({"status": "CANCELED"})),
        step(
            2,
            "GENERIC",
            json!({"status": "ERROR", "error": "no such file"}),
        ),
        step(3, "GENERIC", json!({"status": "RUNNING"})),
        step(4, "GENERIC", json!({"exit_code": 1})),
    ])
    .into_iter()
    .map(|item| match item {
        Item::Result {
            outcome: Some(outcome),
            denials,
            ..
        } => (outcome.ok, denials.len()),
        _ => panic!("not a result"),
    })
    .collect();
    assert_eq!(
        read,
        [
            (Some(false), 0),
            (Some(false), 0),
            (None, 0),
            (Some(false), 0)
        ]
    );
}

// Rules: agy_denial
#[test]
fn agy_tells_a_hook_and_a_rule_from_a_refusal_by_the_fixed_words() {
    let channels: Vec<Vec<String>> = items(
        &[
            // A hook's reason is free text and may repeat another's words.
            "tool call denied by pre-tool hook: user denied permission to run command",
            "permission check failed for command \"a\": x. Matches user-configured deny rule.",
            "permission check failed for command \"a\": user denied permission to run command",
            // A tool that is no command is refused in other words.
            "permission check failed for read_file \"/a\": user denied permission for read_file(/a)",
            // A tool that failed by itself may print these words.
            "exit 1: command \"a\": user denied permission to run command",
            // Neither half of the rule's words is a denial alone.
            "permission check failed for command \"a\": no terminal",
            "grep: a.txt: Matches user-configured deny rule.",
        ]
        .map(|error| step(1, "GENERIC", json!({"status": "ERROR", "error": error}))),
    )
    .into_iter()
    .map(|item| match item {
        Item::Result { denials, .. } => denials.iter().map(|d| d.source.to_string()).collect(),
        _ => panic!("not a result"),
    })
    .collect();
    assert_eq!(
        channels,
        [
            vec!["hook"],
            vec!["permission_rule"],
            vec!["user_rejected"],
            vec!["user_rejected"],
            vec![],
            vec![],
            vec![]
        ]
    );
}

// Rules: agy_user_request
#[test]
fn agy_takes_the_programs_notice_off_a_cut_prompt_and_marks_it() {
    let words = "long\n<truncated 9 bytes>\n\nNOTE: cut.";
    let whole = format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>");
    for (content, expected, cut) in [
        (format!("<USER_REQUEST>\n{words}"), "long", true),
        // Typed words in a prompt that was not cut stay.
        (whole, words, false),
    ] {
        let [
            Item::Message {
                text, truncated, ..
            },
        ] = &items(&[step(0, "USER_INPUT", json!({"content": content}))])[..]
        else {
            panic!("not one message");
        };
        assert_eq!((&**text, *truncated), (expected, cut));
    }
}

// Rules: agy_request_error
#[test]
fn agy_keeps_a_failed_requests_words_and_takes_only_an_http_status() {
    let error = "API error (attempt 2): dial: connection refused";
    let [
        Item::RequestError {
            http_status: None,
            retry_attempt: Some(2),
            ..
        },
        Item::Message {
            role: Role::System,
            text,
            ..
        },
    ] = &items(&[step(
        1,
        "ERROR_MESSAGE",
        json!({"error": error, "error_code": 2}),
    )])[..]
    else {
        panic!("not a request error and its words");
    };
    assert_eq!(&**text, error);
}

#[test]
fn agy_keeps_an_error_without_a_status_as_a_system_message() {
    let records = [step(
        1,
        "ERROR_MESSAGE",
        json!({"error": "output token limit"}),
    )];
    let [Item::Message { text, .. }] = &items(&records)[..] else {
        panic!("not one message");
    };
    assert_eq!(&**text, "output token limit");
}

#[test]
fn agy_takes_only_a_finished_task_as_the_end_of_a_call() {
    let content = "<SYSTEM_MESSAGE>\n[Message] sender=synthetic/task-1 priority=LOW \
        content=Task id \"synthetic/task-1\" is still running\n</SYSTEM_MESSAGE>";
    let records = [step(2, "SYSTEM_MESSAGE", json!({"content": content}))];
    assert!(matches!(&items(&records)[..], [Item::Message { .. }]));
}

#[test]
fn agy_takes_only_the_opening_message_of_a_conversation_as_its_task() {
    let content = "<SYSTEM_MESSAGE>\n[Message] sender=another-conversation priority=HIGH \
        content=done\n</SYSTEM_MESSAGE>";
    let records = [step(4, "SYSTEM_MESSAGE", json!({"content": content}))];
    let [Item::Message { role, .. }] = &items(&records)[..] else {
        panic!("not one message");
    };
    assert_eq!(name(*role), name(Role::System));
}

/// A conversation as agy keeps it, last written `age` seconds after the epoch.
fn conversation(root: &Path, id: &str, log: bool, age: u64) {
    let written = |path: PathBuf, text: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(age))
            .unwrap();
    };
    written(root.join(format!("conversations/{id}.db")), "");
    if log {
        let prompt = json!({"content": "<USER_REQUEST>\nsynthetic\n</USER_REQUEST>"});
        written(
            root.join(format!(
                "brain/{id}/.system_generated/logs/transcript_full.jsonl"
            )),
            &format!("{}\n", step(0, "USER_INPUT", prompt)),
        );
    }
}

fn refresh(store: &mut Store, root: &Path) -> Refresh {
    let roots = [Root {
        source: RootKind::Agent(&AGY),
        path: root.to_owned(),
    }];
    store.refresh(&roots, false, None).unwrap()
}

fn indexed(store: &Store) -> BTreeSet<String> {
    let mut stmt = (store.db)
        .prepare("SELECT session_id FROM sessions")
        .unwrap();
    let ids = stmt.query_map([], |r| r.get(0)).unwrap();
    ids.map(Result::unwrap).collect()
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

// Rules: agy_conversation
#[test]
fn agy_keeps_what_it_indexed_while_its_conversations_cannot_be_listed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("antigravity-cli");
    conversation(&root, "a", true, 1);
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    refresh(&mut store, &root);
    let kept = indexed(&store);
    assert_eq!(kept, BTreeSet::from(["a".to_owned()]));

    let (list, aside) = (root.join("conversations"), dir.path().join("aside"));
    let unchecked = |store: &mut Store, named: &str| {
        let report = refresh(store, &root);
        assert!(report.stale);
        let [trouble] = &report.sources[..] else {
            panic!("{:?}", report.sources);
        };
        assert_eq!(trouble.status, Status::Unreadable);
        assert!(trouble.reason.contains(named), "{trouble:?}");
        assert_eq!(indexed(store), kept);
    };
    set_mode(&list, 0o000);
    unchecked(&mut store, "conversations");
    set_mode(&list, 0o700);
    // A log that cannot be looked up is not a conversation without one.
    let one = root.join("brain/a");
    set_mode(&one, 0o000);
    unchecked(&mut store, "transcript_full.jsonl");
    set_mode(&one, 0o700);
    // The list is gone and the logs are not, or cannot be looked at.
    fs::rename(&list, &aside).unwrap();
    unchecked(&mut store, "conversations");
    set_mode(&root.join("brain"), 0o000);
    unchecked(&mut store, "brain");
    set_mode(&root.join("brain"), 0o700);
    fs::rename(&aside, &list).unwrap();
    let report = refresh(&mut store, &root);
    assert!(!report.stale && report.sources.is_empty());

    // Deleting a conversation removes its database and leaves its log.
    fs::remove_file(list.join("a.db")).unwrap();
    assert!(!refresh(&mut store, &root).stale);
    assert!(indexed(&store).is_empty());

    // Where nothing was ever written, nothing is missing.
    let (bare, empty) = (dir.path().join("bare"), dir.path().join("empty"));
    fs::create_dir(&bare).unwrap();
    fs::create_dir_all(empty.join("brain")).unwrap();
    for root in [&bare, &empty] {
        let report = refresh(&mut store, root);
        assert!(!report.stale && report.sources.is_empty(), "{root:?}");
    }
}

#[test]
fn agy_reads_a_root_that_is_a_symbolic_link() {
    let dir = tempfile::tempdir().unwrap();
    let (root, link) = (dir.path().join("antigravity-cli"), dir.path().join("link"));
    conversation(&root, "a", true, 1);
    symlink(&root, &link).unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    refresh(&mut store, &link);
    assert_eq!(indexed(&store), BTreeSet::from(["a".to_owned()]));
}

/// The report of a background command names its session, by which the record
/// read again is told from other messages.
// Rules: record_reading
#[test]
fn agy_shows_the_whole_output_of_a_finished_task() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("antigravity-cli");
    conversation(&root, "a", true, 1);
    let output = "line of output\n".repeat(400) + "the tail";
    let report = format!(
        "<SYSTEM_MESSAGE>\n[Message] sender=a/task-2 priority=LOW \
         content=Task id \"a/task-2\" finished with result:\n{output}\n</SYSTEM_MESSAGE>"
    );
    let call = json!({"tool_calls": [{"name": "run_command", "args": {"CommandLine": "true"}}]});
    let log = root.join("brain/a/.system_generated/logs/transcript_full.jsonl");
    let mut log = fs::File::options().append(true).open(log).unwrap();
    for record in [
        step(1, "PLANNER_RESPONSE", call),
        step(3, "SYSTEM_MESSAGE", json!({"content": report})),
    ] {
        writeln!(log, "{record}").unwrap();
    }
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    refresh(&mut store, &root);
    let reading = show(&store.db, "a:3").unwrap();
    assert!(!reading.coverage.incomplete);
    let [text] = &texts(&reading)[..] else {
        panic!("not one text");
    };
    assert!(text.ends_with(&output), "{text}");
}

// Rules: agy_no_log
#[test]
fn agy_says_that_its_newest_conversations_have_no_log() {
    let dir = tempfile::tempdir().unwrap();
    // Each case: the conversations from the oldest, by whether they have a log.
    let cases: [(&[bool], bool); 4] = [
        (&[false; 5], true),
        (&[false; 4], false),
        (&[false, false, false, false, true], false),
        // Only the newest five count.
        (&[true, false, false, false, false, false], true),
    ];
    for (case, (logs, changed)) in cases.into_iter().enumerate() {
        let root = dir.path().join(case.to_string());
        for (age, log) in (1..).zip(logs) {
            // Names run against the times, so that the order is the times'.
            conversation(&root, &format!("{}", 9 - age), *log, age);
        }
        let mut store = Store::open(&dir.path().join(format!("{case}.db"))).unwrap();
        let report = refresh(&mut store, &root);
        assert!(!report.stale, "{case}");
        let named = sources::changed(&store.db, &report.observed, &[]).unwrap();
        assert_eq!(!named.is_empty(), changed, "{case}: {named:?}");
    }
}

/// The database of directories as agy keeps it, with `rows` of conversation ID
/// and `workspace_uris`.
fn summaries(root: &Path, rows: &[(&str, &str)]) {
    let db = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_summaries(conversation_id text, workspace_uris text)",
    )
    .unwrap();
    for row in rows {
        db.execute("INSERT INTO conversation_summaries VALUES(?1,?2)", *row)
            .unwrap();
    }
}

fn grow(root: &Path, id: &str) {
    let log = root.join(format!(
        "brain/{id}/.system_generated/logs/transcript_full.jsonl"
    ));
    let step = step(
        9,
        "PLANNER_RESPONSE",
        json!({"created_at": "2026-12-22T09:00:00Z", "content": "More."}),
    );
    let text = fs::read_to_string(&log).unwrap() + &format!("{step}\n");
    fs::write(log, text).unwrap();
}

fn directories(store: &Store) -> Vec<(String, Option<String>)> {
    let mut stmt = (store.db)
        .prepare("SELECT session_id, cwd FROM sessions ORDER BY session_id")
        .unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    rows.map(Result::unwrap).collect()
}

// Rules: agy_directory
#[test]
fn agy_takes_each_directory_from_its_summary_database() {
    let dir = tempfile::tempdir().unwrap();
    let (root, other) = (dir.path().join("agy"), dir.path().join("other"));
    let secret = concat!("ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    for (at, id) in [
        (&root, "one"),
        (&root, "two"),
        (&root, "three"),
        (&other, "four"),
    ] {
        conversation(at, id, true, 1);
    }
    summaries(
        &root,
        &[
            // Only a `file://` URI is a directory, the first one counts, and
            // the text is redacted like any other.
            (
                "one",
                r#"["vscode-remote://host/a","file:///w/two%20words/caf%C3%A9/100%","file:///later"]"#,
            ),
            ("two", &format!(r#"["file:///w/{secret}"]"#)),
            // Of no conversation here.
            ("four", r#"["file:///w/four"]"#),
        ],
    );
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let both = [root.clone(), other.clone()].map(|path| Root {
        source: RootKind::Agent(&AGY),
        path,
    });
    let report = store.refresh(&both, false, None).unwrap();
    assert!(
        !report.incomplete() && report.sources.is_empty(),
        "{report:?}"
    );
    let read = directories(&store);
    let of = |id: &str| read.iter().find(|(s, _)| s == id).unwrap().1.clone();
    assert_eq!(of("one").as_deref(), Some("/w/two words/caf\u{e9}/100%"));
    let two = of("two").unwrap();
    assert!(two.starts_with("/w/") && !two.contains(secret), "{two}");
    assert_eq!(of("three"), None);
    // A conversation is looked up in the database of its own root.
    assert_eq!(of("four"), None);

    // A log that grows keeps the directory, also without the database.
    let database = root.join("conversation_summaries.db");
    fs::rename(&database, dir.path().join("aside.db")).unwrap();
    grow(&root, "one");
    assert_eq!(refresh(&mut store, &root).records, 1);
    assert_eq!(directories(&store), read);

    // Restoring the database supplies the missing directory.
    fs::rename(dir.path().join("aside.db"), &database).unwrap();
    summaries(&root, &[("three", r#"["file:///w/three"]"#)]);
    refresh(&mut store, &root);
    let third = directories(&store).into_iter().find(|(s, _)| s == "three");
    assert_eq!(third.unwrap().1.as_deref(), Some("/w/three"));
}

// Rules: directory_from_log
#[test]
fn a_log_that_no_longer_states_a_directory_loses_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("claude/session.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    let record = json!({"type": "user", "sessionId": "session", "cwd": "/w",
        "timestamp": "2026-12-22T09:00:00Z", "message": {"role": "user", "content": "hello"}});
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: log.parent().unwrap().to_owned(),
    }];
    let mut read = |record: &Value| {
        fs::write(&log, format!("{record}\n")).unwrap();
        store.refresh(&roots, false, None).unwrap();
        directories(&store)[0].1.clone()
    };
    assert_eq!(read(&record).as_deref(), Some("/w"));
    let mut without = record.clone();
    without.as_object_mut().unwrap().remove("cwd");
    assert_eq!(read(&without), None);
}

// Rules: agy_directory_refused
#[test]
fn agy_leaves_the_directory_unknown_when_its_database_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("agy");
    conversation(&root, "one", true, 1);
    fs::write(
        root.join("conversation_summaries.db"),
        "no database ".repeat(100),
    )
    .unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let report = refresh(&mut store, &root);
    assert!(
        !report.incomplete() && report.sources.is_empty(),
        "{report:?}"
    );
    assert_eq!(directories(&store), [("one".to_owned(), None)]);
}

// Rules: agy_clone_leftover
#[test]
fn agy_sweeps_a_leftover_clone_even_without_a_summary_database() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("agy");
    fs::create_dir(&root).unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let orphan = dir.path().join("index.db.clone-1-0");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.join("copy.db"), "old").unwrap();
    refresh(&mut store, &root);
    assert!(!orphan.exists());
}

// Rules: agy_directory_retry
#[test]
fn agy_finds_a_late_directory_without_copying_unchanged_summaries() {
    use crate::common::{serial, sessidx, stream};
    let lock = serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("agy");
    for id in ["late", "absent"] {
        conversation(&root, id, true, 1);
    }
    summaries(&root, &[]);
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    refresh(&mut store, &root);
    assert!(directories(&store).iter().all(|(_, cwd)| cwd.is_none()));

    summaries(&root, &[("late", r#"["file:///w/late"]"#)]);
    let roots = [Root {
        source: RootKind::Agent(&AGY),
        path: root,
    }];
    let search = || {
        let args = ["search", "synthetic", "--cwd", "/w/late"];
        let rows = stream(
            &sessidx(&lock, &store.path, &roots, &args).output().unwrap(),
            0,
        );
        assert_eq!(rows[0]["session_id"], "late", "{rows:?}");
        assert_eq!(rows.last().unwrap()["complete"], true);
    };
    search();
    // A clone creates a directory beside the open index, even though it
    // removes it before the query reads any rows.
    let modified = || fs::metadata(dir.path()).unwrap().modified().unwrap();
    let before = modified();
    search();
    assert_eq!(modified(), before);
}
