use serde_json::{Value, json};
use sessidx::adapters::{Adapter, CLAUDE, CLAUDE_WORDING, CODEX, PI, PI_WORDING, Transcript};
use sessidx::discovery::RootKind;
use sessidx::outcomes;
use sessidx::{
    discovery::Root,
    model::{Event, State},
    query::{self, Filters},
    store::Store,
};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Hold for the whole test when it launches a process: children spawned
/// concurrently from this one test process disturbed each other's output, so
/// only the launchers below spawn, and each takes this guard.
pub fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Launches the CLI under [`serial`]. HOME is the database's scratch directory,
/// so default roots never reach real sessions.
#[expect(clippy::disallowed_methods, reason = "a launcher that takes serial()")]
pub fn sessidx(_serial: &MutexGuard<()>, db: &Path, roots: &[Root], args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sessidx"));
    cmd.env("HOME", db.parent().unwrap());
    cmd.arg("--db").arg(db);
    for r in roots {
        cmd.arg("--root")
            .arg(format!("{}={}", r.source.name(), r.path.display()));
    }
    cmd.args(args);
    cmd
}

/// Runs a shell command line under [`serial`].
#[expect(clippy::disallowed_methods, reason = "a launcher that takes serial()")]
pub fn shell(_serial: &MutexGuard<()>, command: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", command]);
    cmd
}

pub fn stream(out: &Output, exit: i32) -> Vec<Value> {
    assert_eq!(
        out.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let mut records: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert!(!records.is_empty());
    // A lookup page states its status first as well; the rest of a test reads
    // the records after it. Rule: docs/formats.md `page_status`.
    let end = records.last().unwrap().clone();
    assert!(end.get("next").is_some());
    if end.get("error").is_none()
        && matches!(
            end["searched"]["unit"].as_str(),
            Some("session_hits" | "source_ranges" | "messages" | "memory_sections")
        )
    {
        let begin = records.remove(0);
        assert_eq!(begin["type"], "begin", "{begin}");
        assert_eq!(begin["complete"], end["complete"]);
        assert_eq!(begin["stale"], end["stale"]);
        assert_eq!(begin.get("window"), end.get("window"));
        assert_eq!(begin["returned"], records.len() - 1);
        assert_eq!(end["returned"], begin["returned"]);
        assert_eq!(end["searched"]["returned"], begin["returned"]);
        assert_eq!(end.get("more"), begin.get("more"));
        assert!(begin.get("next").is_none());
        if end["searched"]["unit"] == "memory_sections" {
            assert_eq!(end.get("next"), Some(&Value::Null));
            assert_eq!(begin["matched_sections"], end["matched_sections"]);
            assert_eq!(begin.get("ended_by"), end.get("ended_by"));
            assert!(begin.get("more").is_none());
        } else if end["searched"]["unit"] == "session_hits" {
            assert!(begin.get("more").is_none());
            assert_eq!(end.get("next"), Some(&Value::Null));
            assert_eq!(begin["matched_sessions"], end["matched_sessions"]);
            assert_eq!(begin["tool_output_prefix_bytes"], 2048);
            assert_eq!(end["tool_output_prefix_bytes"], 2048);
            assert_eq!(begin.get("ended_by"), end.get("ended_by"));
        } else {
            assert_eq!(begin["more"], !end["next"].is_null());
        }
    }
    assert!(records.iter().all(|v| v["type"] != "begin"));
    assert!(records.iter().all(|v| v["type"].is_string()));
    // A search hit names its line by `ref` and leaves the rest to its session.
    for record in records.iter().filter(|v| v["type"] == "session") {
        let path = record["path"].as_str().unwrap();
        for hit in record["hits"].as_array().unwrap() {
            let line = hit["ref"].as_str().unwrap().strip_prefix(path).unwrap();
            assert!(line.strip_prefix(':').unwrap().parse::<u64>().is_ok());
            for field in ["agent", "session_id", "path", "line_no"] {
                assert!(hit.get(field).is_none(), "{hit}");
            }
        }
    }
    assert_eq!(records.iter().filter(|v| v["type"] == "end").count(), 1);
    let end = records.last().unwrap();
    assert_eq!(end["type"], "end");
    if end.get("error").is_some() {
        assert_eq!(end.get("stale"), Some(&Value::Null));
        assert!(end.get("refresh").is_none());
    }
    let searched = &end["searched"];
    let returned = searched["returned"].as_u64().unwrap();
    match searched["unit"].as_str() {
        Some("sql_rows" | "aggregate_rows" | "messages") => {
            assert_eq!(searched["records"], returned)
        }
        Some("source_records") => assert_eq!(searched["records"], records[0]["records"]),
        Some("session_hits") => {
            let hits: usize = (records.iter().filter(|v| v["type"] == "session"))
                .map(|v| v["hits"].as_array().unwrap().len())
                .sum();
            assert_eq!(searched["records"], hits);
        }
        Some("source_ranges") => {
            assert!(searched["records"].as_u64().unwrap() >= returned);
            if returned > end["unavailable_ranges"].as_u64().unwrap() {
                assert!(searched["bytes"].as_u64().unwrap() > 0);
            }
        }
        _ => {}
    }
    records
}

pub fn indexed(agent: &'static Adapter, content: &str) -> (tempfile::TempDir, Store, Vec<Root>) {
    indexed_files(agent, &[("session", content)])
}

/// One transcript per session, named `<SESSION>.jsonl` as Claude names its own.
pub fn indexed_files(
    agent: &'static Adapter,
    sessions: &[(&str, &str)],
) -> (tempfile::TempDir, Store, Vec<Root>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    for (session, content) in sessions {
        fs::write(root.join(format!("{session}.jsonl")), content).unwrap();
    }
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let roots = vec![Root {
        source: RootKind::Agent(agent),
        path: root,
    }];
    store.refresh(&roots, false, None).unwrap();
    (dir, store, roots)
}

pub fn three_agents() -> (tempfile::TempDir, Store, Vec<Root>) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let mut roots = Vec::new();
    for agent in [&CLAUDE, &CODEX, &PI] {
        // Claude names a transcript after its session ID.
        let file = match agent.name {
            "claude" => "claude-session".to_owned(),
            _ => agent.name.to_owned(),
        };
        let path = dir.path().join(format!("{file}.jsonl"));
        let mut records: Vec<Value> = (0..2).map(|i| match agent.name {
            "claude" => json!({"type":"user","uuid":format!("c-{i}"),"sessionId":"claude-session","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"sharedneedle"}}),
            "codex" => json!({"type":"response_item","timestamp":"2026-10-01T00:00:00Z","payload":{"type":"message","id":format!("x-{i}"),"role":"user","content":[{"type":"input_text","text":"sharedneedle"}]}}),
            _ => json!({"type":"message","id":format!("p-{i}"),"timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"sharedneedle"}}),
        }).collect();
        if agent == &CLAUDE {
            records.push(json!({"type":"assistant","uuid":"c-call","sessionId":"claude-session","message":{"role":"assistant","content":[{"type":"tool_use","id":"call","name":"Bash","input":{"command":"rg needle ."}}]}}));
        }
        fs::write(
            &path,
            records.iter().map(|v| format!("{v}\n")).collect::<String>(),
        )
        .unwrap();
        roots.push(Root {
            source: RootKind::Agent(agent),
            path,
        });
    }
    store.refresh(&roots, false, None).unwrap();
    (dir, store, roots)
}

pub fn search_hits(
    db: &mut rusqlite::Connection,
    query: &str,
    filters: &Filters,
    limit: usize,
) -> anyhow::Result<Vec<query::Hit>> {
    Ok(
        query::search(db, query, filters, limit, std::time::Duration::from_secs(2))?
            .sessions
            .into_iter()
            .flat_map(|s| s.hits)
            .collect(),
    )
}

pub fn snapshot(store: &Store) -> Vec<String> {
    // `sql` reads an event's session columns by `file_id` where it swaps the
    // join views (docs/formats.md `sql_join_views`), which equals the join
    // only while every event and request row has its transcript's session.
    let without_session: i64 = store
        .db
        .query_row(
            "SELECT (SELECT count(*) FROM event_rows WHERE file_id NOT IN (SELECT file_id FROM sessions))
             + (SELECT count(*) FROM usage_rows WHERE file_id NOT IN (SELECT file_id FROM sessions))",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(without_session, 0);
    store.db.prepare("SELECT session_id,line_no,byte_off,byte_len,ordinal,role,kind,coalesce(model,''),coalesce(text,''),ok_source FROM events ORDER BY line_no,ordinal").unwrap()
        .query_map([], |r| { Ok((0..10).map(|i| match r.get_ref(i).unwrap() { rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(), rusqlite::types::ValueRef::Integer(n) => n.to_string(), _ => String::new() }).collect::<Vec<_>>().join("|")) }).unwrap().map(Result::unwrap).collect()
}

/// A transcript of `agent` that nothing has been read from.
pub fn transcript(agent: &'static Adapter) -> Transcript {
    Transcript::new(agent, State::default())
}

/// The events of one record that starts a transcript.
pub fn parse_one(agent: &'static Adapter, record: &Value) -> Vec<Event> {
    transcript(agent).parse(record)
}

/// Reads a result's output as `agent`'s adapter does.
pub fn classify(agent: &'static Adapter, e: &mut Event, output: &Value) {
    match agent.name {
        "claude" => outcomes::flagged_result(e, output, &CLAUDE_WORDING),
        "codex" => outcomes::script_result(e, output),
        _ => outcomes::flagged_result(e, output, &PI_WORDING),
    }
}

pub fn events(h: &'static Adapter, fixture: &str) -> (State, Vec<Event>) {
    let mut s = transcript(h);
    let es = fixture
        .lines()
        .flat_map(|l| s.parse(&serde_json::from_str(l).unwrap()))
        .collect();
    (s.state, es)
}

/// A hit's body as one string: its indexed text, or its source record's JSON text.
pub fn body(hit: &query::Hit) -> String {
    match &hit.body {
        query::Body::Text { text, .. }
        | query::Body::Message { text, .. }
        | query::Body::Excerpt { text, .. } => text.clone(),
        query::Body::Record { record } => record.to_string(),
        query::Body::Part { part, .. } => part.clone(),
        query::Body::Unavailable { unavailable } => unavailable.clone(),
    }
}

/// The indexed text of a search hit's event, of which the hit shows an excerpt.
pub fn stored(db: &rusqlite::Connection, hit: &query::Hit) -> String {
    db.query_row(
        "SELECT text FROM event_texts WHERE event_id=?",
        [hit.event_id],
        |r| r.get(0),
    )
    .unwrap()
}

pub fn truncated(hit: &query::Hit) -> bool {
    matches!(
        hit.body,
        query::Body::Text {
            truncated: true,
            ..
        }
    )
}

pub fn withheld_output() -> String {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/output-prefix.json")).unwrap();
    let mut record = fixture[0]["record"].clone();
    record["message"]["content"][0]["content"] =
        serde_json::json!(format!("{} failure at end", "x".repeat(2049)));
    record.to_string() + "\n"
}
