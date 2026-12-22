//! What the Antigravity CLI reader does with records that no store holds, and
//! how it finds conversations; the store its program wrote is read by `stores`.

use serde_json::{Value, json};
use sessidx::adapters::{AGY, Transcript};
use sessidx::discovery::{Root, RootKind};
use sessidx::model::{Item, State, name};
use sessidx::query::Role;
use sessidx::redaction::Label;
use sessidx::sources::{self, Status};
use sessidx::store::{Refresh, Store};
use std::{
    collections::BTreeSet,
    fs,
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
