//! Every adapter in the table over a store its own program wrote: one
//! directory per agent under `tests/fixtures/stores`, holding the program's
//! home in `store/`, what happened in `truth.json`, and how it was made in
//! `README.md`. `synthetic/`, a tree in the shape of a home, holds records
//! written by hand for what the store happens to lack and the agent can write.
//!
//! `truth.json` states what an index of the store has to hold, as a caller reads
//! it. `sessions` lists each session with its `id`, `parent`, `kind`, `cwd`, the
//! `first` and `last` time of its records, and `facts` in the order of the
//! records (`label` and `how` are for the reader of the file). A fact is one row,
//! with the columns that are not NULL:
//!
//! - a message: `{"role", "text", "model", "synthetic"}`, where `synthetic`
//!   marks the program's words in the user's role; any other event that is no
//!   call also states its `kind`;
//! - a call: `{"tool", "input", "ok", "results": [{"ok", "ok_source",
//!   "exit_code", "denied": [source]}]}`;
//! - a model request: `{"request": model, "uncached_input_tokens", ...}`;
//! - a failed request: `{"error": source, "status", "code"}`;
//! - a compaction: `{"compaction": trigger, "request": true, ...}`.
//!
//! `"copy": true` marks a row that repeats an earlier one. A long text of the
//! program, or one that holds an ID of its run, may be `{"has": fragment}`.
//! `absent` lists what was done and is not in the index, each with its `reason`.

use crate::common::search_hits;
use serde_json::{Value, json};
use sessidx::adapters::{ADAPTERS, Adapter, Find};
use sessidx::counting::RELATIONS;
use sessidx::discovery::{self, Root, RootKind};
use sessidx::query::Filters;
use sessidx::sources;
use sessidx::store::Store;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

// Rules: opencode_header, opencode_reply, opencode_usage, opencode_error_text, opencode_synthetic
// Rules: opencode_compaction, agy_call_identity, agy_background_end, agy_subagent_task
// Rules: agy_checkpoint, agy_record_time, agy_session_kind, copilot_agent_prompt
// Rules: copilot_result_outcome
#[test]
fn every_adapter_reads_its_own_store() {
    let stores = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stores");
    for adapter in ADAPTERS {
        read_store(adapter, &stores.join(adapter.name));
    }
}

fn read_store(adapter: &'static Adapter, made: &Path) {
    let name = adapter.name;
    let truth = fs::read_to_string(made.join("truth.json"))
        .unwrap_or_else(|_| panic!("no store for the {name} adapter in {}", made.display()));
    let truth: Value = serde_json::from_str(&truth).unwrap();
    let ids: BTreeSet<String> = (truth["sessions"].as_array().unwrap().iter())
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();

    // A copy of the program's home, so that the test can grow and delete it.
    let home = tempfile::tempdir().unwrap();
    copy(&made.join("store"), home.path());
    let roots: Vec<Root> = (discovery::defaults(home.path()).into_iter())
        .filter(|root| root.source == RootKind::Agent(adapter))
        .collect();
    let database = build_database(adapter, &roots);
    build_directories(adapter, &roots);
    let files = discovery::files(&roots, &Default::default()).unwrap().files;
    assert!(!files.is_empty(), "{name}");
    let logs: Vec<(PathBuf, String)> = files
        .iter()
        .filter(|_| database.is_none())
        .map(|f| (f.path.clone(), fs::read_to_string(&f.path).unwrap()))
        .collect();
    if let Some(db) = &database {
        db.execute_batch(
            "CREATE TEMP TABLE later AS SELECT * FROM session_message m WHERE seq>
            (SELECT max(seq)/2 FROM session_message WHERE session_id=m.session_id);
            DELETE FROM session_message WHERE id IN (SELECT id FROM later);",
        )
        .unwrap();
    }

    // The first half of every transcript, then the rest.
    for (path, whole) in &logs {
        let lines: Vec<&str> = whole.split_inclusive('\n').collect();
        fs::write(path, lines[..lines.len() / 2].concat()).unwrap();
    }
    let db = tempfile::tempdir().unwrap();
    let mut store = Store::open(&db.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let first_half = rows(&store);
    for (path, whole) in &logs {
        fs::write(path, whole).unwrap();
    }
    let new_lines: usize = if let Some(db) = &database {
        let added = db
            .execute("INSERT INTO session_message SELECT * FROM later", [])
            .unwrap();
        db.execute("UPDATE event_sequence SET seq=seq+1", [])
            .unwrap();
        added
    } else {
        (logs.iter())
            .map(|(_, whole)| whole.lines().count() - whole.lines().count() / 2)
            .sum()
    };
    // Let both directory listings and database stamps settle before measuring writes.
    std::thread::sleep(std::time::Duration::from_millis(25));
    let appended = store.refresh(&roots, false, None).unwrap();
    assert_eq!(appended.records, new_lines, "{name}");
    // The first half's rows stay as they were, under the same IDs.
    assert!(first_half.is_subset(&rows(&store)), "{name}");
    let all = events(&store);
    let mut at_once = Store::open(&db.path().join("at-once.db")).unwrap();
    at_once.refresh(&roots, false, None).unwrap();
    assert_eq!(all, events(&at_once), "{name}");

    let changes = |store: &Store| -> i64 {
        (store.db)
            .query_row("SELECT total_changes()", [], |r| r.get(0))
            .unwrap()
    };
    let written = changes(&store);
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(changes(&store), written, "{name}");

    assert_eq!(sessions(&store), ids, "{name}");
    assert_holds(&store, name, &truth);
    let (results, without_call): (i64, i64) = store
        .db
        .query_row(
            "SELECT count(*), count(*) FILTER (WHERE call_event_id IS NULL)
             FROM events WHERE kind='tool_result'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(results > 0, "{name}");
    assert_eq!(without_call, 0, "{name}");

    let main = truth["sessions"][0]["id"].as_str().unwrap();
    let hits = search_hits(&mut store.db, "kumquat", &Filters::default(), 50).unwrap();
    let hit = (hits.iter().find(|h| h.session_id == main))
        .unwrap_or_else(|| panic!("search does not find the {name} session"));
    let (shown, _) = crate::common::records(&store.db, &hit.reference, 0).unwrap();
    assert!(shown.iter().any(|h| h.reference == hit.reference), "{name}");

    drop(database);
    fs::remove_file(&files[0].path).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let left: i64 = store
        .db
        .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left as usize, files.len() - 1, "{name}");
    assert_eq!(sessions(&store).len(), files.len() - 1, "{name}");
    let remaining = events(&store);
    assert!(remaining.len() < all.len(), "{name}");
}

/// Every session `truth.json` lists holds its facts and nothing else.
fn assert_holds(store: &Store, agent: &str, truth: &Value) {
    for stated in truth["sessions"].as_array().unwrap() {
        let mut stated = stated.clone();
        let fields = stated.as_object_mut().unwrap();
        let label = fields.remove("label").unwrap();
        fields.remove("how");
        let id = fields["id"].as_str().unwrap().to_owned();
        let facts = fields.remove("facts").unwrap();
        let facts = facts.as_array().unwrap();
        let (session, held) = held(store, agent, &id);
        assert!(
            holds(&stated, &session),
            "{agent} {label}: truth.json states {stated}, the index {session}"
        );
        for at in 0..facts.len().max(held.len()) {
            let (stated, held) = (facts.get(at), held.get(at));
            assert!(
                stated.zip(held).is_some_and(|(s, h)| holds(s, h)),
                "{agent} {label}, fact {at}: truth.json states {stated:?}, the index {held:?}"
            );
        }
    }
}

/// Equality, but `{"has": fragment}` stands for a text that holds the fragment.
fn holds(stated: &Value, held: &Value) -> bool {
    match (stated, held) {
        (Value::Object(s), Value::String(h)) => {
            s.len() == 1 && s["has"].as_str().is_some_and(|part| h.contains(part))
        }
        (Value::Object(s), Value::Object(h)) => {
            s.len() == h.len() && s.iter().all(|(k, v)| h.get(k).is_some_and(|h| holds(v, h)))
        }
        (Value::Array(s), Value::Array(h)) => {
            s.len() == h.len() && s.iter().zip(h).all(|(s, h)| holds(s, h))
        }
        _ => stated == held,
    }
}

/// A session and its facts, read from the relations a caller reads.
fn held(store: &Store, agent: &str, id: &str) -> (Value, Vec<Value>) {
    let read = |sql: &str| -> Vec<Value> {
        let mut stmt = store.db.prepare(sql).unwrap();
        let rows = stmt.query_map([agent, id], |r| r.get::<_, String>(0));
        rows.unwrap()
            .map(|row| stated_columns(serde_json::from_str(&row.unwrap()).unwrap()))
            .collect()
    };
    let session = read(
        "SELECT json_object('id',session_id,'parent',parent_session_id,'kind',session_kind,'cwd',cwd,
           'first',min_ts,'last',max_ts)
         FROM sessions WHERE agent=?1 AND session_id=?2",
    );
    assert_eq!(session.len(), 1, "{agent} {id}");
    // The order of the records, and in one record its request first.
    let facts = read(
        "WITH facts(line_no,rank,ordinal,fact) AS (
         SELECT e.line_no,1,e.ordinal,json_object(
           'kind',iif(e.kind IN ('message','tool_call'),NULL,e.kind),
           'role',iif(e.kind='tool_call',NULL,e.role),
           'model',iif(e.role='user',NULL,e.model),
           'synthetic',iif(e.synthetic,json('true'),NULL),
           'tool',e.tool,
           'input',iif(e.kind='tool_call',json(e.text),NULL),
           'text',iif(e.kind='tool_call',NULL,e.text),
           'truncated',iif(e.text_truncated,json('true'),NULL),
           'ok',iif(e.ok IS NULL,NULL,json(iif(e.ok,'true','false'))),
           'copy',iif(e.canonical,NULL,json('true')),
           'results',iif(e.kind='tool_call',json((SELECT json_group_array(json_object(
               'ok',iif(r.ok IS NULL,NULL,json(iif(r.ok,'true','false'))),
               'ok_source',r.ok_source,'exit_code',r.exit_code,
               'denied',json((SELECT iif(count(*),json_group_array(d.source),NULL)
                 FROM denials d WHERE d.event_id=r.id))) ORDER BY r.line_no,r.ordinal)
             FROM events r WHERE r.call_event_id=e.id)),NULL))
         FROM events e WHERE e.agent=?1 AND e.session_id=?2
           AND (e.kind<>'tool_result' OR e.call_event_id IS NULL)
         UNION ALL
         SELECT q.line_no,0,0,json_object('request',q.model,'route',q.route,
           'uncached_input_tokens',q.uncached_input_tokens,'cache_read_tokens',q.cache_read_tokens,
           'cache_write_tokens',q.cache_write_tokens,'cache_write_5m_tokens',q.cache_write_5m_tokens,
           'cache_write_1h_tokens',q.cache_write_1h_tokens,'output_tokens',q.output_tokens,
           'reasoning_tokens',q.reasoning_tokens,
           'passes',json((SELECT iif(count(*),json_group_array(json_object('kind',p.kind,
               'model',p.model,'uncached_input_tokens',p.uncached_input_tokens,'cache_read_tokens',p.cache_read_tokens,
               'cache_write_tokens',p.cache_write_tokens,'output_tokens',p.output_tokens) ORDER BY p.pass),NULL)
             FROM request_passes p WHERE p.request_id=q.request_id AND p.kind IS NOT NULL)))
         FROM requests q WHERE q.agent=?1 AND q.session_id=?2
         UNION ALL
         SELECT line_no,2,0,json_object('error',source,'status',http_status,'code',code,
           'retry_attempt',retry_attempt,'route',route,'model',model)
         FROM request_errors WHERE agent=?1 AND session_id=?2
         UNION ALL
         SELECT line_no,3,0,json_object('compaction',trigger,'model',model,
           'tokens_before',tokens_before,'tokens_after',tokens_after,
           'request',iif(request_id IS NULL,NULL,json('true')))
         FROM compactions WHERE agent=?1 AND session_id=?2)
         SELECT fact FROM facts ORDER BY line_no,rank,ordinal",
    );
    (session.into_iter().next().unwrap(), facts)
}

/// A row without its NULL columns, as `truth.json` states it. The input of a
/// call is the agent's own and stays whole.
fn stated_columns(mut row: Value) -> Value {
    let fields = row.as_object_mut().unwrap();
    fields.retain(|_, v| !v.is_null() && *v != json!([]));
    for (key, value) in fields.iter_mut() {
        if let (true, Value::Array(items)) = (key == "results" || key == "passes", value) {
            for item in items {
                item.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            }
        }
    }
    row
}

fn build_database(adapter: &Adapter, roots: &[Root]) -> Option<rusqlite::Connection> {
    let Find::Database(source) = adapter.find else {
        return None;
    };
    let path = roots[0].path.join(source.file);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=OFF")
        .unwrap();
    db.execute_batch(&fs::read_to_string(path.with_extension("db.sql")).unwrap())
        .unwrap();
    Some(db)
}

/// The database of directories, which a store keeps as SQL text.
fn build_directories(adapter: &Adapter, roots: &[Root]) {
    if let Some(source) = adapter.directories {
        let path = roots[0].path.join(source.file);
        let text = fs::read_to_string(path.with_extension("db.sql")).unwrap();
        rusqlite::Connection::open(path)
            .unwrap()
            .execute_batch(&text)
            .unwrap();
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn sessions(store: &Store) -> BTreeSet<String> {
    let mut stmt = (store.db)
        .prepare("SELECT session_id FROM sessions")
        .unwrap();
    let ids = stmt.query_map([], |r| r.get(0)).unwrap();
    ids.map(Result::unwrap).collect()
}

/// Every event and model request with its row ID, without a call's `ok`,
/// which its results set as they arrive.
fn rows(store: &Store) -> BTreeSet<(i64, String)> {
    let mut stmt = (store.db)
        .prepare(
            "SELECT id,json_array(path,line_no,role,kind,model,tool,iif(kind='tool_call',NULL,ok),exit_code,text)
             FROM events UNION ALL
             SELECT request_id,json_array(path,line_no,model,route,uncached_input_tokens,output_tokens) FROM requests",
        )
        .unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    rows.map(Result::unwrap).collect()
}

/// [`rows`] without the IDs, which differ between indexes, in order and with
/// repeats.
fn events(store: &Store) -> Vec<String> {
    let mut events: Vec<String> = rows(store).into_iter().map(|(_, row)| row).collect();
    events.sort();
    events
}

/// What an agent's store, with the synthetic records laid over it for what the
/// store happens to lack, leaves empty in the public relations is what its
/// adapter lists in `not_recorded`, and nothing it fills is listed.
// Rules: not_recorded
#[test]
fn every_public_fact_is_filled_or_listed_never_both() {
    let stores = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stores");
    let mut wrong = Vec::new();
    for adapter in ADAPTERS {
        let name = adapter.name;
        let home = tempfile::tempdir().unwrap();
        copy(&stores.join(name).join("store"), home.path());
        let roots: Vec<Root> = (discovery::defaults(home.path()).into_iter())
            .filter(|root| root.source == RootKind::Agent(adapter))
            .collect();
        if let Some(db) = build_database(adapter, &roots) {
            db.execute(
                "UPDATE session_part SET data=json_set(data,'$.state.content',printf('%04096d',1))
                 WHERE type='tool'",
                [],
            )
            .unwrap();
        } else {
            copy(&stores.join(name).join("synthetic"), home.path());
        }
        build_directories(adapter, &roots);
        let db = tempfile::tempdir().unwrap();
        let mut store = Store::open(&db.path().join("index.db")).unwrap();
        store.refresh(&roots, false, None).unwrap();
        // The shell log is no agent's.
        for relation in RELATIONS.iter().filter(|r| **r != "typed_commands") {
            let columns: Vec<String> = (store.db)
                .prepare("SELECT name FROM pragma_table_info(?1)")
                .unwrap()
                .query_map([relation], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let filled: Vec<bool> = (columns.iter())
                .map(|column| {
                    // A flag says nothing where it only ever has its default.
                    let empty = if ["synthetic", "text_truncated"].contains(&column.as_str()) {
                        "0"
                    } else {
                        "'unknown'"
                    };
                    let sql = format!(
                        "SELECT EXISTS(SELECT 1 FROM {relation} WHERE {column} IS NOT NULL AND {column} IS NOT {empty})"
                    );
                    store.db.query_row(&sql, [], |r| r.get(0)).unwrap()
                })
                .collect();
            let read = columns.iter().map(|column| (*relation, column.as_str()));
            let listed = sources::not_recorded(read, |a| Ok(a.name == name)).unwrap();
            // A relation listed whole has no row at all.
            let whole = listed.contains_key(*relation);
            for (column, filled) in columns.iter().zip(filled) {
                let fact = format!("{relation}.{column}");
                let listed = whole || listed.contains_key(&fact);
                if filled == listed {
                    let how = if filled {
                        "filled and listed"
                    } else {
                        "neither"
                    };
                    wrong.push(format!("{name} {fact}: {how}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
