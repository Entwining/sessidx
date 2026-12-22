use crate::common::three_agents;
use crate::common::{indexed, indexed_files, serial, sessidx, snapshot, stream};
use sessidx::adapters::Adapter;
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::discovery::RootKind;
use sessidx::{
    discovery::Root,
    query::{self, Filters},
    store::Store,
};
use std::{fs, time::Duration};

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
            use std::io::Write;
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
            "太长",
            &sessidx::query::Filters::default(),
            20,
            std::time::Duration::from_secs(2),
        )
        .unwrap()
        .sessions;
        assert_eq!(matches.len(), usize::from(data.contains("太长")));
        let raw = fs::read(&path).unwrap();
        let ranges: Vec<(usize, usize, usize)> = store
            .db
            .prepare("SELECT line_no,byte_off,byte_len FROM events")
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

#[test]
fn same_size_rewrite_with_preserved_mtime_equals_clean_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("one.jsonl");
    let data = format!(
        "{}\n",
        serde_json::json!({"a_padding":"x".repeat(5000),"type":"message","message":{"role":"user","content":"oldword"}})
    );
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
    use std::io::Write;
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
    let kind_source: String = store
        .db
        .query_row("SELECT session_kind_source FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kind_source, "none");
}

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
    assert_eq!(
        busy.missing_roots,
        [format!("pi={}", absent.path.display())]
    );
    assert_eq!(
        busy.unchecked_roots[0].root,
        format!("claude={}", unchecked.path.display())
    );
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
    assert_eq!(
        missing.missing_roots,
        [format!("pi={}", roots[0].path.join("absent").display())]
    );
    assert!(!missing.stale);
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
        c.continuation,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(!next.is_empty());
    assert!(next.iter().all(|h| h.event_id > hits[0].event_id));
}

#[test]
fn a_missing_root_is_stale_only_when_it_held_indexed_files() {
    let (dir, mut store, roots) = indexed(&CODEX, include_str!("../fixtures/codex.jsonl"));
    fs::rename(&roots[0].path, dir.path().join("moved")).unwrap();
    let missing = store.refresh(&roots, false, None).unwrap();
    assert_eq!(
        missing.missing_roots,
        [format!("codex={}", roots[0].path.display())]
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
}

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
    let claude = format!("claude={}", dir.path().join(".claude/projects").display());
    let pi = format!("pi={}", dir.path().join(".pi/agent/sessions").display());
    let shell = format!(
        "shell={}",
        dir.path().join(".local/state/zsh/commands.tsv").display()
    );
    let index = run(&["index"], 0);
    assert_eq!(
        index[0]["missing_roots"],
        serde_json::json!([claude, format!("codex={}", archived.display()), pi, shell])
    );
    assert_eq!(index[0]["stale"], false);
    let before = run(&["show", "codex-fixture"], 0).len();
    let moved = archived.join("rollout.jsonl");
    fs::create_dir_all(&archived).unwrap();
    fs::rename(sessions.join("rollout.jsonl"), &moved).unwrap();
    let index = run(&["index"], 0);
    assert_eq!(
        index[0]["missing_roots"],
        serde_json::json!([claude, pi, shell])
    );
    let shown = run(&["show", "codex-fixture"], 0);
    assert_eq!(shown.len(), before);
    for record in shown.iter().filter(|r| r["type"] == "record") {
        assert_eq!(record["path"], moved.to_str().unwrap());
    }
    let files = run(&["sql", "SELECT path FROM files"], 0);
    let paths: Vec<_> = files.iter().filter(|r| r["type"] == "row").collect();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0]["data"]["path"], moved.to_str().unwrap());
}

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
            "SELECT f.agent,s.agent||'/'||s.session_id FROM files f JOIN sessions s ON s.file_id=f.id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((files.as_str(), sessions.as_str()), ("pi", "pi/pi-fixture"));
}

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
            let (pages, span): (i64, i64) = store
                .db
                .query_row(
                    "SELECT count(*),max(pageno)-min(pageno)+1 FROM dbstat WHERE name=?1 AND pageno<>(SELECT rootpage FROM sqlite_schema WHERE name=?1)",
                    [table],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert!(pages > 10, "{table}: {pages} pages");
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
    // Once most of the index is new since the last compaction, it compacts.
    write(40..60);
    store.refresh(&roots, false, None).unwrap();
    assert!(compacted(&store));
}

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
              (SELECT e.id FROM event_rows e JOIN files f ON f.id=e.file_id WHERE f.path LIKE '%/a.jsonl');",
        )
        .unwrap();
    let file_id = |store: &Store, name: &str| -> i64 {
        store
            .db
            .query_row(
                "SELECT id FROM files WHERE path LIKE '%/' || ?",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    };
    let earlier = file_id(&store, "a.jsonl");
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
    assert!(file_id(&store, "a.jsonl") > earlier);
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
             UPDATE files SET mtime='1000:0:1000:0' WHERE path LIKE '%/a.jsonl';
             UPDATE files SET mtime='1500:0:1500:0' WHERE path LIKE '%/c.jsonl';
             UPDATE files SET mtime='2000:0:2000:0' WHERE path LIKE '%/d.jsonl';",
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
    use std::os::unix::fs::PermissionsExt;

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
    let discovered = sessidx::discovery::files(&roots).unwrap();
    assert_eq!(discovered.files.len(), 1);
    assert_eq!(discovered.files[0].source, RootKind::Agent(&CLAUDE));

    let db = dir.path().join("index.db");
    let mut store = Store::open(&db).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let agent: String = store
        .db
        .query_row("SELECT agent FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(agent, "claude");

    // An unreadable directory root fails discovery rather than falling into
    // the NotADirectory file-root branch and silently dropping its contents.
    let unreadable = dir.path().join("unreadable");
    fs::create_dir(&unreadable).unwrap();
    fs::write(unreadable.join("hidden.jsonl"), &session).unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let err = sessidx::discovery::files(&[Root {
        source: RootKind::Agent(&CLAUDE),
        path: unreadable.clone(),
    }]);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        err.is_err(),
        "unreadable root should error during discovery"
    );
}

#[test]
fn a_raised_adapter_version_reads_that_agents_transcripts_again() {
    static RAISED: Adapter = Adapter {
        version: CODEX.version + 1,
        ..CODEX
    };
    let (_dir, mut store, mut roots) = three_agents();
    let rows = |store: &Store| -> Vec<(String, i64, i64)> {
        store.db.prepare("SELECT f.agent,f.parser,e.id FROM files f JOIN event_rows e ON e.file_id=f.id ORDER BY 1,3")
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
