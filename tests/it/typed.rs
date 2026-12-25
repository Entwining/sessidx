use crate::common::{serial, sessidx, stream};
use serde_json::Value;
use sessidx::adapters::CODEX;
use sessidx::discovery::RootKind;
use sessidx::{discovery::Root, store::Store};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

fn rows(store: &Store) -> Vec<String> {
    store
        .db
        .prepare("SELECT concat_ws('|',line_no,day,coalesce(command,'NULL'),coalesce(subcommand,'NULL'),coalesce(exit_code,'NULL'),coalesce(dir,'NULL')) FROM typed_commands ORDER BY line_no")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

// Rules: typed_commands
#[test]
fn typed_commands_are_read_from_a_shell_log_and_replaced_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.tsv");
    let mut content = [
        "2026-12-01\tgit\tstatus\t0\tCode/GitHub",
        "2026-12-01\tgit\tpush\t1\tCode/GitHub",
        // A command on a line with others has no status.
        "2026-12-01\tll\t\t\t~",
        // Columns after the fifth are passed over.
        "2026-12-02\tbrew\tupgrade\t0\t/tmp\tlater",
        // A word that names no command, such as a typo, keeps its status, and
        // an alias's subcommand is kept.
        "2026-12-02\t?\t\t127\t~",
        "2026-12-02\tcm\tapply\t0\t.local/share",
        // A field is withheld when any part of it is a token, a hexadecimal
        // one included.
        "2026-12-02\tls\t\t0\tJ8kQz2Xw9Lp4Rt7Vn3Bm6Yc/user@example.com",
        "2026-12-02\tls\t\t0\trequest_id=example/J8kQz2Xw9Lp4Rt7Vn3Bm6Yc",
        "2026-12-02\tgit\tq7x2k9m4w8z3p6r1t5v0\t0\t~",
        "2026-12-02\tgh\ta3f9c2e81b7d4056\t0\t~",
        "2026-12-02\tls\t\t0\tCode/0a1b2c3d4e5f6789",
        // A credential name and its value split across the two levels.
        "2026-12-02\tls\t\t0\tapi_token=/hunter2pass",
        // Lines that do not parse.
        "2026-12-02\tgit\t\t0",
        "2026-13-02\tgit\t\t0\t~",
        "2026-12-02\tgit\t\tx\t~",
    ]
    .map(|line| format!("{line}\n"))
    .concat()
    .into_bytes();
    content.extend_from_slice(b"2026-12-02\tgit\xff\t\t0\t~\n");
    fs::write(&log, &content).unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let roots = [Root {
        source: RootKind::Shell,
        path: log.clone(),
    }];
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(
        rows(&store),
        [
            "1|2026-12-01|git|status|0|Code/GitHub",
            "2|2026-12-01|git|push|1|Code/GitHub",
            "3|2026-12-01|ll|NULL|NULL|~",
            "4|2026-12-02|brew|upgrade|0|/tmp",
            "5|2026-12-02|?|NULL|127|~",
            "6|2026-12-02|cm|apply|0|.local/share",
            "7|2026-12-02|ls|NULL|0|NULL",
            "8|2026-12-02|ls|NULL|0|NULL",
            "9|2026-12-02|git|NULL|0|~",
            "10|2026-12-02|gh|NULL|0|~",
            "11|2026-12-02|ls|NULL|0|NULL",
            "12|2026-12-02|ls|NULL|0|NULL",
        ]
    );
    let parse_errors: i64 = store
        .db
        .query_row("SELECT parse_errors FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(parse_errors, 4);

    fs::write(&log, "2026-12-04\tvim\t\t0\t~\n").unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(rows(&store), ["1|2026-12-04|vim|NULL|0|~"]);

    // The shell appends each command, and only the new line is read.
    let mut file = fs::File::options().append(true).open(&log).unwrap();
    file.write_all(b"2026-12-05\tls\t\t0\t~\n").unwrap();
    assert_eq!(store.refresh(&roots, false, None).unwrap().records, 1);
    assert_eq!(
        rows(&store),
        ["1|2026-12-04|vim|NULL|0|~", "2|2026-12-05|ls|NULL|0|~"]
    );
}

#[test]
fn a_deleted_or_moved_shell_log_counts_as_a_clean_index_of_the_roots_given() {
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("s.jsonl"),
        include_str!("../fixtures/codex.jsonl"),
    )
    .unwrap();
    let log = dir.path().join("commands.tsv");
    let moved = dir.path().join("moved.tsv");
    let content = "2026-12-01\tgit\tstatus\t0\t~\n2026-12-01\tls\t\t0\t~\n";
    let run = |shell: &Path, args: &[&str], exit| {
        let roots = [
            Root {
                source: RootKind::Agent(&CODEX),
                path: sessions.clone(),
            },
            Root {
                source: RootKind::Shell,
                path: shell.to_owned(),
            },
        ];
        stream(&sessidx(&serial, &db, &roots, args).output().unwrap(), exit)
    };
    // The rows and status of a query, without its refresh tallies.
    let typed = |shell: &Path, exit| {
        let records = run(
            shell,
            &[
                "sql",
                "SELECT day, command, subcommand, exit_code, dir FROM typed_commands ORDER BY line_no",
            ],
            exit,
        );
        let end = records.last().unwrap();
        let (complete, stale) = (end["complete"].clone(), end["stale"].clone());
        let rows: Vec<Value> = records
            .into_iter()
            .filter(|r| r.get("sessidx").is_none())
            .collect();
        (rows, complete, stale)
    };

    fs::write(&log, content).unwrap();
    run(&log, &["index"], 0);
    fs::remove_file(&log).unwrap();
    // The log was given with --root, so its absence is trouble, and its rows
    // are gone all the same.
    let count = run(&log, &["count", "commands"], 0);
    let end = count.last().unwrap();
    assert_eq!(
        (&end["complete"], &end["stale"]),
        (&Value::Bool(false), &Value::Bool(true))
    );
    assert_eq!(
        typed(&log, 1),
        (vec![], Value::Bool(false), Value::Bool(true))
    );

    fs::write(&log, content).unwrap();
    run(&log, &["index"], 0);
    fs::rename(&log, &moved).unwrap();
    let relocated = typed(&moved, 0);
    run(&moved, &["index", "--full"], 0);
    assert_eq!(relocated, typed(&moved, 0));
    assert_eq!(relocated.0.len(), 2);
}

// Rules: root_unchecked
#[test]
fn a_shell_log_that_cannot_be_checked_keeps_its_rows_and_leaves_results_stale() {
    use std::os::unix::fs::PermissionsExt;
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    let log = locked.join("commands.tsv");
    fs::write(&log, "2026-12-01\tgit\tstatus\t0\t~\n").unwrap();
    let roots = [Root {
        source: RootKind::Shell,
        path: log.clone(),
    }];
    let query =
        |args: &[&str], exit| stream(&sessidx(&serial, &db, &roots, args).output().unwrap(), exit);
    let select = ["sql", "SELECT command FROM typed_commands"];
    query(&["index"], 0);
    let searchable = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
    // A parent directory the process cannot search.
    searchable(0o600);
    let records = query(&select, 0);
    let full = query(&["index", "--full"], 2);
    searchable(0o700);
    assert_eq!(records[0]["command"], "git");
    let end = records.last().unwrap();
    assert_eq!(
        (&end["complete"], &end["stale"]),
        (&Value::Bool(false), &Value::Bool(true))
    );
    let refresh = &end["refresh"];
    let source = &refresh["sources"][0];
    assert_eq!(
        (&source["source"], &source["status"], &source["path"]),
        (
            &"shell".into(),
            &"unreadable".into(),
            &log.to_str().unwrap().into()
        )
    );
    let reason = source["reason"].as_str().unwrap();
    assert!(reason.starts_with(&format!("cannot read {}: ", log.display())));
    assert!(reason.contains("ermission denied"), "{refresh}");
    let error = full.last().unwrap()["error"].as_str().unwrap();
    assert!(error.contains("cannot be checked"), "{error}");
    let end = query(&select, 0).pop().unwrap();
    assert_eq!(end["complete"], true);
}

// Rules: typed_commands_window
#[test]
fn the_documented_window_query_reads_its_days_not_the_whole_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.tsv");
    fs::write(&log, "2020-01-01\tgit\tstatus\t0\t~\n").unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let roots = [Root {
        source: RootKind::Shell,
        path: log,
    }];
    store.refresh(&roots, false, None).unwrap();
    // Years of earlier commands and one typed today.
    store.db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<200000) INSERT INTO typed_rows(file_id,line_no,day,command,subcommand,exit_code,dir) SELECT f.id,n.i+1,date('2020-01-01',(n.i%2000)||' days'),'git','push',1,'~' FROM n JOIN files f;
     INSERT INTO typed_rows(file_id,line_no,day,command,subcommand,exit_code,dir) SELECT id,300000,date('now'),'git','status',0,'~' FROM files;
     ANALYZE;").unwrap();
    let query = include_str!("../../docs/cli.md")
        .lines()
        .filter_map(|line| line.strip_prefix("sessidx sql \"")?.strip_suffix('"'))
        .find(|query| query.contains("FROM typed_commands WHERE day"))
        .expect("the typed commands example in docs/cli.md");
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = steps.clone();
    store
        .db
        .progress_handler(
            100,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    let rows: Vec<(String, i64)> = store
        .db
        .prepare(query)
        .unwrap()
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(rows, [("status".to_owned(), 1)]);
    let steps = steps.load(Ordering::Relaxed);
    assert!(steps < 100, "{steps} progress steps");
}
