use crate::common::three_agents;
use crate::common::{indexed, indexed_files, serial, sessidx, snapshot, stream};
use sessidx::adapters::{Adapter, Find};
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::discovery::{Presence, RootKind};
use sessidx::sources::Status;
use sessidx::{
    discovery::Root,
    query::{self, Filters},
    store::Store,
};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};

#[test]
fn incremental_append_truncate_replace_equals_rebuild_and_exact_pointers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    let path = root.join("s.jsonl");
    let fixture = include_str!("../fixtures/codex.jsonl");
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root,
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    for (i, data) in [
        fixture.lines().take(2).collect::<Vec<_>>().join("\n") + "\n",
        fixture.into(),
        fixture.lines().take(3).collect::<Vec<_>>().join("\n") + "\n",
        fixture.replace("gpt-fixture", "gpt-replaced"),
    ]
    .into_iter()
    .enumerate()
    {
        if i == 1 {
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(
                    data.lines()
                        .skip(2)
                        .collect::<Vec<_>>()
                        .join("\n")
                        .as_bytes(),
                )
                .unwrap();
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"\n")
                .unwrap();
        } else if i == 3 {
            let replacement = path.with_extension("new");
            fs::write(&replacement, &data).unwrap();
            fs::rename(replacement, &path).unwrap();
        } else {
            fs::write(&path, &data).unwrap();
        }
        store.refresh(&roots, false, None).unwrap();
        let got = snapshot(&store);
        let mut clean = Store::open(&dir.path().join(format!("clean-{i}.db"))).unwrap();
        clean.refresh(&roots, true, None).unwrap();
        assert_eq!(got, snapshot(&clean));
        let matches = sessidx::query::search(
            &mut store.db,
            &query::Terms::parse("太长").unwrap(),
            &sessidx::query::Filters::default(),
            20,
            crate::common::ROOM,
            std::time::Duration::from_secs(2),
        )
        .unwrap()
        .sessions;
        assert_eq!(matches.len(), usize::from(data.contains("太长")));
        let raw = fs::read(&path).unwrap();
        let ranges: Vec<(usize, usize, usize)> = store
            .db
            .prepare("SELECT line_no,byte_off,byte_len FROM records")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (line, off, len) in ranges {
            assert_eq!(
                &raw[off..off + len],
                raw.split_inclusive(|b| *b == b'\n').nth(line - 1).unwrap()
            );
        }
    }
}

// Rules: ctime_invalidation
#[test]
fn same_size_rewrite_with_preserved_mtime_equals_clean_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("one.jsonl");
    let record = |word| {
        let record = serde_json::json!({"a_padding":"x".repeat(5000),"type":"message","message":{"role":"user","content":word}});
        format!("{record}\n")
    };
    let data = ["first", "oldword", "last"].map(record).concat();
    fs::write(&path, &data).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&PI),
        path: dir.path().into(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let replaced = data.replace("oldword", "newword");
    assert_eq!(data.len(), replaced.len());
    assert_eq!(&data.as_bytes()[..4096], &replaced.as_bytes()[..4096]);
    fs::write(&path, replaced).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    store.refresh(&roots, false, None).unwrap();
    let mut clean = Store::open(&dir.path().join("clean.db")).unwrap();
    clean.refresh(&roots, true, None).unwrap();
    assert_eq!(snapshot(&store), snapshot(&clean));
}

// Rules: deferred_tail
#[test]
fn partial_tail_is_deferred_without_staleness_and_resumes_once() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("one.jsonl");
    let first = "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"first\"}}\n";
    let tail = "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"second\"}}";
    fs::write(&path, format!("{first}{tail}")).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&PI),
        path: dir.path().into(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let r = store.refresh(&roots, false, None).unwrap();
    assert!(!r.stale);
    assert_eq!(r.deferred_tails, 1);
    assert_eq!(r.records, 1);
    assert!(r.continuation.is_none());
    let rows = stream(
        &sessidx(&serial, &store.path, &roots, &["index"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(rows[0]["type"], "index");
    assert_eq!(rows[0]["deferred_tails"], 1);
    assert_eq!(rows[0]["stale"], false);
    assert!(rows[0]["continuation"].is_null());
    assert_eq!(rows.last().unwrap()["complete"], true);
    let r = store.refresh(&roots, false, None).unwrap();
    assert_eq!(r.records, 0);
    assert_eq!(r.files_changed, 0);
    assert_eq!(r.deferred_tails, 1);
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let r = store.refresh(&roots, false, None).unwrap();
    assert_eq!(r.records, 1);
    assert_eq!(r.deferred_tails, 0);
    assert!(!r.stale);
    assert_eq!(
        store
            .db
            .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);
}

// Rules: continuation_location, missing_root_absent
#[test]
fn writer_lock_budget_missing_root_and_scan_cursor_are_visible() {
    let (_dir, mut store, roots) = indexed(
        &CODEX,
        &format!("{}{{unparsable\n", include_str!("../fixtures/codex.jsonl")),
    );
    let absent = Root {
        source: RootKind::Agent(&PI),
        path: roots[0].path.join("absent"),
    };
    // A lookup through a file fails without finding nothing.
    let unchecked = Root {
        source: RootKind::Agent(&CLAUDE),
        path: roots[0].path.join("session.jsonl/projects"),
    };
    let lock = store.lock(None).unwrap().unwrap();
    let busy = store
        .refresh(
            &[roots[0].clone(), absent.clone(), unchecked.clone()],
            false,
            Some(Duration::from_secs(2)),
        )
        .unwrap();
    assert!(busy.stale && busy.writer_busy);
    assert_eq!(busy.parse_errors, 1);
    // A path the caller did not give and that never held rows is not named.
    let sources: Vec<_> = busy.sources.iter().map(|s| (s.source, s.status)).collect();
    assert_eq!(sources, [("claude", Status::Unreadable)]);
    drop(lock);
    let location = roots[0].path.join("token=synthetic-location-key.jsonl");
    fs::rename(roots[0].path.join("session.jsonl"), &location).unwrap();
    let budget = store.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert!(budget.stale && budget.continuation.is_some());
    assert_eq!(budget.continuation.as_deref(), location.to_str());
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    let missing = store
        .refresh(
            &[Root {
                source: RootKind::Agent(&PI),
                path: roots[0].path.join("absent"),
            }],
            false,
            None,
        )
        .unwrap();
    assert!(missing.sources.is_empty() && !missing.stale);
    let filters = Filters {
        agent: vec![&CODEX],
        ..Filters::default()
    };
    let (hits, c) = query::scan(
        &mut store.db,
        ".",
        &filters,
        1,
        None,
        crate::common::ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(c.incomplete && c.continuation.is_some());
    let (next, _) = query::scan(
        &mut store.db,
        ".",
        &filters,
        20,
        c.continuation.as_ref(),
        crate::common::ROOM,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(!next.is_empty());
    assert!(next.iter().all(|h| h.line_no > hits[0].line_no));
}

// Rules: missing_root_indexed, missing_root_rebuild
#[test]
fn a_missing_root_is_stale_only_when_it_held_indexed_files() {
    let (dir, mut store, roots) = indexed(&CODEX, include_str!("../fixtures/codex.jsonl"));
    fs::rename(&roots[0].path, dir.path().join("moved")).unwrap();
    let missing = store.refresh(&roots, false, None).unwrap();
    let sources: Vec<_> = missing
        .sources
        .iter()
        .map(|s| (s.source, s.path.as_str(), s.status))
        .collect();
    assert_eq!(
        sources,
        [("codex", roots[0].path.to_str().unwrap(), Status::Missing)]
    );
    assert!(missing.stale);
    let files: i64 = store
        .db
        .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(files, 1);
    let refused = store.refresh(&roots, true, None).unwrap_err();
    assert!(format!("{refused:#}").contains("--root"), "{refused:#}");
    assert!(store.refresh(&roots, false, None).unwrap().stale);
    store.refresh(&[], true, None).unwrap();
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    store.refresh(&roots, true, None).unwrap();
}

// Rules: codex_archived_root
#[test]
fn an_archived_codex_thread_stays_findable_under_its_new_path() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let sessions = dir.path().join(".codex/sessions/2026/10/01");
    let archived = dir.path().join(".codex/archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("rollout.jsonl"),
        include_str!("../fixtures/codex.jsonl"),
    )
    .unwrap();
    let run =
        |args: &[&str], exit| stream(&sessidx(&serial, &db, &[], args).output().unwrap(), exit);
    let index = run(&["index"], 0);
    assert!(index[0].get("sources").is_none(), "{}", index[0]);
    assert_eq!(index[0]["stale"], false);
    let before = run(&["show", "codex-fixture"], 0).len();
    let moved = archived.join("rollout.jsonl");
    fs::create_dir_all(&archived).unwrap();
    fs::rename(sessions.join("rollout.jsonl"), &moved).unwrap();
    let index = run(&["index"], 0);
    assert!(index[0].get("sources").is_none(), "{}", index[0]);
    let shown = run(&["show", "codex-fixture"], 0);
    assert_eq!(shown.len(), before);
    for record in shown.iter().filter(|r| r["type"] == "record") {
        assert_eq!(record["path"], moved.to_str().unwrap());
    }
    let files = run(&["sql", "SELECT path FROM files"], 0);
    let paths: Vec<_> = files
        .iter()
        .filter(|r| r.get("sessidx").is_none())
        .collect();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0]["path"], moved.to_str().unwrap());
}

// Rules: agent_identity
#[test]
fn a_path_reindexed_under_another_agent_is_parsed_again() {
    let (_dir, mut store, roots) = indexed(&CLAUDE, include_str!("../fixtures/pi.jsonl"));
    let pi = [Root {
        source: RootKind::Agent(&PI),
        path: roots[0].path.clone(),
    }];
    assert_eq!(store.refresh(&pi, false, None).unwrap().files_changed, 1);
    let (files, sessions): (String, String) = store
        .db
        .query_row(
            "SELECT f.source,t.agent||'/'||t.session_id FROM files f JOIN transcripts t ON t.file_id=f.id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((files.as_str(), sessions.as_str()), ("pi", "pi/pi-fixture"));
}

// Rules: refresh_budget
#[test]
fn vanished_files_are_deleted_within_the_refresh_budget() {
    let line = r#"{"type":"user","uuid":"u1","sessionId":"a","message":{"role":"user","content":"hello"}}"#;
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("a", line), ("b", line)]);
    for session in ["a", "b"] {
        fs::remove_file(roots[0].path.join(format!("{session}.jsonl"))).unwrap();
    }
    let sessions = |store: &Store| -> i64 {
        store
            .db
            .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
            .unwrap()
    };
    let budget = store.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert!(budget.stale);
    assert_eq!(
        budget.continuation.as_deref(),
        roots[0].path.join("a.jsonl").to_str()
    );
    assert_eq!(sessions(&store), 2);
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    assert_eq!(sessions(&store), 0);
}

// Rules: index_compaction
#[test]
fn an_index_that_wrote_most_records_stores_each_table_contiguously() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    let write = |files: std::ops::Range<usize>| {
        for file in files {
            let lines: String = (0..100)
                .map(|i| {
                    format!(
                        "{}\n",
                        serde_json::json!({"type":"user","uuid":format!("u{file}-{i}"),"sessionId":format!("s{file}"),"message":{"role":"user","content":format!("message {i} of transcript {file} with some words to index")}})
                    )
                })
                .collect();
            fs::write(root.join(format!("s{file}.jsonl")), lines).unwrap();
        }
    };
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: root.clone(),
    }];
    // Each b-tree's root page is allocated when its schema is created, before
    // any data; its other pages follow one another.
    let compacted = |store: &Store| {
        ["event_rows", "event_texts"].map(|table| {
            let (pages, span, bytes): (i64, i64, i64) = store
                .db
                .query_row(
                    "SELECT count(*),max(pageno)-min(pageno)+1,sum(pgsize) FROM dbstat WHERE name=?1 AND pageno<>(SELECT rootpage FROM sqlite_schema WHERE name=?1)",
                    [table],
                    |r| r.try_into(),
                )
                .unwrap();
            assert!(bytes > 40_960, "{table}: {bytes} bytes");
            pages == span
        }) == [true, true]
    };
    write(0..20);
    for (step, full) in [("rebuild", true), ("first index", false)] {
        let mut store = Store::open(&dir.path().join(format!("{step}.db"))).unwrap();
        store.refresh(&roots, full, None).unwrap();
        assert!(compacted(&store), "{step}");
    }
    let mut store = Store::open(&dir.path().join("first index.db")).unwrap();
    // New transcripts holding half the index leave the rest as it was.
    write(20..40);
    store.refresh(&roots, false, None).unwrap();
    assert!(!compacted(&store));
    // Once most of the index is new since the last compaction, a refresh
    // before a query leaves compacting to the next `index`.
    write(40..60);
    let query = store
        .refresh(&roots, false, Some(Duration::from_secs(60)))
        .unwrap();
    assert_eq!(query.files_changed, 20);
    assert!(!compacted(&store));
    store.refresh(&roots, false, None).unwrap();
    assert!(compacted(&store));
}

// Rules: parser_version
#[test]
fn files_another_parser_indexed_are_reindexed_after_new_records() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    let fixture = include_str!("../fixtures/codex.jsonl");
    fs::write(root.join("a.jsonl"), fixture).unwrap();
    // Unchanged and indexed by this parser, so never reindexed.
    fs::write(root.join("d.jsonl"), fixture).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root.clone(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    // Rows of `a.jsonl` as an earlier parser wrote them.
    store
        .db
        .execute_batch(
            "UPDATE files SET parser=parser-1 WHERE path LIKE '%/a.jsonl';
             UPDATE event_texts SET text='earlier parse' WHERE event_id IN
              (SELECT e.id FROM event_rows e JOIN transcripts t ON t.id=e.transcript_id WHERE t.path LIKE '%/a.jsonl');",
        )
        .unwrap();
    fs::write(root.join("c.jsonl"), fixture).unwrap();
    // A spent budget stops at the first file it would index: the new
    // transcript, though the earlier parse sorts first.
    let spent = store.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert_eq!(
        spent.continuation,
        Some(root.join("c.jsonl").to_string_lossy().into_owned())
    );
    let report = store.refresh(&roots, false, None).unwrap();
    assert_eq!((report.files_changed, report.continuation), (2, None));
    let rows = |sql: &str| -> i64 { store.db.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        rows("SELECT count(*) FROM event_texts WHERE text='earlier parse'"),
        0
    );
    assert_eq!(
        rows(&format!(
            "SELECT count(*) FROM files WHERE parser<>{}",
            RootKind::Agent(&CODEX).version()
        )),
        0
    );
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);

    // Upgrade case: every existing file has an older parser version (none at
    // current PARSER_VERSION), with a new file `z.jsonl` that sorts last and
    // two stale files where `d.jsonl` has a newer mtime than `a.jsonl`.
    store
        .db
        .execute_batch(
            "UPDATE files SET parser=parser-1;
             UPDATE files SET stamp='1000:0:1000:0' WHERE path LIKE '%/a.jsonl';
             UPDATE files SET stamp='1500:0:1500:0' WHERE path LIKE '%/c.jsonl';
             UPDATE files SET stamp='2000:0:2000:0' WHERE path LIKE '%/d.jsonl';",
        )
        .unwrap();
    fs::write(root.join("z.jsonl"), fixture).unwrap();
    let spent_upgrade = store.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert_eq!(
        spent_upgrade.continuation,
        Some(root.join("z.jsonl").to_string_lossy().into_owned())
    );
    // Remove `z.jsonl` so only stale-parser files remain: the most recently
    // modified (`d.jsonl`, mtime 2000) is queued before `a.jsonl` (mtime 1000).
    fs::remove_file(root.join("z.jsonl")).unwrap();
    let spent_stale = store.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert_eq!(
        spent_stale.continuation,
        Some(root.join("d.jsonl").to_string_lossy().into_owned())
    );
}

#[test]
fn overlapping_roots_preserve_first_root_agent_and_skip_non_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let outer = dir.path().join("outer");
    // Nine subdirectories exceed WALK_WORKERS (8), so `outer` defers its
    // subdirectories to the worker pool while the second root discovers the
    // overlapping subdirectory directly on the main thread.
    for i in 0..9 {
        fs::create_dir_all(outer.join(format!("sub-{i}"))).unwrap();
    }
    let inner = outer.join("sub-4");
    let session = serde_json::json!({
        "type": "user",
        "uuid": "ov-1",
        "sessionId": "overlap-sess",
        "timestamp": "2026-10-01T00:00:00Z",
        "message": {"role": "user", "content": "overlap hello"}
    })
    .to_string()
        + "\n";
    fs::write(inner.join("session.jsonl"), &session).unwrap();
    fs::write(inner.join("notes.txt"), "ignored\n").unwrap();
    let roots = [
        Root {
            source: RootKind::Agent(&CLAUDE),
            path: outer,
        },
        Root {
            source: RootKind::Agent(&CODEX),
            path: inner,
        },
    ];
    let discovered = sessidx::discovery::files(&roots, &Default::default()).unwrap();
    assert_eq!(discovered.files.len(), 1);
    assert_eq!(discovered.files[0].source, RootKind::Agent(&CLAUDE));

    let db = dir.path().join("index.db");
    let mut store = Store::open(&db).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let agent: String = store
        .db
        .query_row("SELECT source FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(agent, "claude");

    // An unreadable directory root is reported as unchecked rather than falling
    // into the NotADirectory file-root branch and silently dropping its
    // contents.
    let unreadable = dir.path().join("unreadable");
    fs::create_dir(&unreadable).unwrap();
    fs::write(unreadable.join("hidden.jsonl"), &session).unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let found = sessidx::discovery::files(
        &[Root {
            source: RootKind::Agent(&CLAUDE),
            path: unreadable.clone(),
        }],
        &Default::default(),
    );
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        found.unwrap().presence[..],
        [Presence::Unchecked(_)]
    ));
}

// Rules: adapter_version
#[test]
fn a_raised_adapter_version_reads_that_agents_transcripts_again() {
    static RAISED: Adapter = Adapter {
        version: CODEX.version + 1,
        ..CODEX
    };
    let (_dir, mut store, mut roots) = three_agents();
    let rows = |store: &Store| -> Vec<(String, i64, i64)> {
        store.db.prepare("SELECT t.agent,f.parser,e.id FROM files f JOIN transcripts t ON t.file_id=f.id JOIN event_rows e ON e.transcript_id=t.id ORDER BY 1,3")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before = rows(&store);
    for (agent, parser, _) in &before {
        let version = RootKind::named(agent).unwrap().version();
        assert_eq!(*parser, version, "{agent}");
    }
    for root in &mut roots {
        if root.source.name() == CODEX.name {
            root.source = RootKind::Agent(&RAISED);
        }
    }
    let report = store.refresh(&roots, false, None).unwrap();
    assert_eq!(report.files_changed, 1);
    let after = rows(&store);
    let of = |rows: &[(String, i64, i64)], codex: bool| -> Vec<(String, i64, i64)> {
        rows.iter()
            .filter(|r| (r.0 == CODEX.name) == codex)
            .cloned()
            .collect()
    };
    assert_eq!(of(&after, false), of(&before, false));
    let (old, new) = (of(&before, true), of(&after, true));
    assert_eq!(new.len(), old.len());
    for (old, new) in old.iter().zip(&new) {
        assert_eq!(new.1, old.1 + 1);
        assert_ne!(new.2, old.2);
    }
}

/// A Claude Code log of one message per word, a second apart.
pub fn log(words: &[&str]) -> String {
    words
        .iter()
        .enumerate()
        .map(|(i, word)| format!("{}\n", serde_json::json!({"type":"user","uuid":word,"sessionId":"session","timestamp":format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60),"message":{"role":"user","content":word}})))
        .collect()
}

/// Puts a log in the place of the one at `path`, as agents rewrite theirs.
fn replace(path: &Path, log: &str) {
    let new = path.with_extension("new");
    fs::write(&new, log).unwrap();
    fs::rename(new, path).unwrap();
}

fn append(path: &Path, log: &str) {
    let mut file = fs::File::options().append(true).open(path).unwrap();
    file.write_all(log.as_bytes()).unwrap();
}

/// The text and the ID of each event, in order.
fn events(store: &Store) -> Vec<(String, i64)> {
    store
        .db
        .prepare("SELECT text,id FROM events ORDER BY transcript_id,line_no")
        .unwrap()
        .query_map([], |r| r.try_into())
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// Fails unless the index holds what one built now would.
pub fn assert_fresh(store: &Store, roots: &[Root]) {
    let dir = tempfile::tempdir().unwrap();
    let mut fresh = Store::open(&dir.path().join("fresh.db")).unwrap();
    fresh.refresh(roots, false, None).unwrap();
    assert_eq!(snapshot(store), snapshot(&fresh));
}

// Rules: record_comparison
#[test]
fn a_replaced_log_keeps_its_rows_up_to_the_first_difference() {
    let (_dir, mut store, roots) = indexed(&CLAUDE, &log(&["a", "b", "c", "d"]));
    let path = roots[0].path.join("session.jsonl");
    let first = events(&store);
    for (words, kept, written) in [
        // The same content in another file, then with more behind it.
        (&["a", "b", "c", "d"][..], 4, 0),
        (&["a", "b", "c", "d", "e"], 4, 1),
        (&["a", "b", "C", "d", "e"], 2, 3),
        // Longer, with the same first and last record as the one before.
        (&["a", "b", "c", "d", "e", "f"], 2, 4),
        (&["a", "b"], 2, 0),
        (&["A", "b"], 0, 2),
    ] {
        replace(&path, &log(words));
        let report = store.refresh(&roots, false, None).unwrap();
        assert_eq!((report.files_changed, report.records), (1, written));
        let now = events(&store);
        let texts: Vec<&str> = now.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(texts, words);
        assert_eq!(now[..kept], first[..kept], "{words:?}");
        assert_fresh(&store, &roots);
    }
}

// Rules: long_texts
#[test]
fn a_long_text_is_stored_once_while_an_event_has_it() {
    let text = |bytes: usize, end: &str| {
        let words = "long words ".repeat(bytes / 11 + 1);
        words[..bytes - end.len()].to_owned() + end
    };
    let (long, other, short) = (text(8193, "a"), text(8193, "b"), text(8192, "c"));
    let (long, other, short) = (long.as_str(), other.as_str(), short.as_str());
    let two = [short, long, long];
    let (_dir, mut store, roots) = indexed_files(
        &CLAUDE,
        &[("one", &log(&[long, other, short])), ("two", &log(&two))],
    );
    let path = |name: &str| roots[0].path.join(name);
    let stored = |store: &Store| -> Vec<String> {
        store
            .db
            .prepare("SELECT text FROM long_texts ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let check = |store: &Store, one: &[&str]| {
        let texts: Vec<String> = events(store).into_iter().map(|(text, _)| text).collect();
        assert!(texts == [one, &two].concat());
        assert!(stored(store) == [long, other]);
    };
    check(&store, &[long, other, short]);
    let found = "SELECT count(*) FROM fts WHERE fts MATCH 'long'";
    let found: i64 = store.db.query_row(found, [], |r| r.get(0)).unwrap();
    assert_eq!(found, 6);

    // The event that brought the text goes, and others still have it.
    replace(&path("one.jsonl"), &log(&[other]));
    store.refresh(&roots, false, None).unwrap();
    check(&store, &[other]);
    assert_fresh(&store, &roots);

    // Two texts of one digest stay two texts.
    store
        .db
        .execute(
            "UPDATE long_texts SET digest=(SELECT digest FROM long_texts WHERE text=?)",
            [other],
        )
        .unwrap();
    append(&path("one.jsonl"), &log(&[other]));
    store.refresh(&roots, false, None).unwrap();
    check(&store, &[other, other]);

    for name in ["one.jsonl", "two.jsonl"] {
        fs::remove_file(path(name)).unwrap();
    }
    store.refresh(&roots, false, None).unwrap();
    assert!(stored(&store).is_empty());
}

/// A log written again in place is longer than before when the refresh sees
/// it: Pi has changed the version in the header of an older one, or an agent
/// has cut its end off, and then appended to it.
#[test]
fn a_log_rewritten_in_place_before_it_grew_is_compared_from_the_start() {
    let log = |version: u8, words: &[&str]| -> String {
        let header = serde_json::json!({"type":"session","version":version,"id":"session","timestamp":"2026-10-01T00:00:00Z","cwd":"/synthetic"});
        let messages = words
            .iter()
            .map(|word| serde_json::json!({"type":"message","id":word,"timestamp":"2026-10-01T00:00:01Z","message":{"role":"user","content":word}}));
        [header]
            .into_iter()
            .chain(messages)
            .map(|record| format!("{record}\n"))
            .collect()
    };
    for (version, words, written) in [(3, ["a", "b", "c"], 4), (2, ["a", "B", "c"], 2)] {
        let (_dir, mut store, roots) = indexed(&PI, &log(2, &["a", "b"]));
        fs::write(roots[0].path.join("session.jsonl"), log(version, &words)).unwrap();
        let report = store.refresh(&roots, false, None).unwrap();
        assert_eq!(report.records, written);
        let replaced: i64 = store
            .db
            .query_row("SELECT last_line FROM index_changes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(replaced, 3);
        assert_fresh(&store, &roots);
    }
}

#[test]
fn a_log_that_grows_while_it_is_read_is_read_on_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    fs::write(&path, log(&["a", "b"])).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: path.clone(),
    }];
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    // The agent writes a record and half of the next one while the first is
    // being stored, after the refresh has looked at the log.
    let (third, fourth) = (log(&["c"]), log(&["d"]));
    let (half, rest) = fourth.split_at(20);
    let mut written = Some(third + half);
    let grown = path.clone();
    store
        .db
        .update_hook(Some(move |_, _: &str, table: &str, _| {
            if table == "event_rows"
                && let Some(records) = written.take()
            {
                append(&grown, &records);
            }
        }))
        .unwrap();
    for (records, deferred) in [(2, 0), (1, 1), (1, 0)] {
        let report = store.refresh(&roots, false, None).unwrap();
        assert_eq!((report.records, report.deferred_tails), (records, deferred));
        if deferred == 1 {
            append(&path, rest);
        }
    }
    assert_fresh(&store, &roots);
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);
}

/// An agent archives a log after a refresh has listed it, before the refresh
/// opens it.
#[test]
fn a_log_that_moves_before_it_is_opened_keeps_its_rows_until_it_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let roots = ["archive", "live"].map(|name| {
        let path = dir.path().join(name);
        fs::create_dir(&path).unwrap();
        Root {
            source: RootKind::Agent(&CLAUDE),
            path,
        }
    });
    let [archive, live] = [&roots[0].path, &roots[1].path];
    let path = live.join("second.jsonl");
    fs::write(&path, log(&["a"])).unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    store.refresh(&roots, false, None).unwrap();
    append(&path, &log(&["b"]));
    for name in ["first", "third"] {
        fs::write(live.join(name).with_extension("jsonl"), log(&[name])).unwrap();
    }
    // The first write of the refresh is for the first log.
    let mut moved = Some((path.clone(), archive.join("second.jsonl")));
    store
        .db
        .update_hook(Some(move |_, _: &str, _: &str, _| {
            if let Some((from, to)) = moved.take() {
                fs::rename(from, to).unwrap();
            }
        }))
        .unwrap();
    let report = store.refresh(&roots, false, None).unwrap();
    assert!(report.stale);
    assert_eq!(report.continuation.as_deref(), path.to_str());
    let texts: Vec<String> = events(&store).into_iter().map(|(text, _)| text).collect();
    assert_eq!(texts, ["a", "first", "third"]);
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    assert_fresh(&store, &roots);
}

/// An agent moves a log when a walk has read the directory it goes to and not
/// yet the one it leaves.
// Rules: moved_log
#[test]
fn a_log_is_gone_only_when_two_walks_do_not_list_it() {
    static MOVES: Mutex<Vec<[PathBuf; 2]>> = Mutex::new(Vec::new());
    static CLOSES: AtomicBool = AtomicBool::new(false);
    // A walk comes to its one file between the roots before and after it.
    static BETWEEN: Adapter = Adapter {
        find: Find::Walk {
            not_session: |_| {
                if let Some([from, to]) = MOVES.lock().unwrap().pop() {
                    fs::rename(from, &to).unwrap();
                    if CLOSES.load(Ordering::Relaxed) {
                        let closed = fs::Permissions::from_mode(0o000);
                        fs::set_permissions(to.parent().unwrap(), closed).unwrap();
                    }
                }
                true
            },
        },
        ..CLAUDE
    };
    let dir = tempfile::tempdir().unwrap();
    let [archive, between, live, aside] = ["archive", "between", "live", "aside"].map(|name| {
        let root = dir.path().join(name);
        fs::create_dir(&root).unwrap();
        root.join("session.jsonl")
    });
    let deleted = live.with_file_name("deleted.jsonl");
    for path in [&between, &live, &deleted] {
        fs::write(path, log(&["a"])).unwrap();
    }
    let roots = |order: [&PathBuf; 2]| {
        [
            (&CLAUDE, order[0]),
            (&BETWEEN, &between),
            (&CLAUDE, order[1]),
        ]
        .map(|(agent, log)| Root {
            source: RootKind::Agent(agent),
            path: log.parent().unwrap().to_owned(),
        })
    };
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    store
        .refresh(&roots([&archive, &live]), false, None)
        .unwrap();
    fs::remove_file(deleted).unwrap();
    fs::write(live.with_file_name("new.jsonl"), log(&["b"])).unwrap();
    for (order, moves) in [
        ([&archive, &live], vec![[&live, &archive]]),
        ([&live, &archive], vec![[&archive, &live]]),
        // Back in its place for the second walk, whose move comes first here.
        ([&archive, &live], vec![[&aside, &live], [&live, &aside]]),
    ] {
        *MOVES.lock().unwrap() = moves
            .into_iter()
            .map(|places| places.map(Clone::clone))
            .collect();
        let roots = roots(order);
        assert!(!store.refresh(&roots, false, None).unwrap().stale);
        assert_fresh(&store, &roots);
    }
    // The second walk cannot read where the log went.
    CLOSES.store(true, Ordering::Relaxed);
    MOVES.lock().unwrap().push([live.clone(), archive.clone()]);
    let roots = roots([&archive, &live]);
    let report = store.refresh(&roots, false, None).unwrap();
    let readable = fs::Permissions::from_mode(0o700);
    fs::set_permissions(archive.parent().unwrap(), readable).unwrap();
    assert!(report.stale && report.incomplete());
    let kept: i64 = store
        .db
        .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 2);
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    assert_fresh(&store, &roots);
}

/// Time runs out in the comparison of a replaced log, while its parser reads
/// again the records that did not change.
#[test]
fn a_comparison_that_runs_out_of_time_goes_on_in_the_next_refresh() {
    const BUDGET: Duration = Duration::from_millis(500);
    static LEFT: AtomicI64 = AtomicI64::new(i64::MAX);
    static SLOW: Adapter = Adapter {
        record: |bytes| {
            if LEFT.fetch_sub(1, Ordering::Relaxed) == 1 {
                std::thread::sleep(BUDGET);
            }
            (CLAUDE.record)(bytes)
        },
        ..CLAUDE
    };
    // Its last record does not parse.
    let log = |words: &[&str]| log(words) + "broken\n";
    let old = ["a", "b", "c", "d", "e"];
    for (again, ids_kept) in [
        (None, 3),
        (Some(["a", "B", "c", "d", "e"]), 1),
        // What was indexed, whose end the comparison had not reached.
        (Some(old), 5),
    ] {
        let (_dir, mut store, roots) = indexed(&SLOW, &log(&old));
        let path = roots[0].path.join("session.jsonl");
        let before = events(&store);
        replace(&path, &log(&["a", "b", "c", "D", "e"]));
        LEFT.store(2, Ordering::Relaxed);
        let report = store.refresh(&roots, false, Some(BUDGET)).unwrap();
        assert!(report.stale);
        assert_eq!(report.continuation.as_deref(), path.to_str());
        // Nothing has changed yet but where reading stands, and with it how
        // many of the records read did not parse.
        assert_eq!((report.records, report.parse_errors), (0, 0));
        assert_eq!(events(&store), before);
        // The next refresh reads on, or compares again when the log is
        // another one by then.
        if let Some(words) = again {
            replace(&path, &log(&words));
        }
        let left = 100;
        LEFT.store(left, Ordering::Relaxed);
        let report = store.refresh(&roots, false, None).unwrap();
        assert_eq!((report.stale, report.parse_errors), (false, 1));
        let parsed = left - LEFT.swap(i64::MAX, Ordering::Relaxed);
        assert_eq!(parsed, if again.is_some() { 6 } else { 4 });
        assert_eq!(events(&store)[..ids_kept], before[..ids_kept]);
        assert_fresh(&store, &roots);
        // The same content in another file is compared without the parser.
        replace(&path, &fs::read_to_string(&path).unwrap());
        LEFT.store(left, Ordering::Relaxed);
        store.refresh(&roots, false, None).unwrap();
        assert_eq!(LEFT.swap(i64::MAX, Ordering::Relaxed), left);
    }
}

#[test]
fn a_refresh_works_on_what_changed_and_not_on_what_stayed() {
    let steps = |records: usize| -> [usize; 2] {
        let words: Vec<String> = (0..records).map(|i| format!("word{i}")).collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let (_dir, mut store, roots) = indexed(&CLAUDE, &log(&words));
        // A short log can finish indexing before its directory is old enough to cache.
        std::thread::sleep(Duration::from_millis(25));
        assert!(!store.refresh(&roots, false, None).unwrap().stale);
        // As many more sessions, as in a file that holds several.
        store
            .db
            .execute("WITH RECURSIVE n(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM n WHERE n<?) INSERT INTO transcripts(file_id,path,agent,session_id,session_kind) SELECT 1,n,'claude',n,'main' FROM n", [records])
            .unwrap();
        let path = roots[0].path.join("session.jsonl");
        let count = Arc::new(AtomicUsize::new(0));
        let counter = count.clone();
        store
            .db
            .progress_handler(
                1,
                Some(move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
        let mut work = |added| {
            count.store(0, Ordering::Relaxed);
            // As before a query: an unbudgeted refresh also maintains the index.
            let budget = Some(Duration::from_secs(60));
            let report = store.refresh(&roots, false, budget).unwrap();
            assert!(!report.stale);
            assert_eq!(report.records, added);
            count.load(Ordering::Relaxed)
        };
        let unchanged = work(0);
        append(&path, &log(&["appended"]));
        [unchanged, work(1)]
    };
    let (short, long) = (steps(20), steps(1000));
    assert_eq!(short, long);
}
