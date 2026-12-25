use super::*;
use std::os::unix::fs::symlink;

const TABLES: Tables = &[("session", &["id", "title"])];
/// A store in WAL mode with one session, a login table and a column nobody
/// lists, and its writer, which keeps the WAL open.
fn store(dir: &Path) -> (PathBuf, Connection) {
    let path = dir.join("store.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE session(id TEXT, title TEXT, secret TEXT);
         CREATE TABLE credential(id TEXT, value TEXT);
         INSERT INTO session VALUES('a','first','hidden');
         INSERT INTO credential VALUES('a','periwinkle');",
    )
    .unwrap();
    (path, db)
}

/// The same store closed, in one file without a WAL header.
fn closed_store(dir: &Path) -> PathBuf {
    let (path, db) = store(dir);
    db.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
    path
}

fn clones(index: &Path) -> Vec<PathBuf> {
    let (parent, prefix) = beside(index).unwrap();
    fs::read_dir(parent)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .as_bytes()
                .starts_with(prefix.as_bytes())
        })
        .collect()
}

fn titles(db: &Connection) -> Vec<String> {
    db.prepare("SELECT title FROM session ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn reason(result: Result<(Connection, Look), Refused>) -> String {
    match result {
        Err(Refused::Unreadable(why)) => why,
        other => panic!("not unreadable: {:?}", other.map(drop)),
    }
}

#[test]
fn a_clone_shows_the_wal_and_is_gone_before_it_is_read() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    let (path, _writer) = store(dir.path());
    let (db, look) = open(&path, &index, TABLES, None).unwrap();
    assert_eq!(clones(&index), Vec::<PathBuf>::new());
    assert_eq!(titles(&db), ["first"]);
    assert!(look.header.is_some());
    // A store at rest has a stamp, which opening it did not change.
    std::thread::sleep(YOUNG);
    let stamp = Look::of(&path).unwrap().stamp();
    assert!(stamp.is_some());
    drop(open(&path, &index, TABLES, Some(Instant::now())).unwrap());
    assert_eq!(Look::of(&path).unwrap().stamp(), stamp);
}

/// SQLite's own answers: the WAL's index in memory, sorts in memory, and no
/// checkpoint on closing.
// Rules: clone_settings
#[test]
fn the_connection_writes_nothing_beside_its_clone() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (path, _writer) = store(dir.path());
    let (mut db, _) = open(&path, &scratch.path().join("index.db"), TABLES, None).unwrap();
    db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .unwrap();
    let pragma = |sql: &str| {
        db.query_row(sql, [], |r| r.get::<_, rusqlite::types::Value>(0))
            .unwrap()
    };
    assert_eq!(
        pragma("PRAGMA locking_mode"),
        rusqlite::types::Value::Text("exclusive".to_owned())
    );
    assert_eq!(
        pragma("PRAGMA temp_store"),
        rusqlite::types::Value::Integer(2)
    );
    assert!(
        db.db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE)
            .unwrap()
    );
}

// Rules: clone_confined
#[test]
fn a_clone_reads_the_listed_columns_and_nothing_else() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (path, _writer) = store(dir.path());
    let (db, _) = open(&path, &scratch.path().join("index.db"), TABLES, None).unwrap();
    for sql in [
        "SELECT value FROM credential",
        "SELECT * FROM credential",
        "SELECT rowid FROM credential",
        "SELECT count(*) FROM credential",
        "SELECT id FROM session WHERE EXISTS (SELECT 1 FROM credential)",
        "SELECT title FROM session UNION SELECT value FROM credential",
        "SELECT secret FROM session",
        "SELECT * FROM session",
        "SELECT sql FROM sqlite_schema",
        "SELECT * FROM pragma_table_info('credential')",
        "PRAGMA table_info(credential)",
        "ATTACH ':memory:' AS other",
        "SELECT load_extension('x')",
        "INSERT INTO session(id) VALUES('b')",
        "DELETE FROM session",
        "CREATE TEMP TABLE t(x)",
        "BEGIN",
    ] {
        assert!(db.prepare(sql).is_err(), "{sql}");
    }
    for sql in [
        "SELECT count(*) FROM session",
        "SELECT group_concat(json_object('t',title),',' ORDER BY id) FROM session",
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<3) SELECT x FROM n",
    ] {
        db.prepare(sql).unwrap();
    }
}

// Rules: clone_lacks
#[test]
fn a_missing_table_or_column_is_named_with_the_tables_there_are() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    let (path, writer) = store(dir.path());
    let lacks = |tables: Tables| match open(&path, &index, tables, None) {
        Err(Refused::Lacks { what, tables }) => (what, tables),
        other => panic!("not lacking: {:?}", other.map(drop)),
    };
    let there = ["credential", "session"].map(String::from).to_vec();
    assert_eq!(
        lacks(&[("session", &["id"]), ("message", &["id"])]),
        ("no table `message`".to_owned(), there.clone())
    );
    assert_eq!(
        lacks(&[("session", &["id", "agent"])]),
        ("table `session` has no column `agent`".to_owned(), there)
    );
    // A view is no table: one in a listed table's name could show another's rows.
    writer
        .execute_batch(
            "DROP TABLE session;
             CREATE VIEW session AS SELECT id, value AS title FROM credential",
        )
        .unwrap();
    assert_eq!(lacks(TABLES).0, "no table `session`");
    assert_eq!(clones(&index), Vec::<PathBuf>::new());
}

// Rules: clone_private
#[test]
fn a_store_at_rest_keeps_its_files_also_in_a_directory_nobody_can_write() {
    let snapshot = |dir: &Path| {
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let path = e.unwrap().path();
                let m = fs::metadata(&path).unwrap();
                (
                    path.clone(),
                    (m.ino(), m.mode(), m.len(), m.mtime(), m.mtime_nsec()),
                    (m.ctime(), m.ctime_nsec()),
                    fs::read(path).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    };
    let (live, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    let (path, _writer) = store(live.path());
    // What a killed writer leaves: the WAL with its rows and no `-shm`.
    let killed = tempfile::tempdir().unwrap();
    for suffix in ["", "-wal"] {
        fs::copy(
            side(&path, suffix),
            side(&killed.path().join("store.db"), suffix),
        )
        .unwrap();
    }
    let closed = tempfile::tempdir().unwrap();
    closed_store(closed.path());
    for dir in [killed.path(), closed.path()] {
        let permit = |mode, dir_mode| {
            for entry in fs::read_dir(dir).unwrap() {
                fs::set_permissions(entry.unwrap().path(), Permissions::from_mode(mode)).unwrap();
            }
            fs::set_permissions(dir, Permissions::from_mode(dir_mode)).unwrap();
        };
        permit(0o400, 0o500);
        let before = snapshot(dir);
        let (db, _) = open(&dir.join("store.db"), &index, TABLES, None).unwrap();
        assert_eq!(titles(&db), ["first"]);
        drop(db);
        assert_eq!(snapshot(dir), before);
        permit(0o600, 0o700);
    }
}

// Rules: clone_errors
#[test]
fn what_cannot_be_read_says_why() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    let at = |name: &str| dir.path().join(name);
    let read = |path: &Path| open(path, &index, TABLES, None);
    assert!(matches!(read(&at("none.db")), Err(Refused::Gone)));
    symlink(at("none.db"), at("dangling.db")).unwrap();
    assert!(matches!(read(&at("dangling.db")), Err(Refused::Gone)));

    fs::write(at("text.db"), "no database ".repeat(100)).unwrap();
    let why = reason(read(&at("text.db")));
    assert!(
        why.contains("text.db") && why.contains("not a database"),
        "{why}"
    );

    let path = closed_store(dir.path());
    // Through a link, the side files are those beside the file it names.
    symlink(&path, at("link.db")).unwrap();
    assert_eq!(
        Look::of(&at("link.db")).unwrap().database,
        fs::canonicalize(&path).unwrap()
    );
    // A side file that cannot be statted or read is not one that is absent.
    symlink("store.db-journal", at("store.db-journal")).unwrap();
    assert!(matches!(Look::of(&path), Err(Refused::Unreadable(_))));
    assert!(reason(read(&path)).contains("store.db-journal"));
    fs::remove_file(at("store.db-journal")).unwrap();
    for name in ["store.db-wal", "store.db"] {
        fs::write(at("store.db-wal"), "").unwrap();
        fs::set_permissions(at(name), Permissions::from_mode(0o000)).unwrap();
        assert!(reason(read(&path)).contains(name), "{name}");
        // A look reads the WAL's header, and of the main file only its stat.
        assert_eq!(Look::of(&path).is_ok(), name == "store.db", "{name}");
        fs::set_permissions(at(name), Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(clones(&index), Vec::<PathBuf>::new());
}

// Rules: clone_wal_limit
#[test]
fn a_wal_over_the_limit_is_refused_before_and_after_it_is_cloned() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = closed_store(dir.path());
    let wal = File::create(side(&path, "-wal")).unwrap();
    let index = scratch.path().join("index.db");
    let before = Look::of(&path).unwrap();
    // Sparse, so it takes no room.
    wal.set_len(WAL_LIMIT + 1).unwrap();
    let grown = copy(&before, &index).err();
    assert!(
        matches!(&grown, Some(Refused::Unreadable(why)) if why.contains("holds 512 MB")),
        "{grown:?}"
    );
    assert_eq!(clones(&index), Vec::<PathBuf>::new());
    // Nothing can be cloned into a directory that is not there, so this is
    // refused from the look alone.
    let nowhere = scratch.path().join("none/index.db");
    let why = reason(open(&path, &nowhere, TABLES, None));
    assert!(why.contains("holds 512 MB"), "{why}");
    wal.set_len(WAL_LIMIT).unwrap();
    let look = Look::of(&path).unwrap();
    fits(&path, look.wal).unwrap();
}

// Rules: clone_same_volume
#[test]
fn a_database_on_another_volume_than_the_index_is_not_copied() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    let mut look = Look::of(&closed_store(dir.path())).unwrap();
    look.main.dev += 1;
    let refused = copy(&look, &index).err();
    assert!(
        matches!(&refused, Some(Refused::Unreadable(why)) if why.contains("another volume")),
        "{refused:?}"
    );
    assert_eq!(clones(&index), Vec::<PathBuf>::new());
}

#[test]
fn a_database_removed_after_the_look_is_gone() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = closed_store(dir.path());
    let look = Look::of(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let refused = copy(&look, &scratch.path().join("index.db")).err();
    assert!(matches!(refused, Some(Refused::Gone)), "{refused:?}");
}

// Rules: clone_age
#[test]
fn a_change_younger_than_20_ms_gives_no_stamp_and_is_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let path = closed_store(dir.path());
    let mut look = Look::of(&path).unwrap();
    let (secs, nanos) = look.main.ctime;
    let changed = UNIX_EPOCH + Duration::new(secs as u64, nanos as u32);
    look.taken = changed + YOUNG - Duration::from_nanos(1000);
    assert_eq!(look.stamp(), None);
    // A change after the look, as a clock that steps back shows one.
    look.taken = changed - YOUNG;
    assert_eq!(look.stamp(), None);
    look.taken = changed + YOUNG;
    let stamp = look.stamp().unwrap();
    let (mtime, mtime_nsec) = look.main.mtime;
    let log_stamp = format!("{mtime}:{mtime_nsec}:{secs}:{nanos}:");
    assert!(stamp.starts_with(&log_stamp), "{stamp}");
    // A side file that appears or changes is another stamp.
    look.journal = look.main.into();
    assert_ne!(look.stamp().unwrap(), stamp);

    // Freshly written and without a header: given time, then read.
    fs::write(side(&path, "-journal"), "").unwrap();
    let waited = settled(&path, None).unwrap().unwrap();
    assert!(waited.stamp().is_some());
}

// Rules: clone_deadline
#[test]
fn no_wait_goes_past_the_deadline() {
    let path = Path::new("busy.db");
    let past = Some(Instant::now());
    assert!(
        matches!(pause(path, YOUNG, past), Err(Refused::Busy(reason)) if reason.starts_with("busy.db:"))
    );
    let soon = Some(Instant::now() + YOUNG / 2);
    assert!(matches!(pause(path, YOUNG, soon), Err(Refused::Busy(_))));
    pause(path, Duration::ZERO, past).unwrap();
    let before = Instant::now();
    pause(path, YOUNG, Some(before + Duration::from_secs(3600))).unwrap();
    assert!(before.elapsed() >= YOUNG);
}

// Rules: clone_one_state
#[test]
fn a_clone_is_accepted_only_when_it_holds_one_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = closed_store(dir.path());
    let main = Look::of(&path).unwrap().main;
    let look = |header: Option<u8>, change: &dyn Fn(&mut Look)| {
        let mut look = Look {
            database: path.clone(),
            main,
            wal: Some(main),
            journal: None,
            header: header.map(|byte| [byte; 32]),
            taken: SystemTime::now(),
        };
        change(&mut look);
        look
    };
    let same: &dyn Fn(&mut Look) = &|_| {};
    let written: &dyn Fn(&mut Look) = &|l| l.main.mtime.0 += 1;
    let replaced: &dyn Fn(&mut Look) = &|l| l.main.inode += 1;
    let grown: &dyn Fn(&mut Look) = &|l| l.wal.iter_mut().for_each(|w| w.size += 1);
    let journal: &dyn Fn(&mut Look) = &|l| l.journal = Some(main);
    for (name, first, copied, second, after, accepted) in [
        ("at rest", None, None, None, same, true),
        (
            "a checkpoint under one WAL",
            Some(1),
            Some(1),
            Some(1),
            written,
            true,
        ),
        (
            "another main file",
            Some(1),
            Some(1),
            Some(1),
            replaced,
            false,
        ),
        (
            "restarted before the copy",
            Some(1),
            Some(2),
            Some(2),
            same,
            false,
        ),
        (
            "restarted after the copy",
            Some(1),
            Some(1),
            Some(2),
            same,
            false,
        ),
        ("a WAL that began", None, Some(1), Some(1), same, false),
        ("written without a WAL", None, None, None, written, false),
        ("a WAL that grew", None, None, None, grown, false),
        ("a journal that began", None, None, None, journal, false),
    ] {
        let got = one_state(
            &look(first, same),
            copied.map(|byte: u8| [byte; 32]),
            &look(second, after),
        );
        assert_eq!(got, accepted, "{name}");
    }
}

// Rules: clone_second_look
#[test]
fn a_clone_of_a_database_that_changed_after_the_look_is_not_opened() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    let (path, writer) = store(dir.path());
    let restart = "PRAGMA wal_checkpoint(TRUNCATE); UPDATE session SET title='second'";
    let shown = |look: &Look| read(look, &index, TABLES).unwrap().map(|db| titles(&db));
    let look = Look::of(&path).unwrap();
    writer.execute_batch(restart).unwrap();
    assert_eq!(shown(&look), None);
    assert_eq!(
        shown(&Look::of(&path).unwrap()),
        Some(vec!["second".to_owned()])
    );
}

// Rules: clone_removed
#[test]
fn a_clone_that_cannot_be_removed_is_not_read() {
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let look = Look::of(&closed_store(dir.path())).unwrap();
    let clone = copy(&look, &scratch.path().join("index.db"))
        .unwrap()
        .unwrap();
    // Its files can be deleted; the directory itself cannot.
    fs::set_permissions(scratch.path(), Permissions::from_mode(0o500)).unwrap();
    let refused = connect(&clone, TABLES).map(drop);
    fs::set_permissions(scratch.path(), Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&refused, Err(Refused::Unreadable(why)) if why.contains("clone-")),
        "{refused:?}"
    );
}

// Rules: clone_header
#[test]
fn only_a_wal_header_that_sqlite_accepts_counts() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _writer) = store(dir.path());
    let wal = side(&path, "-wal");
    let header = wal_header(&wal).unwrap().unwrap();
    let damaged = dir.path().join("damaged");
    // The magic, a checksummed word, and both checksums.
    for at in [0, 4, 16, 24, 28] {
        let mut bytes = header;
        bytes[at] ^= 0x10;
        fs::write(&damaged, bytes).unwrap();
        assert_eq!(wal_header(&damaged).unwrap(), None, "{at}");
    }
    // All zeros pass their own checksum.
    fs::write(&damaged, [0; 32]).unwrap();
    assert_eq!(wal_header(&damaged).unwrap(), None);
    fs::write(&damaged, &header[..31]).unwrap();
    assert_eq!(wal_header(&damaged).unwrap(), None);
    assert_eq!(wal_header(&dir.path().join("none")).unwrap(), None);
}

// Rules: clone_leftover
#[test]
fn a_clone_in_use_is_left_and_one_that_nobody_locks_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("index.db");
    let path = closed_store(dir.path());
    // What a killed reader leaves: a directory with files and, because the
    // kernel frees the lock with the process, no lock.
    let dead = dir.path().join("index.db.clone-1-0");
    // The clone of another index, and a directory its owner has yet to lock.
    let other = dir.path().join("other.db.clone-1-0");
    let empty = dir.path().join("index.db.clone-2-0");
    let backup = dir.path().join("index.db.clone-backup-0");
    let archive = dir.path().join("index.db.clone-2-backup");
    let mixed = dir.path().join("index.db.clone-3-1");
    let partial = dir.path().join("index.db.clone-4-0");
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("copy.db-wal"), "").unwrap();
    for directory in [&dead, &other, &empty, &backup, &archive, &mixed] {
        fs::create_dir(directory).unwrap();
    }
    for directory in [&dead, &other, &backup, &archive, &mixed] {
        fs::write(directory.join(COPY), "").unwrap();
    }
    fs::write(mixed.join("unrelated"), "").unwrap();
    let linked = dir.path().join("index.db.clone-2-1");
    std::os::unix::fs::symlink(&other, &linked).unwrap();
    let live = copy(&Look::of(&path).unwrap(), &index).unwrap().unwrap();
    sweep(&index);
    assert!(live.dir.join(COPY).exists());
    assert!(!dead.exists() && !partial.exists());
    assert!(other.join(COPY).exists() && empty.exists());
    assert!(backup.join(COPY).exists() && archive.join(COPY).exists());
    assert!(mixed.join("unrelated").exists() && !mixed.join(COPY).exists());
    // The next opening sweeps too.
    fs::create_dir(&dead).unwrap();
    fs::write(dead.join(COPY), "").unwrap();
    drop(open(&path, &index, TABLES, None).unwrap());
    assert!(!dead.exists() && live.dir.exists());
}
