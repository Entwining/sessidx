use crate::common::{indexed, serial, sessidx, stream};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use sessidx::adapters::{CLAUDE, CODEX};
use sessidx::discovery::RootKind;
use sessidx::{
    discovery::Root,
    store::{SCHEMA_VERSION, Store},
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[test]
fn table_changes_raise_the_schema_version() {
    let tables = |schema: &str| {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(schema).unwrap();
        db.prepare("SELECT type,name,sql FROM sqlite_master WHERE type NOT IN ('view','index') UNION ALL SELECT 'user_version','',CAST(user_version AS TEXT) FROM pragma_user_version ORDER BY 1,2")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let path = format!(
        "{}/tests/fixtures/schema-v{SCHEMA_VERSION}.sql",
        env!("CARGO_MANIFEST_DIR")
    );
    let fixture = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    assert_eq!(
        tables(include_str!("../../src/schema.sql")),
        tables(&fixture)
    );
}

// Rules: schema_definitions
#[test]
fn changed_views_and_indexes_are_rebuilt_without_reindexing() {
    let (_dir, mut store, roots) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    let definitions = |store: &Store| {
        store
            .db
            .prepare("SELECT type,name,sql FROM sqlite_master WHERE type IN ('view','index') AND sql IS NOT NULL ORDER BY 1,2")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let file_ids = |store: &Store| {
        store
            .db
            .prepare("SELECT id FROM files ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let expected = definitions(&store);
    let indexed_ids = file_ids(&store);
    // Definitions as an earlier release created them, and a new transcript.
    store
        .db
        .execute_batch(
            "DROP VIEW denials; DROP VIEW commands; CREATE VIEW commands AS SELECT 1 AS id;
             DROP INDEX events_call; CREATE INDEX events_extra ON event_rows(model);",
        )
        .unwrap();
    let earlier = definitions(&store);
    fs::write(
        roots[0].path.join("other.jsonl"),
        include_str!("../fixtures/claude.jsonl"),
    )
    .unwrap();
    let report = store
        .refresh(&roots, false, Some(Duration::from_secs(60)))
        .unwrap();
    assert!(report.stale && report.continuation.is_some(), "{report:?}");
    assert_eq!(report.files_changed, 0);
    let is_view = |d: &&(String, String, String)| d.0 == "view";
    assert_eq!(
        definitions(&store)
            .iter()
            .filter(is_view)
            .collect::<Vec<_>>(),
        expected.iter().filter(is_view).collect::<Vec<_>>()
    );
    assert_eq!(
        definitions(&store)
            .iter()
            .filter(|d| !is_view(d))
            .collect::<Vec<_>>(),
        earlier.iter().filter(|d| !is_view(d)).collect::<Vec<_>>()
    );

    let report = store.refresh(&roots, false, None).unwrap();
    assert!(!report.stale, "{report:?}");
    assert_eq!(report.files_changed, 1);
    assert_eq!(definitions(&store), expected);
    assert_eq!(file_ids(&store)[..indexed_ids.len()], indexed_ids);
    let report = store
        .refresh(&roots, false, Some(Duration::from_secs(60)))
        .unwrap();
    assert!(!report.stale && report.files_changed == 0, "{report:?}");
}

const EARLIER: &str = "an earlier Sessidx wrote this index; run `sessidx index`. Rebuilding a long history can take minutes. If interrupted, run it again";

/// An index as schema `version` left it: a transcript at `held`, and a
/// megabyte that a replacement must not keep.
fn earlier_index(path: &Path, version: i64, held: &Path) {
    let schema = fs::read_to_string(format!(
        "{}/tests/fixtures/schema-v{version}.sql",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA ignore_check_constraints=1;")
        .unwrap();
    db.execute_batch(&schema).unwrap();
    let columns: Vec<(String, String)> = db
        .prepare("SELECT name,type FROM pragma_table_info('files') WHERE name<>'id'")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let values: Vec<String> = columns
        .iter()
        .map(|(name, kind)| match (name.as_str(), kind.as_str()) {
            ("path", _) => format!("'{}'", held.display()),
            ("state_json", _) => "hex(zeroblob(524288))".into(),
            ("pack_id", _) => "NULL".into(),
            (_, "INTEGER") => "0".into(),
            (_, "BLOB") => "x''".into(),
            _ => "''".into(),
        })
        .collect();
    let names: Vec<&str> = columns.iter().map(|(name, _)| name.as_str()).collect();
    db.execute_batch(&format!(
        "INSERT INTO files({}) VALUES({})",
        names.join(","),
        values.join(",")
    ))
    .unwrap();
}

/// Every row of every table, but the identity each index draws at random and
/// the directories, which are not stored right after a change, and every
/// definition.
fn contents(path: &Path) -> Vec<String> {
    let db = rusqlite::Connection::open(path).unwrap();
    let text = |sql: &str| -> Vec<String> {
        db.prepare(sql)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let mut all = text(
        "SELECT coalesce(sql,name) FROM sqlite_master UNION ALL SELECT CAST(user_version AS TEXT) FROM pragma_user_version ORDER BY 1",
    );
    for table in text(
        "SELECT name FROM pragma_table_list WHERE schema='main' AND type='table' AND name NOT LIKE 'sqlite_%' AND name NOT IN ('index_identity','listed_directories') ORDER BY 1",
    ) {
        let columns = text(&format!("SELECT name FROM pragma_table_info('{table}')"));
        let quoted: Vec<String> = columns.iter().map(|c| format!("quote(\"{c}\")")).collect();
        let rows = text(&format!(
            "SELECT {} FROM \"{table}\" ORDER BY 1",
            quoted.join("||'|'||")
        ));
        all.extend(rows.into_iter().map(|row| format!("{table}: {row}")));
    }
    all
}

/// The page size and the journal mode of an index.
fn layout(path: &Path) -> (i64, String) {
    let db = rusqlite::Connection::open(path).unwrap();
    let pragma = "SELECT page_size,journal_mode FROM pragma_page_size,pragma_journal_mode";
    db.query_row(pragma, [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

// Rules: schema_replacement, page_size
#[test]
fn index_replaces_an_earlier_schema_that_no_query_touches() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    let transcript = root.join("one.jsonl");
    fs::write(&transcript, include_str!("../fixtures/codex.jsonl")).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root,
    }];
    let run = |db: &Path, args: &[&str], exit: i32| {
        let out = sessidx(&serial, db, &roots, args).output().unwrap();
        assert!(out.stderr.is_empty());
        stream(&out, exit)
    };
    let fresh = dir.path().join("fresh.db");
    run(&fresh, &["index"], 0);
    assert_eq!(layout(&fresh), (16384, "wal".into()));
    for version in 1..SCHEMA_VERSION {
        let old = dir.path().join(format!("v{version}.db"));
        earlier_index(&old, version, &transcript);
        let before = fs::read(&old).unwrap();
        let error =
            format!("{EARLIER}; give `sessidx index` the same --db, --root as this command");
        for args in [
            &["search", "needle"][..],
            &["grep", "needle", "--agent", "codex"],
            &["show", "none"],
            &["count", "failures"],
            &["sql", "SELECT 1"],
            &["doctor"],
        ] {
            let rows = run(&old, args, 2);
            assert_eq!(rows.len(), 1, "v{version} {args:?}");
            assert_eq!(rows[0]["error"], error.as_str(), "v{version} {args:?}");
        }
        assert!(fs::read(&old).unwrap() == before, "v{version}");
        run(&old, &["index"], 0);
        assert_eq!(contents(&old), contents(&fresh), "v{version}");
        assert_eq!(layout(&old), layout(&fresh), "v{version}");
        assert_eq!(
            fs::metadata(&old).unwrap().len(),
            fs::metadata(&fresh).unwrap().len(),
            "v{version}"
        );
    }
}

#[test]
fn an_earlier_index_is_kept_while_a_root_it_held_is_unverified() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("locked");
    let root = parent.join("logs");
    let path = dir.path().join("index.db");
    earlier_index(&path, SCHEMA_VERSION - 1, &root.join("one.jsonl"));
    let before = fs::read(&path).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root.clone(),
    }];
    let refusal = || {
        let out = sessidx(&serial, &path, &roots, &["index"])
            .output()
            .unwrap();
        let error = stream(&out, 2)[0]["error"].as_str().unwrap().to_owned();
        assert!(fs::read(&path).unwrap() == before);
        error
    };
    assert!(refusal().contains("is missing but holds indexed records; restore it"));
    fs::create_dir_all(&root).unwrap();
    let searchable = |yes: bool| {
        fs::set_permissions(
            &parent,
            fs::Permissions::from_mode(if yes { 0o700 } else { 0 }),
        )
        .unwrap();
    };
    searchable(false);
    let error = refusal();
    searchable(true);
    assert!(error.contains("cannot be checked"), "{error}");
}

#[test]
fn a_replacement_cut_off_after_the_old_tables_goes_on() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    let transcript = root.join("one.jsonl");
    fs::write(&transcript, include_str!("../fixtures/codex.jsonl")).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root,
    }];
    let path = dir.path().join("index.db");
    earlier_index(&path, SCHEMA_VERSION - 1, &transcript);
    let before = fs::read(&path).unwrap();
    let query = |args: &[&str]| sessidx(&serial, &path, &roots, args).output().unwrap();

    // Another `index` holds the lock and has not replaced the tables yet.
    let mut store = Store::open_for_index(&path).unwrap();
    let lock = store.lock(None).unwrap().unwrap();
    let second = stream(&query(&["index"]), 2);
    assert_eq!(second[0]["writer_busy"], true);
    let refused = stream(&query(&["sql", "SELECT 1", "--archive", "packs"]), 2);
    let options = "give `sessidx index` the same --db, --root, --archive as this command";
    assert_eq!(refused[0]["error"], format!("{EARLIER}; {options}"));
    drop(lock);
    assert!(fs::read(&path).unwrap() == before);

    // A spent budget stops right after the old tables went.
    let cut = store.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert_eq!(cut.continuation.as_deref(), transcript.to_str());
    let free: i64 = store
        .db
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap();
    assert_eq!(free, 0);
    let mut reader = Store::open(&path).unwrap();
    let next = reader.refresh(&roots, false, Some(Duration::ZERO)).unwrap();
    assert!(next.stale && next.continuation.is_some(), "{next:?}");
    let lock = store.lock(None).unwrap().unwrap();
    let rows = stream(&query(&["sql", "SELECT path FROM files"]), 1);
    let end = rows.last().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (&end["complete"], &end["refresh"]["writer_busy"]),
        (&false.into(), &true.into())
    );
    drop(lock);
    // Both go on with it, and leave what a new index holds.
    let fresh = dir.path().join("fresh.db");
    for store in [&mut reader, &mut store, &mut Store::open(&fresh).unwrap()] {
        assert!(!store.refresh(&roots, false, None).unwrap().stale);
    }
    assert!(contents(&path) == contents(&fresh));
}

/// An index of the last schema, and the log it holds.
fn replaceable() -> (tempfile::TempDir, PathBuf, [Root; 1]) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    let transcript = root.join("one.jsonl");
    fs::write(&transcript, include_str!("../fixtures/codex.jsonl")).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root,
    }];
    let path = dir.path().join("index.db");
    earlier_index(&path, SCHEMA_VERSION - 1, &transcript);
    (dir, path, roots)
}

#[test]
fn a_replacement_waits_for_a_reader_that_ends() {
    let (_dir, path, roots) = replaceable();
    let reader = Store::open_for_index(&path).unwrap();
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop(reader);
    });
    let mut store = Store::open_for_index(&path).unwrap();
    store.refresh(&roots, false, None).unwrap();
    ends.join().unwrap();
    assert_eq!(layout(&path), (16384, "wal".into()));
}

#[test]
fn a_replacement_beside_a_reader_keeps_its_page_size() {
    let (_dir, path, roots) = replaceable();
    let checkpoint = |store: &Store| {
        let pragma = |sql| -> i64 { store.db.query_row(sql, [], |r| r.get(0)).unwrap() };
        pragma("PRAGMA page_size") * pragma("PRAGMA wal_autocheckpoint")
    };
    let reader = rusqlite::Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let held = || -> i64 {
        reader
            .query_row("SELECT length(state_json) FROM files", [], |r| r.get(0))
            .unwrap()
    };
    let before = held();

    let mut store = Store::open_for_index(&path).unwrap();
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    assert_eq!(layout(&path), (4096, "wal".into()));
    assert_eq!(checkpoint(&store), 40_960_000);
    assert_eq!(held(), before);

    drop(reader);
    assert!(!store.refresh(&roots, false, None).unwrap().stale);
    assert_eq!(layout(&path), (4096, "wal".into()));
    assert!(!store.refresh(&roots, true, None).unwrap().stale);
    assert_eq!(layout(&path), (16384, "wal".into()));
    assert_eq!(checkpoint(&store), 40_960_000);
}

/// Runs `index` until SQLite refuses the step `at`, and returns its error.
pub(super) fn stopped(path: &Path, roots: &[Root], full: bool, at: &'static str) -> String {
    let mut store = Store::open_for_index(path).unwrap();
    store
        .db
        .authorizer(Some(move |context: AuthContext<'_>| {
            let step = match context.action {
                AuthAction::Pragma {
                    pragma_name,
                    pragma_value: Some(value),
                } => format!("{pragma_name}={value}"),
                AuthAction::Attach { .. } => "VACUUM".into(),
                _ => String::new(),
            };
            if step == at {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .unwrap();
    format!("{:#}", store.refresh(roots, full, None).unwrap_err())
}

/// The upgrade needs the old pack IDs and seal times, but no old member rows.
pub(super) fn as_v19(store: &Store) {
    let db = &store.db;
    db.execute_batch(
        "PRAGMA foreign_keys=OFF;
         DROP TABLE listed_directories;
         DROP INDEX files_key;
         ALTER TABLE files DROP COLUMN key;
         CREATE TEMP TABLE known AS SELECT id,path,
           iif(instr(sealed_at,'.'),rtrim(rtrim(sealed_at,'0Z'),'.')||'Z',sealed_at) AS sealed_at FROM packs;
         DROP TABLE pack_members;
         DROP TABLE packs;",
    )
    .unwrap();
    db.execute_batch(include_str!("../fixtures/schema-v19.sql"))
        .unwrap();
    db.execute_batch(
        "INSERT INTO packs(id,path,dev,inode,size,stamp,sealed_at) SELECT id,path,0,0,0,'',sealed_at FROM known;
         DROP TABLE known;
         PRAGMA foreign_keys=ON;",
    )
    .unwrap();
}

// Rules: schema_replacement, query_snapshot
#[test]
fn index_upgrades_live_files_in_one_locked_transaction() {
    let (_dir, store, roots) = crate::common::three_agents();
    let data = || {
        let mut rows = contents(&store.path);
        // ALTER keeps the comments of the earlier CREATE TABLE.
        rows.retain(|r| !r.starts_with("CREATE TABLE files "));
        rows.push(
            store
                .db
                .query_row("SELECT instance FROM index_identity", [], |r| r.get(0))
                .unwrap(),
        );
        rows
    };
    let expected = data();
    as_v19(&store);
    let before = contents(&store.path);
    let mut writer = Store::open_for_index(&store.path).unwrap();
    let held = store.lock(None).unwrap().unwrap();
    assert!(writer.refresh(&roots, false, None).unwrap().writer_busy);
    drop(held);
    assert_eq!(contents(&store.path), before);
    assert!(stopped(&store.path, &roots, false, "user_version=20").contains("run `sessidx index`"));
    assert_eq!(contents(&store.path), before);
    let report = writer.refresh(&roots, false, None).unwrap();
    assert!(
        !report.stale && report.records == 0 && report.files_changed == 0,
        "{report:?}"
    );
    assert_eq!(data(), expected);
}

// Rules: schema_replacement
#[test]
fn index_replaces_live_files_on_full_or_with_other_roots() {
    for full in [false, true] {
        let (_dir, mut store, roots) = crate::common::three_agents();
        as_v19(&store);
        let roots = if full { &roots[..] } else { &roots[..1] };
        assert_eq!(
            store.refresh(roots, full, None).unwrap().files_changed,
            roots.len()
        );
    }
}

#[test]
fn a_replacement_stopped_before_its_file_is_ready_goes_on() {
    let serial = serial();
    for (at, left) in [
        ("journal_mode=DELETE", (4096, "wal")),
        ("page_size=16384", (4096, "delete")),
        ("VACUUM", (4096, "delete")),
        ("journal_mode=WAL", (16384, "delete")),
    ] {
        let (dir, path, roots) = replaceable();
        let error = stopped(&path, &roots, false, at);
        assert!(error.contains("run `sessidx index`"), "{at}: {error}");
        assert_eq!(layout(&path), (left.0, left.1.into()), "{at}");
        // An earlier release refuses this version, and would replace a lower one.
        let version: i64 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION, "{at}");

        let out = sessidx(&serial, &path, &roots, &["index"])
            .output()
            .unwrap();
        stream(&out, 0);
        assert_eq!(layout(&path), (16384, "wal".into()), "{at}");
        let mut fresh = Store::open(&dir.path().join("fresh.db")).unwrap();
        fresh.refresh(&roots, false, None).unwrap();
        assert!(contents(&path) == contents(&fresh.path), "{at}");
    }
}

#[test]
fn a_query_that_waited_goes_on_with_a_stopped_replacement() {
    let (_dir, path, roots) = replaceable();
    // An index of this schema with the pages of an earlier one, not in WAL mode.
    stopped(&path, &roots, false, "page_size=16384");
    let mut query = Store::open(&path).unwrap();
    let instance = || -> String {
        rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT instance FROM index_identity", [], |r| r.get(0))
            .unwrap()
    };
    let before = instance();
    stopped(&path, &roots, true, "journal_mode=DELETE");
    let emptied = instance();
    assert_ne!(emptied, before);
    assert_eq!(layout(&path), (4096, "delete".into()));

    let report = query
        .refresh_and_snapshot(&roots, Duration::from_secs(60))
        .unwrap();
    assert!(!report.stale && report.files_changed == 1, "{report:?}");
    assert_eq!(instance(), emptied);
    assert_eq!(layout(&path), (4096, "wal".into()));
}

#[test]
fn a_query_refuses_the_version_it_finds_after_waiting() {
    let dir = tempfile::tempdir().unwrap();
    for busy in [false, true] {
        for (version, refusal) in [
            (SCHEMA_VERSION - 1, EARLIER),
            (SCHEMA_VERSION + 1, "a newer Sessidx wrote"),
        ] {
            let path = dir.path().join(format!("{version}-{busy}.db"));
            let mut query = Store::open(&path).unwrap();
            if version < SCHEMA_VERSION {
                earlier_index(&path, version, dir.path());
            } else {
                let db = rusqlite::Connection::open(&path).unwrap();
                db.execute_batch(include_str!("../../src/schema.sql"))
                    .unwrap();
                db.pragma_update(None, "user_version", version).unwrap();
            }
            let before = contents(&path);
            let lock = busy.then(|| query.lock(None).unwrap().unwrap());
            let error = query
                .refresh_and_snapshot(&[], Duration::ZERO)
                .unwrap_err()
                .to_string();
            assert!(error.starts_with(refusal), "{busy}: {error}");
            drop(lock);
            assert!(contents(&path) == before, "{version} {busy}");
        }
    }
}

#[test]
fn a_killed_replacement_goes_on_from_the_transcripts_it_finished() {
    const TRANSCRIPTS: usize = 500;
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    for i in 0..TRANSCRIPTS {
        let record = serde_json::json!({"type":"user","uuid":format!("u{i}"),"sessionId":format!("s{i:04}"),"message":{"role":"user","content":format!("message of transcript {i}")}});
        fs::write(root.join(format!("s{i:04}.jsonl")), format!("{record}\n")).unwrap();
    }
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: root.clone(),
    }];
    let path = dir.path().join("index.db");
    earlier_index(&path, SCHEMA_VERSION - 1, &root.join("s0000.jsonl"));
    let mut child = sessidx(&serial, &path, &roots, &["index"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.busy_timeout(Duration::from_secs(1)).unwrap();
    let indexed = || {
        db.query_row(
            "SELECT CASE WHEN user_version=?1 THEN (SELECT count(*) FROM files) ELSE 0 END FROM pragma_user_version",
            [SCHEMA_VERSION],
            |r| r.get::<_, usize>(0),
        )
        .unwrap()
    };
    while indexed() == 0 {
        assert!(child.try_wait().unwrap().is_none(), "index ended early");
        std::thread::sleep(Duration::from_millis(1));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let done = indexed();
    assert!((1..TRANSCRIPTS).contains(&done), "{done}");
    drop(db);
    let index = |db: &Path| {
        let out = sessidx(&serial, db, &roots, &["index"]).output().unwrap();
        stream(&out, 0)[0]["files_changed"].as_u64().unwrap() as usize
    };
    assert_eq!(index(&path), TRANSCRIPTS - done);
    let fresh = dir.path().join("fresh.db");
    assert_eq!(index(&fresh), TRANSCRIPTS);
    assert!(contents(&path) == contents(&fresh));
}

// Rules: query_snapshot
#[test]
fn a_query_reads_the_index_its_refresh_left() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("one.jsonl"),
        include_str!("../fixtures/codex.jsonl"),
    )
    .unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: root,
    }];
    let path = dir.path().join("index.db");
    let mut reader = Store::open(&path).unwrap();
    reader
        .refresh_and_snapshot(&roots, Duration::from_secs(60))
        .unwrap();
    // Another process empties the index: `index --full`, cut off at once.
    let mut writer = Store::open_for_index(&path).unwrap();
    writer.refresh(&roots, true, Some(Duration::ZERO)).unwrap();
    let files = |store: &Store| {
        store
            .db
            .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!((files(&writer), files(&reader)), (0, 1));
}

// Rules: schema_refusal
#[test]
fn a_newer_or_foreign_database_is_refused_and_left_as_it_is() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let newer = dir.path().join("newer.db");
    let db = rusqlite::Connection::open(&newer).unwrap();
    db.execute_batch(include_str!("../../src/schema.sql"))
        .unwrap();
    db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(db);
    let foreign = |version: i64| {
        let path = dir.path().join(format!("foreign-{version}.db"));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(&format!(
            "CREATE TABLE files(id INTEGER PRIMARY KEY, path TEXT); INSERT INTO files VALUES(1,'kept'); PRAGMA user_version={version};"
        ))
        .unwrap();
        path
    };
    let not_ours = |path: &Path| {
        format!(
            "{} is not a Sessidx index; pass --db with another path",
            path.display()
        )
    };
    // SQLite gives every new file version 0, and ours is just a number.
    let unversioned = foreign(0);
    let current = foreign(SCHEMA_VERSION);
    // A version of its own claims a database that holds no table yet.
    let claimed = dir.path().join("claimed.db");
    rusqlite::Connection::open(&claimed)
        .unwrap()
        .pragma_update(None, "user_version", 1)
        .unwrap();
    let (older_foreign, newer_foreign) = (foreign(1), foreign(SCHEMA_VERSION + 1));
    let cases = [
        (
            &newer,
            format!(
                "a newer Sessidx wrote {}; upgrade Sessidx, or delete that file and run `sessidx index`; give `sessidx index` the same --db as this command",
                newer.display()
            ),
        ),
        (&claimed, not_ours(&claimed)),
        (&unversioned, not_ours(&unversioned)),
        (&current, not_ours(&current)),
        (&older_foreign, not_ours(&older_foreign)),
        (&newer_foreign, not_ours(&newer_foreign)),
    ];
    for (path, error) in cases {
        let before = fs::read(path).unwrap();
        for args in [
            &["sql", "SELECT 1"][..],
            &["search", "needle"],
            &["doctor"],
            &["index"],
            &["index", "--full"],
        ] {
            let out = sessidx(&serial, path, &[], args).output().unwrap();
            assert_eq!(stream(&out, 2)[0]["error"], error.as_str(), "{args:?}");
        }
        assert!(fs::read(path).unwrap() == before, "{error}");
    }
}

#[test]
fn previous_compact_schema_rebuilds_without_reading_new_columns() {
    for version in 2..SCHEMA_VERSION {
        let schema = fs::read_to_string(format!(
            "{}/tests/fixtures/schema-v{version}.sql",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old-compact.db");
        let old = rusqlite::Connection::open(&path).unwrap();
        old.execute_batch(&schema).unwrap();
        assert!(Store::open(&path).is_err());
        let mut upgrade = Store::open_for_index(&path).unwrap();
        upgrade.refresh(&[], true, None).unwrap();
        Store::open(&path).unwrap();
    }
}

// Rules: initial_writer_lock
#[test]
fn initial_schema_creation_respects_the_writer_lock() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache").join("index.db");
    let store = Store::open(&path).unwrap();
    let mode = fs::metadata(dir.path().join("cache"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    let lock = store.lock(None).unwrap().unwrap();
    let mut second = Store::open(&path).unwrap();
    let r = second.refresh(&[], false, None).unwrap();
    assert!(r.writer_busy && r.stale);
    let error = Store::open(&path)
        .unwrap()
        .refresh_and_snapshot(&[], Duration::ZERO)
        .unwrap_err();
    assert!(error.to_string().contains("run this one again"), "{error}");
    let roots = [Root {
        source: RootKind::Agent(&CODEX),
        path: dir.path().into(),
    }];
    let rows = stream(
        &sessidx(&serial, &path, &roots, &["index"])
            .output()
            .unwrap(),
        2,
    );
    assert_eq!(rows[0]["type"], "index");
    assert_eq!(rows[0]["writer_busy"], true);
    assert_eq!(rows[0]["stale"], true);
    assert!(rows.last().unwrap().get("error").is_none());
    assert_eq!(
        second
            .db
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(lock);
    second.refresh(&[], false, None).unwrap();
    assert_eq!(
        second
            .db
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        sessidx::store::SCHEMA_VERSION
    );
}

// Rules: busy_views
#[test]
fn a_busy_upgrade_reads_current_views_without_installing_them() {
    let (_dir, store, roots) = indexed(&CLAUDE, include_str!("../fixtures/claude.jsonl"));
    store
        .db
        .execute_batch("DROP VIEW events; DROP INDEX events_user_line;")
        .unwrap();
    let lock = store.lock(None).unwrap().unwrap();
    let mut reader = Store::open(&store.path).unwrap();
    let busy = reader.refresh_and_snapshot(&roots, Duration::ZERO).unwrap();
    assert!(busy.writer_busy && busy.stale);
    let target = format!("{}/session.jsonl:1", roots[0].path.display());
    let (hits, _) = crate::common::records(&reader.db, &target, 0).unwrap();
    assert_eq!(hits.len(), 1);
    let users = "SELECT DISTINCT line_no FROM events WHERE role='user' AND synthetic=0";
    let lines = sessidx::counting::sql(&mut reader.db, users, None).unwrap();
    assert_eq!(lines, [serde_json::json!({"line_no":4})]);
    reader.db.execute_batch("ROLLBACK").unwrap();
    assert!(reader.db.prepare("SELECT * FROM events").is_err());
    drop(lock);
    let ready = reader.refresh(&roots, false, None).unwrap();
    assert!(!ready.writer_busy && !ready.stale);
    assert!(store.db.prepare("SELECT * FROM events").is_ok());
}
