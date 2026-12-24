use serde_json::{Value, json};
use sessidx::adapters::{Adapter, CLAUDE, CLAUDE_WORDING, CODEX, PI, PI_WORDING, Transcript};
use sessidx::discovery::RootKind;
use sessidx::outcomes;
use sessidx::shell::Site;
use sessidx::{
    discovery::Root,
    model::{Denial, Item, Outcome, State},
    output::{Format, PAGE_BYTES, Room},
    query::{self, Ask, Block, Filters, Reading, Terms},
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
///
/// It asks the verbs that print text for JSON Lines; [`text`] reads the text.
pub fn sessidx(serial: &MutexGuard<()>, db: &Path, roots: &[Root], args: &[&str]) -> Command {
    let mut cmd = plain(serial, db, roots, args);
    if !["sql", "count", "index", "doctor", "archive", "skill"]
        .iter()
        .any(|verb| args.contains(verb))
    {
        cmd.arg("--json");
    }
    cmd
}

/// What a command prints without `--json`, and its exit code.
pub fn text(
    serial: &MutexGuard<()>,
    db: &Path,
    roots: &[Root],
    args: &[&str],
) -> (String, Option<i32>) {
    let out = plain(serial, db, roots, args).output().unwrap();
    assert!(out.stderr.is_empty(), "nothing stands only on stderr");
    assert!(out.stdout.len() <= PAGE_BYTES || args[0] == "skill");
    (String::from_utf8(out.stdout).unwrap(), out.status.code())
}

/// The status of a text output, which its first and its last line state, and
/// the lines between them.
pub fn framed(text: &str) -> (&str, Vec<&str>) {
    let mut lines: Vec<&str> = text.lines().collect();
    let status = lines.pop().unwrap();
    assert_eq!(lines.first(), Some(&status), "{text}");
    assert!(status.starts_with("sessidx "), "{text}");
    (status, lines.split_off(1))
}

/// Runs a command that an output names, as bash reads it.
pub fn follow(serial: &MutexGuard<()>, db: &Path, command: &str) -> (String, Option<i32>) {
    let bin = Path::new(env!("CARGO_BIN_EXE_sessidx")).parent().unwrap();
    let out = shell(serial, command)
        .env("HOME", db.parent().unwrap())
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    assert!(out.stdout.len() <= PAGE_BYTES);
    (String::from_utf8(out.stdout).unwrap(), out.status.code())
}

/// The command behind `more: ` in a status.
pub fn more(status: &str) -> Option<&str> {
    Some(status.split_once(" · more: ")?.1)
}

#[expect(clippy::disallowed_methods, reason = "a launcher that takes serial()")]
fn plain(_serial: &MutexGuard<()>, db: &Path, roots: &[Root], args: &[&str]) -> Command {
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

/// Runs a bash command line under [`serial`]. Printed commands are spelled for
/// bash and zsh, and `/bin/sh` can be dash, which does not read `$'…'`.
#[expect(clippy::disallowed_methods, reason = "a launcher that takes serial()")]
pub fn shell(_serial: &MutexGuard<()>, command: &str) -> Command {
    let mut cmd = Command::new("/bin/bash");
    cmd.args(["-c", command]);
    cmd
}

/// The records of a command that prints JSON Lines, checked for what every
/// output holds, without the `begin` of a page. Those of `sql` and `count` are
/// their rows and the end record.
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
    let end = records.last().unwrap().clone();
    if end.get("error").is_some() {
        assert_eq!(records.len(), 1);
        assert_eq!(end.get("stale"), Some(&Value::Null));
        assert_eq!(end["complete"], false);
        assert!(end.get("refresh").is_none());
        return records;
    }
    if end["sessidx"] == "end" {
        // Rule: docs/formats.md `bare_rows`.
        let begin = records.remove(0);
        assert_eq!(begin["sessidx"], "begin");
        assert_eq!(begin["rows"], records.len() - 1);
        for field in ["rows", "complete", "stale"] {
            assert_eq!(begin[field], end[field]);
        }
        return records;
    }
    assert_eq!(end["type"], "end");
    assert!(end.get("next").is_some());
    let searched = &end["searched"];
    // A lookup page states its status first as well; the rest of a test reads
    // the records after it. Rule: docs/formats.md `page_status`.
    if records[0]["type"] == "begin" {
        let begin = records.remove(0);
        for (field, value) in begin.as_object().unwrap() {
            assert!(field == "type" || end[field] == *value, "{field}");
        }
        assert_eq!(begin["returned"], records.len() - 1);
        assert_eq!(searched["returned"], begin["returned"]);
        match searched["unit"].as_str() {
            Some("session_hits" | "sessions") => assert!(begin["matched_sessions"].is_u64()),
            Some("memory_sections") => assert!(begin["matched_sections"].is_u64()),
            _ => {}
        }
        // Rule: docs/formats.md `next_command`.
        let ways = [&end["next_command"], &end["advice"]];
        let ways = ways.iter().filter(|way| way.is_string()).count();
        assert_eq!(usize::from(begin["more"] == true), ways);
        let explained = ways > 0 || end["incomplete"].is_array();
        assert_eq!(end["complete"], !explained, "{end}");
    }
    let ends = |v: &&Value| v["type"] == "end";
    assert_eq!(records.iter().filter(ends).count(), 1);
    assert!(records.iter().all(|v| v["type"].is_string()));
    if searched["unit"] == "session_hits" {
        let hits: usize = (records.iter().filter(|v| v["type"] == "session"))
            .map(|v| v["hits"].as_array().unwrap().len())
            .sum();
        assert_eq!(searched["records"], hits);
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
    Ok(search(db, query, filters, limit)?
        .sessions
        .into_iter()
        .flat_map(|s| s.hits)
        .collect())
}

/// A search with the room of a JSON page and two seconds.
pub fn search(
    db: &mut rusqlite::Connection,
    query: &str,
    filters: &Filters,
    limit: usize,
) -> anyhow::Result<query::SearchPage> {
    let budget = std::time::Duration::from_secs(2);
    query::search(db, &Terms::parse(query)?, filters, limit, ROOM, budget)
}

pub const ROOM: Room = Room {
    format: Format::Json,
    bytes: PAGE_BYTES,
};

/// The first page of what `show TARGET` reads.
pub fn show(db: &rusqlite::Connection, target: &str) -> anyhow::Result<Reading> {
    let ask = Ask {
        targets: vec![target.to_owned()],
        ..Ask::default()
    };
    query::show(db, &ask, ROOM)
}

/// A record as `show --raw` prints it.
#[derive(Debug)]
pub struct Shown {
    pub reference: String,
    pub line_no: i64,
    pub role: String,
    /// Its JSON text, or why it cannot be read.
    pub text: String,
}

/// The records that `show TARGET --raw --around N` reads, on one page.
pub fn records(
    db: &rusqlite::Connection,
    target: &str,
    around: usize,
) -> anyhow::Result<(Vec<Shown>, query::Coverage)> {
    let ask = Ask {
        targets: vec![target.to_owned()],
        raw: true,
        around,
        ..Ask::default()
    };
    let room = Room {
        bytes: usize::MAX,
        ..ROOM
    };
    let reading = query::show(db, &ask, room)?;
    let texts = texts(&reading);
    let raws = reading.blocks.iter().filter_map(|block| match block {
        Block::Raw(raw) => Some(raw),
        _ => None,
    });
    let shown = raws.zip(texts).map(|(raw, text)| Shown {
        reference: raw.reference.clone(),
        line_no: raw.line_no,
        role: raw.role.clone(),
        text,
    });
    Ok((shown.collect(), reading.coverage))
}

/// The texts of what `show` read, without its heads.
pub fn texts(reading: &Reading) -> Vec<String> {
    (reading.blocks.iter())
        .filter_map(|block| match block {
            Block::Event(event) => Some(event.text.clone()),
            Block::Raw(raw) => Some(match &raw.body {
                query::Body::Record(record) => record.to_string(),
                query::Body::Part(text) | query::Body::Unavailable(text) => text.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// A conversation that fits one page, as its status and its printed parts.
/// Whatever fits a smaller first page, the second goes on right behind it and
/// starts with what had no room.
pub fn conversation_pages(store: &Store, target: &str) -> (String, Vec<String>) {
    let read = |bytes: usize, from: Option<i64>| {
        let ask = Ask {
            targets: vec![target.to_owned()],
            from,
            ..Ask::default()
        };
        let format = Format::Text;
        let reading = query::show(&store.db, &ask, Room { format, bytes }).unwrap();
        let parts: Vec<String> = reading.blocks.iter().map(|b| format.render(b)).collect();
        (reading, parts)
    };
    let size = |parts: &[String]| parts.iter().map(String::len).sum::<usize>();
    let (whole, parts) = read(PAGE_BYTES, None);
    assert!(whole.next.is_none());
    for bytes in size(&parts[..2])..size(&parts) {
        let (first, mut shown) = read(bytes, None);
        let from = first.next.unwrap().from;
        let line = format!(":{}", from.unwrap());
        let (_, rest) = read(PAGE_BYTES, from);
        // The parts that the line starts, up to one of another line.
        let unit = (rest[1..].iter())
            .position(|part| !part.starts_with(&line))
            .unwrap_or(rest.len() - 1);
        assert!(unit > 0 && size(&shown) + size(&rest[1..=unit]) > bytes);
        shown.extend_from_slice(&rest[1..]);
        assert_eq!(shown, parts, "{bytes}");
    }
    (whole.here, parts)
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
        ("t.path,e.line_no,e.ordinal,x.text,x.truncated".into(), of_event("events_text_base")),
        ("x.text".into(), "long_texts x".into()),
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

/// The indexed text of a search hit's event, of which the hit shows an excerpt.
pub fn stored(db: &rusqlite::Connection, hit: &query::Hit) -> String {
    db.query_row(
        "SELECT text FROM events_text_base WHERE event_id=?",
        [hit.event_id],
        |r| r.get(0),
    )
    .unwrap()
}

pub fn withheld_output() -> String {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/output-prefix.json")).unwrap();
    let mut record = fixture[0]["record"].clone();
    record["message"]["content"][0]["content"] =
        serde_json::json!(format!("{} failure at end", "x".repeat(2049)));
    record.to_string() + "\n"
}

/// Adds `count` records with one event each to transcript 1, from line 101 on,
/// as large as a history where they must not be read. They repeat its first
/// record and have the time `ts`.
pub fn bulk(store: &Store, count: u32, ts: &str) {
    store
        .db
        .execute_batch(&format!(
            "CREATE TEMP TABLE bulk AS WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<{count}) SELECT i+100 AS line FROM n;
             INSERT INTO records SELECT 1,line,unixepoch('{ts}')*1000,byte_off,byte_len,digest FROM temp.bulk JOIN records ON transcript_id=1 AND line_no=1;
             INSERT INTO event_rows(transcript_id,line_no,ordinal,ts,role,kind,ok_source,canonical)
              SELECT 1,line,0,'{ts}',role,kind,ok_source,1 FROM temp.bulk JOIN event_rows ON transcript_id=1 AND line_no=1 AND ordinal=0;"
        ))
        .unwrap();
}
