//! OpenCode 2 sessions built from the SQL dumps in `tests/fixtures/stores/opencode`,
//! in memory for the reader and in a temporary WAL database for the CLI.

use crate::common::{
    ROOM, conversation_pages, framed, parse_one, serial, sessidx, stream, text, transcript,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use sessidx::adapters::{Database, Find, Item, OPENCODE};
use sessidx::model::Outcome;
use sessidx::normalize::{Digest, output_prefix};
use sessidx::{
    clone,
    discovery::{Root, RootKind},
    query::{self, Filters, Role},
    store::Store,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    time::Duration,
};

const DUMP: &str =
    include_str!("../fixtures/stores/opencode/store/.local/share/opencode/opencode.db.sql");
const DB: &Database = match OPENCODE.find {
    Find::Database(db) => db,
    _ => unreachable!(),
};
const MAIN: &str = "ses_d6306ee2bffeisP70mWGicKTtK";
const FORK: &str = "ses_d6305e674ffeqyL45Qke0D0a7l";

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    db.execute_batch(DUMP).unwrap();
    db
}

/// Each session's header, by its ID.
fn sessions(db: &Connection) -> BTreeMap<String, Value> {
    let mut stmt = db.prepare(DB.sessions).unwrap();
    let rows = stmt.query_map([], |r| {
        let header: String = r.get(2)?;
        Ok((r.get(0)?, serde_json::from_str(&header).unwrap()))
    });
    rows.unwrap().map(Result::unwrap).collect()
}

struct Session {
    /// Each record's number, type, and what the reader made of it.
    records: Vec<(i64, String, Vec<Item>)>,
    /// The numbers of the records that are no JSON.
    unreadable: Vec<i64>,
}

impl Session {
    fn items(&self) -> impl Iterator<Item = &Item> {
        self.records.iter().flat_map(|(_, _, items)| items)
    }

    /// The results recorded for `call`.
    fn results(&self, call: Option<&Digest>) -> Vec<(Outcome, bool)> {
        self.items()
            .filter_map(|item| match item {
                Item::Result {
                    call: of,
                    outcome,
                    denials,
                    ..
                } if of.as_ref() == call => Some((outcome.unwrap(), !denials.is_empty())),
                _ => None,
            })
            .collect()
    }

    /// The results of the call that ran `command`.
    fn results_of(&self, command: &str) -> Vec<(Outcome, bool)> {
        let call = self.items().find_map(|item| match item {
            Item::Call {
                tool, input, call, ..
            } if OPENCODE.command(tool, input).as_deref() == Some(command) => call.as_ref(),
            _ => None,
        });
        assert!(call.is_some(), "no call ran {command}");
        self.results(call)
    }

    /// The IDs that the first copy of a record is told apart by.
    fn ids(&self) -> BTreeSet<(&'static str, [u8; 16])> {
        self.items()
            .map(|item| {
                let (kind, id) = match item {
                    Item::Message { id, .. } => ("message", id),
                    Item::Call { id, .. } => ("call", id),
                    Item::Result { id, .. } => ("result", id),
                    Item::Output { id, .. } => ("output", id),
                    Item::Communication { id, .. } => ("communication", id),
                    Item::Request { id, .. } => ("request", id),
                    Item::RequestError { id, .. } => ("error", id),
                    Item::Compaction { id, .. } => ("compaction", id),
                };
                (kind, id.unwrap().0)
            })
            .collect()
    }
}

fn read(db: &Connection, id: &str) -> Session {
    let mut transcript = transcript(&OPENCODE);
    assert!(transcript.parse(&sessions(db)[id]).1.is_empty());
    let mut records = Vec::new();
    let mut unreadable = Vec::new();
    let mut stmt = db.prepare(DB.records).unwrap();
    let mut rows = stmt.query((id, 0)).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let (seq, text): (i64, String) = (row.get(0).unwrap(), row.get(1).unwrap());
        match (OPENCODE.record)(text.as_bytes()) {
            Ok(record) => {
                let (_, items) = transcript.parse(&record);
                let kind = record["type"].as_str().unwrap().to_owned();
                records.push((seq, kind, items));
            }
            Err(_) => unreadable.push(seq),
        }
    }
    Session {
        records,
        unreadable,
    }
}

// Rules: opencode_outcome, opencode_background
#[test]
fn opencode_outcomes_follow_the_exit_code_and_the_later_record() {
    let db = database();
    let main = read(&db, MAIN);
    let failed = Outcome {
        ok: Some(false),
        source: "exit_code",
        exit_code: Some(3),
    };
    assert_eq!(
        main.results_of("echo missing-jar >&2; exit 3"),
        [(failed, false)]
    );
    // The call says only that the command went to the background; the later
    // `synthetic` record says how it ended.
    let done = Outcome {
        ok: Some(true),
        source: "exit_code",
        exit_code: Some(0),
    };
    assert_eq!(
        main.results_of("sleep 2; echo quince-ready"),
        [(Outcome::default(), false), (done, false)]
    );
    let killed = read(&db, "ses_d63066815ffe1giPJxqv791rMQ");
    assert_eq!(
        killed.results_of("echo timer-on; echo x > cut-started.txt; sleep 45; echo never"),
        [(Outcome::flag(Some(false)), false)]
    );
    // From a run that cannot ask, and from an ACP client.
    for (id, command) in [
        ("ses_d63067f7effezQ8CRUfw6KFFbM", "rm -r obsidian-drawer"),
        ("ses_d6305faf7ffeSesKywN2EmgJK8", "rm -r rambutan-crate"),
    ] {
        assert_eq!(
            read(&db, id).results_of(command),
            [(Outcome::flag(Some(false)), true)],
            "{id}"
        );
    }
    // The subagent's end is the result of the call that started it.
    let parent = read(&db, "ses_d63060cc9ffeK2dHiYib5b2oXy");
    let call = parent.items().find_map(|item| match item {
        Item::Call { call, .. } => call.as_ref(),
        _ => None,
    });
    assert_eq!(
        parent.results(call),
        [
            (Outcome::default(), false),
            (Outcome::flag(Some(true)), false)
        ]
    );
    // Output is redacted on its way into the index.
    let token = main.items().any(|item| match item {
        Item::Result { output, .. } if output.to_string().contains("ghp_") => {
            let (text, _) = output_prefix(output);
            assert!(!text.unwrap().contains("ghp_"));
            true
        }
        _ => false,
    });
    assert!(token);
}

// Rules: opencode_identity
#[test]
fn opencode_forks_name_copied_records_as_their_originals() {
    let db = database();
    let main = read(&db, MAIN).ids();
    let fork = read(&db, FORK).ids();
    assert!(main.is_subset(&fork));
    assert!(fork.len() > main.len());

    db.execute_batch(&format!(
        "INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated,fork_session_id)
           SELECT 'ses_again',project_id,slug,directory,version,time_created+1,time_updated,'{FORK}'
           FROM session_v2 WHERE id='{FORK}';
         INSERT INTO session_message
           SELECT 'again'||id,'ses_again',type,seq,time_created,time_updated,data
           FROM session_message WHERE session_id='{FORK}';
         INSERT INTO session_part
           SELECT 'again'||message_id,'ses_again',ordinal,type,call_id,time_created,time_updated,data
           FROM session_part WHERE session_id='{FORK}';"
    ))
    .unwrap();
    assert_eq!(read(&db, "ses_again").ids(), fork);

    // The IDs do not come from the source, so they stay when it is deleted.
    for table in ["session_message", "session_part", "event_sequence"] {
        let column = if table == "event_sequence" {
            "aggregate_id"
        } else {
            "session_id"
        };
        db.execute(&format!("DELETE FROM {table} WHERE {column}=?1"), [MAIN])
            .unwrap();
    }
    db.execute("DELETE FROM session_v2 WHERE id=?1", [MAIN])
        .unwrap();
    assert_eq!(read(&db, FORK).ids(), fork);

    // Each thing a record says of itself sets it apart, a repeated prompt too.
    let id = |record: &Value| match &parse_one(&OPENCODE, record)[..] {
        [Item::Message { id, .. }, ..] => *id,
        other => panic!("{other:?}"),
    };
    let record = json!({"type":"shell","seq":1,"created":1,
        "data":{"command":"go on","text":"","time":{"completed":2}}});
    for (field, other) in [
        ("/seq", json!(3)),
        ("/created", json!(3)),
        ("/data/time/completed", json!(3)),
        ("/data/command", json!("stop")),
    ] {
        let mut changed = record.clone();
        *changed.pointer_mut(field).unwrap() = other;
        assert_ne!(id(&changed), id(&record), "{field}");
    }
    let prompt = json!({"type":"user","seq":1,"created":1,"data":{"text":"go on"}});
    for (field, other) in [("/type", json!("system")), ("/data/text", json!("stop"))] {
        let mut changed = prompt.clone();
        *changed.pointer_mut(field).unwrap() = other;
        assert_ne!(id(&changed), id(&prompt), "{field}");
    }

    let db = database();
    let mut seen = BTreeSet::new();
    for id in sessions(&db).keys().filter(|id| *id != FORK) {
        for record in read(&db, id).ids() {
            assert!(seen.insert(record), "{id} shares a record");
        }
    }
}

#[test]
fn opencode_damaged_data_is_one_unreadable_record() {
    let db = database();
    let whole = read(&db, MAIN);
    let changed = db
        .execute(
            "UPDATE session_part SET data='{' WHERE ordinal=1 AND message_id=
               (SELECT id FROM session_message WHERE session_id=?1 AND seq=19)",
            [MAIN],
        )
        .unwrap()
        + db.execute(
            "UPDATE session_message SET data='x' WHERE session_id=?1 AND seq=62",
            [MAIN],
        )
        .unwrap();
    assert_eq!(changed, 2);
    let damaged = read(&db, MAIN);
    assert_eq!(damaged.unreadable, [19, 62]);
    let others: Vec<String> = whole
        .records
        .iter()
        .filter(|(seq, _, _)| ![19, 62].contains(seq))
        .map(|record| format!("{record:?}"))
        .collect();
    let read: Vec<String> = damaged
        .records
        .iter()
        .map(|record| format!("{record:?}"))
        .collect();
    assert_eq!(read, others);
}

// Rules: opencode_statements
#[test]
fn opencode_statements_read_by_index_and_list_many_sessions_quickly() {
    let mut db = database();
    let plan = |sql: &str, params: &[i64]| -> Vec<String> {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| r.get(3));
        rows.unwrap().map(Result::unwrap).collect()
    };
    let records = plan(DB.records, &[0, 0]).join("\n");
    assert!(
        records.contains("USING INDEX session_message_session_seq_idx (session_id=? AND seq>?)"),
        "{records}"
    );
    assert!(
        records.contains("USING INDEX sqlite_autoindex_session_part_1 (message_id=?)"),
        "{records}"
    );
    let listed = plan(DB.sessions, &[]).join("\n");
    assert!(
        listed.contains("USING INDEX sqlite_autoindex_event_sequence_1 (aggregate_id=?)"),
        "{listed}"
    );

    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2000)
         INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
           SELECT 'ses_made'||i,'p','s','/Users/dev/demo','2.6.4',i,i FROM n;
         INSERT INTO event_sequence (aggregate_id,seq)
           SELECT id,1 FROM session_v2 WHERE id LIKE 'ses_made%';",
    )
    .unwrap();
    // A scan per session would visit four million rows.
    db.progress_handler(1_000_000, Some(|| true)).unwrap();
    assert_eq!(sessions(&db).len(), 2010);
}

/// The records no session of the store holds, shaped as OpenCode's source
/// writes them.
// Rules: opencode_stopped, opencode_background_state, opencode_denial, opencode_interrupted
// Rules: opencode_request_error, opencode_user_shell
#[test]
fn opencode_records_the_store_does_not_hold() {
    let items = |record: Value| parse_one(&OPENCODE, &record);
    for kind in [
        "idle",
        "agent-switched",
        "model-switched",
        "location-switched",
    ] {
        let record = json!({"type":kind,"seq":1,"created":1,"data":{"text":"x"}});
        assert!(items(record).is_empty(), "{kind}");
    }
    assert!(items(json!({"type":"assistant","parts":[{"type":"text","text":""}]})).is_empty());
    let system = items(json!({"type":"system","seq":1,"created":1,"data":{"text":"Tools."}}));
    assert!(matches!(
        system[..],
        [Item::Message {
            role: Role::System,
            ..
        }]
    ));
    let skill = items(json!({"type":"skill","seq":1,"created":1,"data":{"text":"Use it."}}));
    assert!(matches!(
        skill[..],
        [Item::Message {
            synthetic: true,
            role: Role::User,
            ..
        }]
    ));
    let shell = items(json!({"type":"shell","seq":1,"created":1,
        "data":{"command":"echo fig","status":"exited","exit":0,"output":{"output":"fig\n"}}}));
    assert!(matches!(
        shell[..],
        [
            Item::Message {
                synthetic: false,
                role: Role::User,
                ..
            },
            Item::Output { .. }
        ]
    ));
    // The end of a background command that no call of this session started.
    let unpaired = items(json!({"type":"synthetic","seq":1,"created":1,
        "data":{"text":"done","metadata":{"source":"shell","shellID":"sh_1","exit":0}}}));
    assert!(matches!(unpaired[..], [Item::Message { .. }]));

    // A compaction's tokens are a sum over its calls and give no request. A
    // failed one is a failed request where the provider refused it.
    let compaction =
        |data: Value| items(json!({"type":"compaction","seq":1,"created":1,"data":data}));
    let tokens = json!({"input":1,"output":2,"reasoning":0,"cache":{"read":0,"write":0}});
    assert!(matches!(
        compaction(json!({"status":"completed","reason":"auto","tokens":tokens}))[..],
        [Item::Compaction {
            trigger: sessidx::model::Trigger::Auto,
            request: None,
            ..
        }]
    ));
    assert!(matches!(
        &compaction(json!({"status":"failed","tokens":tokens,
            "error":{"type":"compaction.failed","message":"invented summary"}}))[..],
        [Item::Message {
            role: Role::System,
            synthetic: false,
            text,
            ..
        }] if &**text == "invented summary"
    ));

    // Which errors of a failed compaction or reply are failed requests.
    let errors = |kind: &str, status: Option<i64>| {
        compaction(json!({"status":"failed",
            "error":{"type":kind,"status":status,"message":"invented failure"}}))
        .iter()
        .filter_map(|item| match item {
            Item::RequestError { http_status, .. } => Some(*http_status),
            _ => None,
        })
        .collect::<Vec<_>>()
    };
    assert_eq!(errors("provider.invalid-request", Some(400)), [Some(400)]);
    assert_eq!(errors("provider.transport", None), [None]);
    assert_eq!(errors("provider.auth", Some(401)), [Some(401)]);
    assert!(errors("provider.auth", None).is_empty());
    assert!(errors("provider.no-route", None).is_empty());
    assert!(errors("provider.unsupported-operation", None).is_empty());
    assert!(errors("unknown", Some(500)).is_empty());

    let ended = |metadata: Value| {
        let items = items(
            json!({"type":"assistant","seq":1,"created":1,"data":{"content":[
            {"type":"tool","id":"c","name":"shell",
             "state":{"status":"completed","input":{"command":"kill $$"},"metadata":metadata}}]}}),
        );
        match &items[..] {
            [
                Item::Call { .. },
                Item::Result {
                    outcome: Some(outcome),
                    ..
                },
            ] => (outcome.ok, outcome.exit_code),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(ended(json!({})), (Some(true), None));
    assert_eq!(ended(json!({"signal":"SIGKILL"})), (Some(false), None));
    assert_eq!(ended(json!({"killed":true})), (Some(false), None));
    assert_eq!(ended(json!({"timeout":true})), (Some(false), None));
    assert_eq!(
        ended(json!({"timeout":true,"exit":0})),
        (Some(false), Some(0))
    );

    // A call that the provider ran, ended by an interruption and not a person.
    let hosted = items(
        json!({"type":"assistant","seq":1,"created":1,"data":{"content":[
        {"type":"tool","id":"c","name":"search","executed":true,
         "state":{"status":"error","input":{},"error":{"type":"aborted","message":"Step interrupted"}}}]}}),
    );
    let [
        Item::Call { server: true, .. },
        Item::Result {
            outcome: None,
            denials,
            ..
        },
    ] = &hosted[..]
    else {
        panic!("{hosted:?}")
    };
    assert!(denials.is_empty());

    // A rule's refusal, a declined prompt's, and a person's or a client's.
    let channels = |kind: &str, message: &str| {
        let items = items(
            json!({"type":"assistant","seq":1,"created":1,"data":{"content":[
            {"type":"tool","id":"c","name":"shell",
             "state":{"status":"error","input":{},"error":{"type":kind,"message":message}}}]}}),
        );
        match &items[..] {
            [Item::Call { .. }, Item::Result { denials, .. }] => {
                denials.iter().map(|d| d.source).collect::<Vec<_>>()
            }
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        channels("permission.rejected", "Permission denied: bash"),
        ["permission_rule"]
    );
    for message in [
        "Blocked by configuration policy",
        "Blocked by Acme's policy",
        "Blocked by your organization's policy",
    ] {
        assert_eq!(
            channels("permission.rejected", message),
            ["permission_rule"],
            "{message}"
        );
    }
    for message in [
        "Use the other tool.",
        "Blocked by the reviewer",
        "Read the policy",
    ] {
        assert_eq!(
            channels("permission.rejected", message),
            ["user_rejected"],
            "{message}"
        );
    }
    assert_eq!(
        channels("aborted", "The user declined this tool call"),
        ["user_rejected"]
    );

    // The results that the reports of a child or shell give, after as many
    // calls went to the background.
    let reports = |calls: usize, metadata: &[Value]| -> Vec<Vec<(Option<bool>, Option<i64>)>> {
        let mut reader = transcript(&OPENCODE);
        for seq in 0..calls {
            reader.parse(
                &json!({"type":"assistant","seq":seq,"created":seq,"data":{"content":[
                {"type":"tool","id":"c","name":"shell",
                 "state":{"status":"completed","metadata":{"status":"running","shellID":"sh_1"}}}]}}),
            );
        }
        let report = |metadata: &Value| {
            let (_, items) = reader.parse(&json!({"type":"synthetic","seq":9,"created":9,
                "data":{"text":"done","metadata":metadata}}));
            assert!(matches!(items[0], Item::Message { .. }));
            items[1..]
                .iter()
                .map(|item| match item {
                    Item::Result {
                        outcome: Some(outcome),
                        ..
                    } => (outcome.ok, outcome.exit_code),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        metadata.iter().map(report).collect()
    };
    let end = |state: &str| json!({"source":"shell","shellID":"sh_1","state":state});
    for state in ["cancelled", "error"] {
        assert_eq!(reports(1, &[end(state)]), [[(Some(false), None)]]);
    }
    assert_eq!(
        reports(1, &[end("completed"), end("completed")]),
        [vec![(Some(true), None)], vec![]]
    );
    // Which of two open calls a report answers, no record says.
    assert_eq!(
        reports(2, &[end("completed"), end("completed")]),
        [vec![], vec![]]
    );
    let mut child = transcript(&OPENCODE);
    child.parse(&json!({"type":"assistant","seq":2,"created":1,"parts":[
        {"type":"tool","name":"task","id":"delegate",
         "state":{"status":"completed","metadata":{"status":"running","sessionID":"child"}}}
    ]}));
    let (_, returned) = child.parse(&json!({"type":"synthetic","seq":3,"created":2,
        "data":{"text":"done","metadata":{"source":"subagent","childID":"child","state":"completed"}}}));
    assert!(matches!(
        returned[..],
        [
            Item::Message { .. },
            Item::Result {
                outcome: Some(Outcome { ok: Some(true), .. }),
                ..
            }
        ]
    ));
    let timed_out =
        json!({"source":"shell","shellID":"sh_1","state":"completed","exit":0,"timeout":true});
    assert_eq!(reports(1, &[timed_out]), [[(Some(false), Some(0))]]);
}

fn home(sql: &str) -> (tempfile::TempDir, Connection, Store, [Root; 1]) {
    let dir = tempfile::tempdir().unwrap();
    let root = Root {
        source: RootKind::Agent(&OPENCODE),
        path: dir.path().join("history"),
    };
    fs::create_dir(&root.path).unwrap();
    let db = Connection::open(root.path.join(DB.file)).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=OFF")
        .unwrap();
    db.execute_batch(sql).unwrap();
    let store = Store::open(&dir.path().join("index.db")).unwrap();
    (dir, db, store, [root])
}

/// The report of a background command answers a call that earlier records hold,
/// so the record alone does not give its whole output.
// Rules: record_reading
#[test]
fn an_output_that_its_record_alone_does_not_give_stays_marked_as_cut() {
    let lock = serial();
    let long = "quince ".repeat(500);
    let dump = DUMP.replace("quince-ready\\n\\n</", &format!("{long}\\n</"));
    let (_dir, _db, store, roots) = home(&dump);
    let (named, range) = (format!("{MAIN}:82"), format!("{MAIN}:82-83"));
    for args in [&["show", &named][..], &["show", &range, "--full"]] {
        let (page, _) = text(&lock, &store.path, &roots, args);
        let (status, _) = framed(&page);
        let cause = "INCOMPLETE: 1 record could not be read whole from the log, the first because: only earlier records say that it holds an output, so the beginning of that is here; show its reference with --raw for all of it";
        assert!(status.ends_with(cause), "{status}");
        assert!(page.contains(" · the first 2,"), "{page}");
        // The message beside it holds all of it.
        assert!(page.matches("quince ").count() > 500, "{page}");
    }
}

/// A reply is one record, which can go on after its calls.
// Rules: display_page
#[test]
fn a_page_does_not_end_inside_a_reply() {
    let (_dir, db, mut store, roots) = home(DUMP);
    let session = "ses_d630726dfffeSXTqZ1byimIgZ9";
    let added = db.execute(
        "UPDATE session_message SET data=json_insert(data,'$.content[#]',json('{\"type\":\"text\",\"text\":\"After the calls.\"}')) WHERE session_id=? AND seq=1",
        [session],
    );
    assert_eq!(added.unwrap(), 1);
    store.refresh(&roots, false, None).unwrap();
    let (_, parts) = conversation_pages(&store, session);
    let reply = parts.iter().filter(|part| part.starts_with(":1 "));
    assert_eq!(reply.count(), 3, "{parts:?}");
}

// Rules: show_views
#[test]
fn opencode_numbers_start_where_its_records_do() {
    let lock = serial();
    let (_dir, _db, store, roots) = home(DUMP);
    for (session, first) in [(MAIN, 4), ("ses_d630726dfffeSXTqZ1byimIgZ9", 0)] {
        let (page, _) = text(&lock, &store.path, &roots, &["show", session]);
        let (status, _) = framed(&page);
        let lines = format!(", lines {first} to ");
        assert!(status.contains(&lines), "{status}");
    }
}

// Rules: grep_records_left
#[test]
fn opencode_records_left_count_the_one_at_line_zero() {
    let (_dir, _db, mut store, roots) = home(DUMP);
    store.refresh(&roots, false, None).unwrap();
    let id = "ses_d630726dfffeSXTqZ1byimIgZ9";
    let held = scalar(
        &store,
        &format!(
            "SELECT count(*) FROM records WHERE transcript_id=(SELECT id FROM transcripts WHERE session_id='{id}')"
        ),
    );
    let filters = Filters {
        session: Some(id.into()),
        ..Filters::default()
    };
    let (_, coverage) =
        query::scan(&mut store.db, "x", &filters, 1, None, ROOM, Duration::ZERO).unwrap();
    assert_eq!(coverage.records_left, usize::try_from(held).ok());
}

// Rules: grep_progress
#[test]
fn opencode_records_are_not_read_once_the_time_is_over() {
    let (dir, _db, mut store, [opencode]) = home(DUMP);
    let logs = dir.path().join("claude");
    fs::create_dir(&logs).unwrap();
    let log = |n| {
        json!({"type":"user","uuid":format!("u{n}"),"sessionId":"claude","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"x"}}).to_string() + "\n"
    };
    // With the end of their log, as many as are read before the threads start.
    fs::write(
        logs.join("claude.jsonl"),
        (0..63).map(log).collect::<String>(),
    )
    .unwrap();
    let claude = Root {
        source: RootKind::Agent(&sessidx::adapters::CLAUDE),
        path: logs,
    };
    let roots = [claude, opencode];
    for roots in [&roots[..1], &roots] {
        store.refresh(roots, false, None).unwrap();
    }
    let count = "SELECT count(*) FROM records";
    let all = usize::try_from(scalar(&store, count)).unwrap();

    // The index takes the page's time to name the first record of OpenCode 2.
    let budget = Duration::from_secs(1);
    let slept = std::sync::atomic::AtomicBool::new(false);
    let slow = move |ctx: &mut rusqlite::functions::Context<'_>| {
        if ctx.get::<i64>(0)? > 1 && !slept.swap(true, std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(budget);
        }
        ctx.get::<Vec<u8>>(1)
    };
    let flags = rusqlite::functions::FunctionFlags::SQLITE_UTF8;
    (store.db)
        .create_scalar_function("slow", 2, flags, slow)
        .unwrap();
    store
        .db
        .execute_batch("CREATE TEMP VIEW records AS SELECT transcript_id,line_no,ts_ms,byte_off,byte_len,slow(transcript_id,digest) AS digest FROM main.records")
        .unwrap();
    let mut page = |from: Option<&query::Continuation>, budget| {
        let filters = Filters::default();
        query::scan(&mut store.db, "nothing", &filters, 1, from, ROOM, budget)
            .unwrap()
            .1
    };
    // Whoever opens the database first removes what a killed reader left.
    let left = dir.path().join("index.db.clone-1-1");
    fs::create_dir(&left).unwrap();
    fs::write(left.join("copy.db"), "").unwrap();
    let first = page(None, budget);
    assert!(first.out_of_time && left.exists(), "{first:?}");
    let rest = page(first.continuation.as_ref(), Duration::from_secs(60));
    assert_eq!((rest.incomplete, rest.unavailable_ranges), (false, 0));
    assert_eq!(first.records + rest.records, all);
    assert!(!left.exists());
}

/// The main thread reads them a chunk at a time, and no decoder goes on from
/// one to the next.
// Rules: grep_traversal
#[test]
fn a_session_of_more_records_than_one_job_reads_is_searched_to_its_end() {
    let (_dir, db, mut store, roots) = home(DUMP);
    db.execute_batch(
        "INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
           VALUES ('ses_long','p','s','/demo','2',1,1);
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<699)
         INSERT INTO session_message
           SELECT 'long'||i,'ses_long','user',i,1,1,json_object('text','pear '||i) FROM n;
         INSERT INTO event_sequence (aggregate_id,seq) VALUES ('ses_long',699);",
    )
    .unwrap();
    store.refresh(&roots, false, None).unwrap();
    let filters = Filters {
        session: Some("ses_long".into()),
        ..Filters::default()
    };
    let budget = Duration::from_secs(60);
    let (hits, coverage) = query::scan(
        &mut store.db,
        "pear 69[89]",
        &filters,
        20,
        None,
        ROOM,
        budget,
    )
    .unwrap();
    let hits: Vec<_> = hits.into_iter().map(|hit| hit.reference).collect();
    assert_eq!(hits, ["ses_long:698", "ses_long:699"]);
    assert_eq!((coverage.records, coverage.incomplete), (700, false));
}

fn scalar(store: &Store, sql: &str) -> i64 {
    store.db.query_row(sql, [], |r| r.get(0)).unwrap()
}

// Rules: database_reference
#[test]
fn opencode_references_and_private_tables() {
    let lock = serial();
    let (_dir, _db, store, roots) = home(DUMP);
    let path = roots[0].path.join(DB.file);
    for sql in [DB.sessions, DB.records] {
        assert!(
            !sql.split_whitespace()
                .any(|s| s.eq_ignore_ascii_case("USING") || s.eq_ignore_ascii_case("NATURAL"))
        );
    }
    let (source, _) = clone::open(&path, &store.path, DB.tables, None).unwrap();
    for table in ["account", "credential", "env_secret"] {
        let sql = format!("SELECT * FROM {table}");
        assert!(
            source
                .prepare(&sql)
                .unwrap_err()
                .to_string()
                .contains("prohibited"),
            "{table}"
        );
    }
    let run = |args: &[&str], exit| {
        let out = sessidx(&lock, &store.path, &roots, args).output().unwrap();
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("periwinkle"));
        }
        stream(&out, exit)
    };
    let transcript = format!("{}#{MAIN}", path.display());
    let reference = format!("{transcript}:4");
    let named = format!("{MAIN}:4");
    for selector in [&transcript, &reference] {
        for args in [
            vec!["show", &reference],
            vec!["show", &reference, "--raw"],
            vec!["search", "kumquat", "--session", selector],
            vec!["grep", "kumquat", "--session", selector],
        ] {
            let rows = run(&args, 0);
            if args[0] == "search" {
                assert!(
                    rows[0]["hits"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|h| h["ref"] == named)
                );
            } else {
                assert_eq!(rows[0]["ref"], named, "{args:?}");
            }
            assert_eq!(rows.last().unwrap()["complete"], true);
        }
        let sql = run(
            &[
                "sql",
                "--bind-session",
                selector,
                "SELECT path FROM sessions WHERE transcript_id=:transcript_id AND session_id=:session_id",
            ],
            0,
        );
        assert_eq!(sql[0]["path"], transcript);
    }
    let counts = run(&["count", "commands", "--session", &reference, "--by"], 0);
    assert_eq!(counts.last().unwrap()["complete"], true);
    let grep = run(&["grep", "periwinkle", "--agent", "opencode"], 1);
    assert_eq!(grep[0]["searched"]["records"], 83);
    assert_eq!(grep[0]["unavailable_ranges"], 0);
    for file in fs::read_dir(store.path.parent().unwrap())
        .unwrap()
        .flatten()
    {
        if file.path().is_file() {
            assert!(
                !fs::read(file.path())
                    .unwrap()
                    .windows(10)
                    .any(|w| w == b"periwinkle")
            )
        }
    }
}

#[test]
fn opencode_reads_after_a_checkpoint() {
    use std::io::{Read, Write};
    let lock = serial();
    let (_dir, db, mut store, roots) = home(DUMP);
    store.refresh(&roots, false, None).unwrap();
    let file = roots[0].path.join(DB.file);
    let wal = file.with_extension("db-wal");
    let mut header = [0; 32];
    fs::File::open(&wal)
        .unwrap()
        .read_exact(&mut header)
        .unwrap();
    drop(db);
    let path = format!("{}#{MAIN}", file.display());
    let reference = format!("{path}:4");

    // Give the first look the old WAL header but let the copy see the
    // checkpointed database. Both readers must have time for a second look.
    let checkpoint = || {
        assert!(
            crate::common::shell(&lock, r#"mkfifo "$1""#)
                .arg("sh")
                .arg(&wal)
                .status()
                .unwrap()
                .success()
        );
        let wal = wal.clone();
        std::thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new().write(true).open(&wal).unwrap();
            fs::remove_file(wal).unwrap();
            pipe.write_all(&header).unwrap();
        })
    };
    let writer = checkpoint();
    let (shown, _) = crate::common::records(&store.db, &reference, 0).unwrap();
    assert_eq!(shown[0].reference, format!("{MAIN}:4"));
    writer.join().unwrap();

    let writer = checkpoint();
    let filters = Filters {
        session: Some(path),
        ..Default::default()
    };
    let (hits, coverage) = query::scan(
        &mut store.db,
        "kumquat",
        &filters,
        50,
        None,
        crate::common::ROOM,
        sessidx::BUDGET,
    )
    .unwrap();
    assert_eq!(hits[0].reference, format!("{MAIN}:4"));
    assert!(!coverage.incomplete);
    writer.join().unwrap();
}

// Rules: database_sequence
#[test]
fn opencode_changes_keep_the_prefix_and_remove_undone_records() {
    let (_dir, db, mut store, roots) = home(DUMP);
    db.execute(
        "DELETE FROM session_message WHERE session_id=? AND seq=106",
        [MAIN],
    )
    .unwrap();
    let path = format!("{}#{MAIN}", roots[0].path.join(DB.file).display());
    let reference = format!("{path}:100");
    store.refresh(&roots, false, None).unwrap();
    let prefix = |store: &Store| -> Vec<i64> {
        store
            .db
            .prepare("SELECT id FROM events WHERE session_id=? AND line_no<100 ORDER BY id")
            .unwrap()
            .query_map([MAIN], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before = prefix(&store);
    let (last, _) = crate::common::records(&store.db, &reference, 0).unwrap();
    assert_eq!(last[0].reference, format!("{MAIN}:100"));
    db.execute("UPDATE session_message SET type='user',data='{\"text\":\"apricot\"}' WHERE session_id=? AND seq=100",[MAIN]).unwrap();
    let bump = || {
        db.execute(
            "UPDATE event_sequence SET seq=seq+1 WHERE aggregate_id=?",
            [MAIN],
        )
        .unwrap()
    };
    bump();
    assert!(
        crate::common::records(&store.db, &reference, 0)
            .unwrap_err()
            .to_string()
            .contains("cannot show")
    );
    let filters = Filters {
        session: Some(path.clone()),
        ..Default::default()
    };
    let (_, coverage) = query::scan(
        &mut store.db,
        "apricot",
        &filters,
        50,
        None,
        crate::common::ROOM,
        sessidx::BUDGET,
    )
    .unwrap();
    assert_eq!(coverage.unavailable_ranges, 1);
    assert!(coverage.unreadable.is_empty());
    assert_eq!(store.refresh(&roots, false, None).unwrap().records, 1);
    assert_eq!(before, prefix(&store));
    let (rest, _) = crate::common::records(&store.db, &path, 0).unwrap();
    assert_eq!(rest.len(), 17);
    assert_eq!(rest.last().unwrap().reference, format!("{MAIN}:100"));
    db.execute(
        "UPDATE session_message SET data='{\"text\":\"peaches\"}' WHERE session_id=? AND seq=100",
        [MAIN],
    )
    .unwrap();
    assert!(crate::common::records(&store.db, &reference, 0).is_err());
    for line in [100, 7] {
        db.execute(
            "DELETE FROM session_message WHERE session_id=? AND seq=?",
            rusqlite::params![MAIN, line],
        )
        .unwrap();
        bump();
        store.refresh(&roots, false, None).unwrap();
        let err = crate::common::records(&store.db, &format!("{path}:{line}"), 0).unwrap_err();
        assert!(err.to_string().contains(&format!("no record {line}")));
    }
    let (around, _) = crate::common::records(&store.db, &format!("{path}:19"), 1).unwrap();
    assert_eq!(
        around.iter().map(|h| h.line_no).collect::<Vec<_>>(),
        [4, 19, 33]
    );
    db.execute("DELETE FROM session_v2 WHERE id=?", [MAIN])
        .unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert!(
        crate::common::records(&store.db, &reference, 0)
            .unwrap_err()
            .to_string()
            .contains("no indexed transcript")
    );
    assert_eq!(
        scalar(
            &store,
            "SELECT records_indexed=(SELECT count(*) FROM records) FROM files"
        ),
        1
    );
    assert_eq!(scalar(&store, "SELECT count(*) FROM sessions"), 9);
    // If a backup of the older generation replaces this file, the old
    // references must not keep opening the sessions it replaced.
    db.execute_batch("DROP TABLE session_v2").unwrap();
    let older = store.refresh(&roots, false, None).unwrap();
    assert_eq!(
        older.sources[0].status,
        sessidx::sources::Status::Unsupported
    );
    assert_eq!(scalar(&store, "SELECT count(*) FROM sessions"), 0);
}

// Rules: database_counter
#[test]
fn opencode_migrations_damage_and_missing_counters() {
    let (_dir, db, mut store, roots) = home(DUMP);
    store.refresh(&roots, false, None).unwrap();
    db.execute_batch(
        "UPDATE session_v2 SET directory='/new';
        INSERT INTO migration VALUES('later',9999999999999);",
    )
    .unwrap();
    assert_eq!(store.refresh(&roots, false, None).unwrap().records, 0);
    assert_eq!(
        scalar(&store, "SELECT count(*) FROM sessions WHERE cwd='/new'"),
        10
    );
    db.execute("DELETE FROM event_sequence WHERE aggregate_id=?", [MAIN])
        .unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM transcripts WHERE revision IS NULL"
        ),
        1
    );
    db.execute("UPDATE session_part SET data='{' WHERE ordinal=1 AND message_id=(SELECT id FROM session_message WHERE session_id=? AND seq=19)",[MAIN]).unwrap();
    db.execute(
        "UPDATE session_message SET data=CAST(x'ff' AS TEXT) WHERE session_id=? AND seq=62",
        [MAIN],
    )
    .unwrap();
    assert_eq!(store.refresh(&roots, false, None).unwrap().parse_errors, 2);
    assert_eq!(scalar(&store, "SELECT count(*) FROM records"), 83);
    let path = format!("{}#{MAIN}", roots[0].path.join(DB.file).display());
    for seq in [19, 62] {
        assert!(
            crate::common::records(&store.db, &format!("{path}:{seq}"), 0)
                .unwrap_err()
                .to_string()
                .contains("did not parse")
        );
    }
    assert_eq!(
        crate::common::records(&store.db, &path, 0).unwrap().0.len(),
        16
    );
    db.execute_batch("DROP TABLE session; DROP TABLE session_part")
        .unwrap();
    let report = store.refresh(&roots, false, None).unwrap();
    assert!(report.stale);
    assert_eq!(
        report.sources[0].status,
        sessidx::sources::Status::Unreadable
    );
    assert_eq!(scalar(&store, "SELECT count(*) FROM records"), 83);
}

// Rules: database_older
#[test]
fn opencode_older_store_is_named_once_and_skipped() {
    let v1 =
        include_str!("../fixtures/stores/opencode/store-v1/.local/share/opencode/opencode.db.sql");
    older_store_is_named_once_and_skipped(v1, "starting OpenCode 2");
    // What OpenCode 2.0.32 leaves: its newest upgrade is from 2026-10-10.
    let early = format!(
        "{DUMP}; DROP TABLE session; DROP TABLE session_part;
         DELETE FROM migration WHERE id>'20261010180456_project_time_archived'"
    );
    older_store_is_named_once_and_skipped(&early, "updating OpenCode and starting it");
}

fn older_store_is_named_once_and_skipped(sql: &str, advice: &str) {
    let lock = serial();
    let (_dir, _db, store, roots) = home(sql);
    std::thread::sleep(Duration::from_millis(25));
    let run = |args: &[&str], exit| {
        stream(
            &sessidx(&lock, &store.path, &roots, args).output().unwrap(),
            exit,
        )
    };
    let first = run(&["doctor"], 0);
    let source = &first[0]["sources"][0];
    assert_eq!(source["status"], "unsupported");
    assert_eq!(source["path"], json!(roots[0].path));
    let reason = source["reason"].as_str().unwrap();
    assert!(reason.contains(DB.file) && reason.contains(advice));
    assert_eq!(first.last().unwrap()["complete"], true);
    let orphan = store.path.with_file_name("index.db.clone-1-0");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.join("copy.db"), "old").unwrap();
    for (args, complete) in [
        (vec!["search", "anything"], true),
        (vec!["search", "anything", "--agent", "opencode"], false),
    ] {
        let rows = run(&args, 1);
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], complete);
        assert_eq!(end["stale"], false);
        assert_eq!(end["refresh"]["files_changed"], 0);
        assert_eq!(end["refresh"]["sources"][0]["reason"], reason);
        assert!(!orphan.exists());
    }
}

fn pause_at_first_write(store: &mut Store, target: &'static str) -> Duration {
    let mut waiting = true;
    let budget = Duration::from_millis(500);
    store
        .db
        .update_hook(Some(move |_, _: &str, table: &str, _| {
            if table == target && waiting {
                waiting = false;
                std::thread::sleep(budget);
            }
        }))
        .unwrap();
    budget
}

// Rules: database_refresh
#[test]
fn opencode_budget_and_version() {
    use sessidx::adapters::Adapter;
    static RAISED: Adapter = Adapter {
        version: OPENCODE.version + 1,
        ..OPENCODE
    };
    let (_dir, db, mut store, mut roots) = home(DUMP);
    db.execute_batch("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1990)
        INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
        SELECT 'ses_made'||i,'p','s','/demo','2',i,i FROM n;
        INSERT INTO session_message SELECT 'msg'||id,id,'user',1,time_created,time_updated,'{\"text\":\"pear\"}' FROM session_v2 WHERE id LIKE 'ses_made%';
        INSERT INTO event_sequence (aggregate_id,seq) SELECT id,1 FROM session_v2 WHERE id LIKE 'ses_made%';").unwrap();
    // Create the index before watching updates of its write counter.
    store.refresh(&[], false, None).unwrap();
    let mut highest = 0;
    for adapter in [&OPENCODE, &RAISED] {
        roots[0].source = RootKind::Agent(adapter);
        let budget = pause_at_first_write(&mut store, "index_identity");
        let first = store.refresh(&roots, false, Some(budget)).unwrap();
        assert!(first.stale);
        assert_eq!(
            scalar(
                &store,
                "SELECT status='budget_exhausted' AND stamp='' FROM files"
            ),
            1
        );
        assert!(first.records > 0);
        let rest = store.refresh(&roots, false, None).unwrap();
        assert_eq!(first.records + rest.records, 2073);
        assert_eq!(scalar(&store, "SELECT count(*) FROM sessions"), 2000);
        assert_eq!(scalar(&store, "SELECT records_indexed FROM files"), 2073);
        assert!(scalar(&store, "SELECT min(id) FROM events") > highest);
        highest = scalar(&store, "SELECT max(id) FROM events");
    }
    let writes = store.db.total_changes();
    db.execute_batch(
        "UPDATE session_message SET data='{\"text\":\"plum\"}' WHERE session_id='ses_made5';
        UPDATE event_sequence SET seq=2 WHERE aggregate_id='ses_made5';",
    )
    .unwrap();
    let change = store.refresh(&roots, false, Some(sessidx::BUDGET)).unwrap();
    assert_eq!(change.records, 1);
    assert_eq!(
        scalar(&store, "SELECT count(*) FROM events WHERE text='plum'"),
        1
    );
    let delta = store.db.total_changes() - writes;
    println!("one of 2,000 changed: {delta} index writes");
    assert!(delta < 100);
    assert_eq!(scalar(&store, "SELECT written FROM index_identity"), 1);
    let plan = |sql: &str| {
        let mut stmt = store
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert!(
        plan("SELECT session_id,id,revision,started_at FROM transcripts WHERE file_id=1")
            .contains("transcripts_file")
    );
    assert!(plan("SELECT line_no,byte_len,digest FROM records WHERE transcript_id=1 AND line_no>=0 ORDER BY line_no").contains("USING PRIMARY KEY"));
    drop(db);
    fs::remove_file(roots[0].path.join(DB.file)).unwrap();
    let budget = pause_at_first_write(&mut store, "transcripts");
    let part = store.refresh(&roots, false, Some(budget)).unwrap();
    assert!(part.stale);
    assert!((1..2000).contains(&scalar(&store, "SELECT count(*) FROM sessions")));
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    assert_eq!(scalar(&store, "SELECT count(*) FROM sessions"), 0);
}

// Rules: database_discovery
#[test]
fn opencode_unavailable_database_and_parser_change() {
    use sessidx::adapters::Adapter;
    static RAISED: Adapter = Adapter {
        version: OPENCODE.version + 1,
        ..OPENCODE
    };
    let (_dir, db, mut store, mut roots) = home(DUMP);
    db.execute("DELETE FROM event_sequence WHERE aggregate_id=?", [MAIN])
        .unwrap();
    std::thread::sleep(Duration::from_millis(25));
    let first = store.refresh(&roots, false, Some(sessidx::BUDGET)).unwrap();
    assert_eq!(first.files_changed, 1);
    assert_eq!(first.records, 83);
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);
    roots[0].source = RootKind::Agent(&RAISED);
    assert_eq!(store.refresh(&roots, false, None).unwrap().records, 83);
    let path = roots[0].path.join(DB.file);
    drop(db);
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&path, &path).unwrap();
    let trouble = store.refresh(&roots, false, None).unwrap();
    assert!(trouble.stale);
    assert_eq!(scalar(&store, "SELECT count(*) FROM sessions"), 10);
    fs::remove_file(&path).unwrap();
    let gone = store.refresh(&roots, false, Some(sessidx::BUDGET)).unwrap();
    assert!(!gone.stale);
    assert_eq!(scalar(&store, "SELECT count(*) FROM sessions"), 0);
}

// Rules: database_partial
#[test]
fn opencode_resumes_a_session_after_its_first_record() {
    let (_dir, db, mut store, roots) = home(DUMP);
    db.execute("DELETE FROM session_v2 WHERE id!=?", [MAIN])
        .unwrap();
    let budget = pause_at_first_write(&mut store, "event_rows");
    let first = store.refresh(&roots, false, Some(budget)).unwrap();
    assert!(first.stale);
    assert_eq!(first.records, 1);
    assert_eq!(
        scalar(
            &store,
            "SELECT status='budget_exhausted' AND stamp='' FROM files"
        ),
        1
    );
    assert_eq!(scalar(&store, "SELECT written FROM index_identity"), 1);
    assert_eq!(
        scalar(&store, "SELECT revision IS NULL FROM transcripts"),
        1
    );
    let id = scalar(&store, "SELECT min(id) FROM events");
    let rest = store.refresh(&roots, false, Some(sessidx::BUDGET)).unwrap();
    assert!(!rest.stale);
    assert_eq!(rest.records, 17);
    assert_eq!(
        scalar(&store, "SELECT revision IS NOT NULL FROM transcripts"),
        1
    );
    assert_eq!(scalar(&store, "SELECT min(id) FROM events"), id);
    assert_eq!(scalar(&store, "SELECT records_indexed FROM files"), 18);
    assert_eq!(scalar(&store, "SELECT written FROM index_identity"), 18);
}

// Rules: database_sweep
#[test]
fn opencode_sweeps_only_for_a_present_or_previously_indexed_root() {
    let (_dir, db, mut store, roots) = home(DUMP);
    let orphan = store.path.with_file_name("index.db.clone-1-0");
    let leave_copy = || {
        fs::create_dir(&orphan).unwrap();
        fs::write(orphan.join("copy.db"), "old").unwrap();
    };
    let absent = Root {
        source: roots[0].source,
        path: roots[0].path.with_file_name("unused"),
    };
    leave_copy();
    let log = Root {
        source: RootKind::Agent(&sessidx::adapters::CLAUDE),
        path: roots[0].path.clone(),
    };
    let report = store.refresh(&[absent, log], false, None).unwrap();
    assert!(report.sources.is_empty() && orphan.exists());
    store.refresh(&roots, false, None).unwrap();
    assert!(!orphan.exists());
    drop(db);
    fs::rename(&roots[0].path, roots[0].path.with_file_name("moved")).unwrap();
    leave_copy();
    let missing = store.refresh(&roots, false, None).unwrap();
    assert!(missing.stale && !orphan.exists());
}

// Rules: database_schema
#[test]
fn opencode_keeps_sessions_when_the_current_schema_changes() {
    for ddl in [
        "ALTER TABLE session_v2 RENAME COLUMN directory TO dir",
        "DROP TABLE session_part",
        "DROP TABLE session; DROP TABLE session_v2",
    ] {
        let (_dir, db, mut store, roots) = home(DUMP);
        store.refresh(&roots, false, None).unwrap();
        db.execute_batch(ddl).unwrap();
        let report = store.refresh(&roots, false, None).unwrap();
        assert!(report.incomplete() && report.stale);
        let problem = &report.sources[0];
        assert_eq!(problem.status, sessidx::sources::Status::Unreadable);
        assert!(problem.reason.contains("Update Sessidx"));
        assert_eq!(scalar(&store, "SELECT count(*) FROM records"), 83);
    }
}

// Rules: database_read_error
#[test]
fn opencode_page_damage_is_a_source_error() {
    use std::os::unix::fs::FileExt;
    let lock = serial();
    let (dir, db, mut store, [root]) = home(DUMP);
    let file = root.path.join(DB.file);
    let reference = format!("{}#{MAIN}:4", file.display());
    let claude = Root {
        source: RootKind::Agent(&sessidx::adapters::CLAUDE),
        path: dir.path().join("claude"),
    };
    fs::create_dir(&claude.path).unwrap();
    fs::write(
        claude.path.join("one.jsonl"),
        concat!(r#"{"type":"user","sessionId":"one","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"quince"}}"#, "\n"),
    ).unwrap();
    let roots = [root, claude];
    store.refresh(&roots, false, None).unwrap();
    let (offset, size): (u64, usize) = db
        .query_row(
            "SELECT (rootpage-1)*page_size,page_size FROM sqlite_schema,pragma_page_size
         WHERE name='session_message'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    drop(db);
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .write_all_at(&vec![0; size], offset)
        .unwrap();
    let run = |args: &[&str], code| {
        stream(
            &sessidx(&lock, &store.path, &roots, args).output().unwrap(),
            code,
        )
    };
    // The revision still matches, so only raw reads see the damaged page.
    let transcript = format!("{}#{MAIN}", file.display());
    for args in [
        vec!["grep", "quince", "--since", "2020-01-01"],
        vec!["show", &transcript, "--raw"],
        vec!["search", "quince"],
        vec!["grep", "quince", "--since", "2020-01-01"],
    ] {
        if args[0] == "search" {
            // Now the writer too has to read the damaged page.
            Connection::open(&file)
                .unwrap()
                .execute_batch("UPDATE event_sequence SET seq=seq+1")
                .unwrap();
        }
        let rows = run(&args, 0);
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], false);
        assert_eq!(end["stale"], true);
        let trouble = &end["refresh"]["sources"][0];
        assert_eq!(trouble["status"], "unreadable");
        let reason = trouble["reason"].as_str().unwrap();
        assert!(!reason.contains("2 files"), "{reason}");
        if args[0] == "search" {
            assert!(reason.contains("cannot read session data"), "{reason}");
        }
        assert!(
            reason.contains(DB.file) && reason.contains("malformed"),
            "{reason}"
        );
    }
    assert_eq!(
        scalar(
            &store,
            "SELECT count(*) FROM sessions WHERE agent='opencode'"
        ),
        10
    );
    let rows = run(&["search", "quince", "--agent", "claude"], 0);
    assert_eq!(rows.last().unwrap()["complete"], true);
    let rows = run(&["show", &reference, "--raw"], 2);
    let message = rows.last().unwrap()["error"].as_str().unwrap();
    assert!(
        message.contains("unreadable")
            && message.contains(DB.file)
            && message.contains("malformed"),
        "{message}"
    );
}

// Rules: database_write_error
#[test]
fn opencode_index_errors_still_stop_the_refresh() {
    let (_dir, db, mut store, roots) = home(DUMP);
    store.refresh(&roots, false, None).unwrap();
    store
        .db
        .execute_batch(
            "CREATE TRIGGER failed_write BEFORE UPDATE OF revision ON transcripts
         BEGIN SELECT raise(ABORT,'index write failed'); END",
        )
        .unwrap();
    db.execute_batch("UPDATE event_sequence SET seq=seq+1")
        .unwrap();
    let error = store.refresh(&roots, false, None).unwrap_err();
    assert!(error.to_string().contains("index write failed"));
}
