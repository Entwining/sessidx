//! Every adapter in the table over a store its own program wrote: one
//! directory per agent under `tests/fixtures/stores`, holding the program's
//! home in `store/`, what happened in `truth.json`, and how it was made in
//! `README.md`.

use crate::common::search_hits;
use serde_json::Value;
use sessidx::adapters::{ADAPTERS, Adapter};
use sessidx::discovery::{self, Root, RootKind};
use sessidx::query::{self, Filters};
use sessidx::store::Store;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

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
    let transcripts: Vec<(PathBuf, String)> = (discovery::files(&roots).unwrap().files.iter())
        .map(|f| (f.path.clone(), fs::read_to_string(&f.path).unwrap()))
        .collect();
    assert!(!transcripts.is_empty(), "{name}");

    // The first half of every transcript, then the rest.
    for (path, whole) in &transcripts {
        let lines: Vec<&str> = whole.split_inclusive('\n').collect();
        fs::write(path, lines[..lines.len() / 2].concat()).unwrap();
    }
    let db = tempfile::tempdir().unwrap();
    let mut store = Store::open(&db.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let first_half = rows(&store);
    for (path, whole) in &transcripts {
        fs::write(path, whole).unwrap();
    }
    let appended = store.refresh(&roots, false, None).unwrap();
    let new_lines: usize = (transcripts.iter())
        .map(|(_, whole)| whole.lines().count() - whole.lines().count() / 2)
        .sum();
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
    let (shown, _) = query::show(&store.db, &hit.reference, 0, 20, None).unwrap();
    assert!(shown.iter().any(|h| h.session_id == main), "{name}");

    let (deleted, _) = &transcripts[0];
    fs::remove_file(deleted).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let left: i64 = store
        .db
        .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left as usize, transcripts.len() - 1, "{name}");
    assert_eq!(sessions(&store).len(), transcripts.len() - 1, "{name}");
    let remaining = events(&store);
    assert!(remaining.len() < all.len(), "{name}");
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

/// Every event and model request with its row ID.
fn rows(store: &Store) -> BTreeSet<(i64, String)> {
    let mut stmt = (store.db)
        .prepare(
            "SELECT id,json_array(path,line_no,role,kind,model,tool,call_id,ok,exit_code,text)
             FROM events UNION ALL
             SELECT id,json_array(path,line_no,model,route,input,output) FROM requests",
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
