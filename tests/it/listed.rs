//! A refresh reads only the directories that changed, and finds what one that
//! reads them all finds.

use crate::refresh::{assert_fresh, log};
use sessidx::{
    adapters::CLAUDE,
    discovery::{Root, RootKind},
    store::Store,
};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    time::Duration,
};

/// A log at each of `paths` below a root, and an index that has read every
/// directory and will not read it again.
struct Home {
    dir: tempfile::TempDir,
    store: Store,
    roots: [Root; 1],
}

impl Home {
    fn new(paths: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("index.db")).unwrap();
        let root = Root {
            source: RootKind::Agent(&CLAUDE),
            path: dir.path().join("logs"),
        };
        for path in paths {
            write(&root.path.join(path));
        }
        let mut home = Self {
            dir,
            store,
            roots: [root],
        };
        home.settle();
        home
    }

    fn path(&self, below: &str) -> PathBuf {
        self.roots[0].path.join(below)
    }

    fn refresh(&mut self) {
        let report = self.store.refresh(&self.roots, false, None).unwrap();
        assert!(!report.stale);
    }

    fn settle(&mut self) {
        std::thread::sleep(Duration::from_millis(25));
        self.refresh();
    }

    /// Refreshes and fails unless the index holds what a new one would and
    /// that is `logs` logs.
    fn assert_logs(&mut self, logs: i64) {
        self.refresh();
        assert_eq!(self.count("SELECT count(*) FROM files"), logs);
        assert_fresh(&self.store, &self.roots);
    }

    fn count(&self, sql: &str) -> i64 {
        self.store.db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

/// Writes a log whose text is its name.
fn write(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, log(&[path.file_name().unwrap().to_str().unwrap()])).unwrap();
}

// Rules: stored_list
#[test]
fn a_directory_is_read_again_only_once_it_changed() {
    let mut home = Home::new(&["a/a.jsonl", "b/b.jsonl", "b/c/c.jsonl"]);
    // Only the store can have said this.
    home.store
        .db
        .execute_batch("UPDATE listed_directories SET logs=x''")
        .unwrap();
    home.refresh();
    assert_eq!(home.count("SELECT count(*) FROM files"), 0);
    write(&home.path("a/new.jsonl"));
    home.settle();
    assert_eq!(home.count("SELECT count(*) FROM files"), 2);
    // `index --full` starts from nothing.
    home.store.refresh(&home.roots, true, None).unwrap();
    assert_eq!(home.count("SELECT count(*) FROM files"), 4);
    fs::remove_dir_all(home.path("b")).unwrap();
    home.settle();
    home.assert_logs(2);
    assert_eq!(home.count("SELECT count(*) FROM listed_directories"), 2);
}

/// The directory above can have changed too shortly before to be stored.
// Rules: stored_list
#[test]
fn nothing_stays_stored_of_a_tree_that_is_gone() {
    let mut home = Home::new(&["a/a.jsonl", "tree/deep/b.jsonl"]);
    let before = "UPDATE listed_directories SET directories=x'', stamp='' WHERE path LIKE '%/logs'";
    home.store.db.execute_batch(before).unwrap();
    fs::remove_dir_all(home.path("tree")).unwrap();
    home.settle();
    assert_eq!(home.count("SELECT count(*) FROM listed_directories"), 2);
}

/// Two changes can have one time where the clock of a file system is coarse.
// Rules: stored_list
#[test]
fn a_directory_that_has_just_changed_is_not_stored() {
    let mut home = Home::new(&["a.jsonl"]);
    let stored = "SELECT count(*) FROM listed_directories WHERE instr(logs,CAST('new' AS BLOB))";
    // The machine can be slow now and then.
    assert!((0..50).any(|i| {
        write(&home.path(&format!("new{i}.jsonl")));
        home.refresh();
        home.count(stored) == 0
    }));
    home.settle();
    assert_eq!(home.count(stored), 1);
}

/// A refresh that is killed ends between two transactions as well.
// Rules: stored_list
#[test]
fn a_tree_that_comes_back_after_a_refresh_was_cut_off_is_found() {
    let mut home = Home::new(&["tree/deep/a.jsonl"]);
    let (tree, away) = (home.path("tree"), home.dir.path().join("away"));
    for done in 0.. {
        fs::rename(&tree, &away).unwrap();
        fs::create_dir_all(tree.join("deep")).unwrap();
        std::thread::sleep(Duration::from_millis(25));
        let mut left = done;
        let hook = move || {
            left -= 1;
            left < 0
        };
        home.store.db.commit_hook(Some(hook)).unwrap();
        let whole = home.store.refresh(&home.roots, false, None).is_ok();
        home.store.db.commit_hook(None::<fn() -> bool>).unwrap();
        fs::remove_dir_all(&tree).unwrap();
        fs::rename(&away, &tree).unwrap();
        home.assert_logs(1);
        home.settle();
        if whole {
            assert!(done > 1);
            break;
        }
    }
}

// Rules: stored_list
#[test]
fn a_directory_with_its_name_in_another_case_is_found_once() {
    let mut home = Home::new(&["Project/a.jsonl"]);
    fs::rename(home.path("Project"), home.path("project")).unwrap();
    home.assert_logs(1);
}

/// A root can be a link to a directory. A link below one is not followed, also
/// when it is where a log or a directory was.
// Rules: stored_list
#[test]
fn a_link_in_the_place_of_a_log_or_a_directory_is_not_followed() {
    let mut home = Home::new(&["a.jsonl", "p/b.jsonl", "c.jsonl"]);
    let outside = home.dir.path().join("outside");
    fs::rename(home.path(""), &outside).unwrap();
    symlink(&outside, home.dir.path().join("logs")).unwrap();
    home.assert_logs(3);
    for below in ["a.jsonl", "p"] {
        let moved = home.dir.path().join(below);
        fs::rename(home.path(below), &moved).unwrap();
        symlink(moved, home.path(below)).unwrap();
    }
    home.assert_logs(1);
}
