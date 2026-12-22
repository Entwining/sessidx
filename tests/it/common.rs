use serde_json::{Value, json};
use sessidx::adapters::{Adapter, CLAUDE, CLAUDE_WORDING, CODEX, PI, PI_WORDING, Transcript};
use sessidx::discovery::RootKind;
use sessidx::outcomes;
use sessidx::shell::Site;
use sessidx::{
    discovery::Root,
    model::{Denial, Item, Outcome, State},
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

/// Everything the index holds, by path and line instead of row ID, so that a
/// refreshed index can be compared with one built anew. Left out are what a
/// `files` row knows of the file itself and `index_changes`.
pub fn snapshot(store: &Store) -> Vec<String> {
    const EVENT: &str = "event_rows e JOIN transcripts t ON t.id=e.transcript_id";
    let of_event = |table: &str| format!("{table} x JOIN {EVENT} WHERE e.id=x.event_id");
    let of_record = |table: &str| format!("{table} x JOIN transcripts t ON t.id=x.transcript_id");
    let usage = "x.uncached_input_tokens,x.cache_read_tokens,x.cache_write_tokens,x.cache_write_5m_tokens,x.cache_write_1h_tokens,x.output_tokens";
    store
        .db
        .execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS temp.words USING fts5vocab(main,fts,instance)",
        )
        .unwrap();
    [
        ("path,source,bytes_indexed,records_indexed,parse_errors,status,reason,state_json".to_owned(), "files".to_owned()),
        ("path,agent,session_id,parent_session_id,session_kind,cwd,started_at,min_ts,max_ts,parse_errors".into(), "transcripts".into()),
        ("t.path,x.line_no,x.ts_ms,x.byte_off,x.byte_len,hex(x.digest)".into(), of_record("records")),
        ("t.path,e.line_no,e.ordinal,e.ts,e.role,e.synthetic,e.kind,e.model,e.tool,hex(e.native_id),hex(e.call_id),e.ok,e.ok_source,e.exit_code,e.canonical,(SELECT json_array(ct.path,c.line_no,c.ordinal) FROM event_rows c JOIN transcripts ct ON ct.id=c.transcript_id WHERE c.id=e.call_event_id)".into(), EVENT.into()),
        ("t.path,e.line_no,e.ordinal,x.text,x.truncated".into(), of_event("event_texts")),
        ("t.path,e.line_no,e.ordinal,x.term,x.\"offset\"".into(), format!("temp.words x JOIN {EVENT} WHERE e.id=x.doc")),
        ("t.path,e.line_no,e.ordinal,x.site,x.program,x.argv_json,x.parsed".into(), of_event("command_rows")),
        ("t.path,e.line_no,e.ordinal,x.source,x.class,x.producer,x.reason_id".into(), of_event("denial_rows")),
        (format!("t.path,x.line_no,x.ts,x.model,hex(x.native_id),x.canonical,x.finished,x.route,x.route_source,{usage},x.reasoning_tokens"), of_record("request_rows")),
        (format!("t.path,r.line_no,x.pass,x.kind,x.model,{usage}"), "pass_rows x JOIN request_rows r ON r.id=x.request_id JOIN transcripts t ON t.id=r.transcript_id".into()),
        ("t.path,x.line_no,x.ts,x.model,hex(x.native_id),x.canonical,x.source,x.http_status,x.code,x.retry_attempt,x.route,x.route_source".into(), of_record("error_rows")),
        ("t.path,x.line_no,x.ts,x.model,hex(x.native_id),x.canonical,x.trigger,x.tokens_before,x.tokens_after,hex(x.request_native_id)".into(), of_record("compaction_rows")),
        ("t.path,x.day,x.kind,x.role,x.model,x.canonical,x.events,x.failed,x.succeeded,x.denied,x.denied_reason_unknown,x.denial_rows,x.denial_rows_reason_unknown,x.sites,x.sites_without_program,x.shell_calls,x.unparsed_calls,x.unresolved_program".into(), of_record("daily_counts")),
        ("t.path,x.day,x.kind,x.role,x.model,x.program,x.events,x.failed,x.succeeded,x.denied,x.denied_reason_unknown,x.unresolved_program,x.matching_sites".into(), of_record("daily_program_counts")),
        ("f.path,x.line_no,x.day,x.command,x.subcommand,x.exit_code,x.dir".into(), "typed_rows x JOIN files f ON f.id=x.file_id".into()),
    ]
    .iter()
    .flat_map(|(columns, from)| {
        let table = from.split(' ').next().unwrap();
        store
            .db
            .prepare(&format!("SELECT json_array('{table}',{columns}) AS row FROM {from} ORDER BY row"))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    })
    .collect()
}

/// A transcript of `agent` that nothing has been read from.
pub fn transcript(agent: &'static Adapter) -> Transcript {
    Transcript::new(agent, State::default())
}

/// The items of one record that starts a transcript.
pub fn parse_one(agent: &'static Adapter, record: &Value) -> Vec<Item> {
    transcript(agent).parse(record).1
}

/// Reads a result's output as `agent`'s adapter does, where `flag` is what the
/// record's own error flag says.
pub fn classify(
    agent: &'static Adapter,
    flag: Option<bool>,
    output: &Value,
) -> (Outcome, Vec<Denial>) {
    let wording = match agent.name {
        "claude" => &CLAUDE_WORDING,
        "codex" => return outcomes::script_result(output, None),
        _ => &PI_WORDING,
    };
    (
        Outcome::flag(flag),
        outcomes::flagged_result(flag, output, wording),
    )
}

pub fn items(agent: &'static Adapter, fixture: &str) -> (State, Vec<Item>) {
    let mut s = transcript(agent);
    let items = fixture
        .lines()
        .flat_map(|l| s.parse(&serde_json::from_str(l).unwrap()).1)
        .collect();
    (s.state, items)
}

/// The outcome and denials of each result among `items`.
pub fn results(items: &[Item]) -> Vec<(Outcome, &[Denial])> {
    items
        .iter()
        .filter_map(|item| match item {
            Item::Result {
                outcome: Some(outcome),
                denials,
                ..
            } => Some((*outcome, &denials[..])),
            _ => None,
        })
        .collect()
}

/// The command sites of the calls among `items`.
pub fn call_sites(agent: &'static Adapter, items: &[Item]) -> Vec<Site> {
    items
        .iter()
        .flat_map(|item| match item {
            Item::Call {
                tool,
                input,
                sites,
                server,
                ..
            } => agent.sites(tool, input, sites.clone(), *server),
            _ => Vec::new(),
        })
        .collect()
}

pub fn denials(items: &[Item]) -> impl Iterator<Item = &Denial> {
    results(items).into_iter().flat_map(|(_, denials)| denials)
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
