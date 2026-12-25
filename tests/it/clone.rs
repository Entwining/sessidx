//! A clone beside a second process that writes the database.

use crate::common::{serial, shell};
use sessidx::clone::{self, Refused, Tables};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::{Duration, Instant},
};

const TABLES: Tables = &[
    ("row", &["generation", "body"]),
    ("total", &["generation", "rows"]),
];

/// Writes generations with the system's SQLite until told to stop: each
/// rewrites every row, and every fifth is followed by a checkpoint that empties
/// the WAL. The pause leaves room for a reading between two changes.
const WRITER: &str = r#"
{
  echo 'PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=4; PRAGMA synchronous=OFF;'
  echo 'CREATE TABLE row(generation INTEGER, body TEXT);'
  echo 'CREATE TABLE total(generation INTEGER, rows INTEGER);'
  echo 'INSERT INTO total VALUES(0,0);'
  g=0
  while [ $g -lt 20000 ] && [ -e run ]; do
    g=$((g+1)); n=$((20+g%30))
    echo "BEGIN IMMEDIATE; DELETE FROM row;"
    echo "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x<$n)"
    echo "INSERT INTO row SELECT $g, printf('%0800d',$g) FROM c;"
    echo "UPDATE total SET generation=$g, rows=$n; COMMIT;"
    [ $((g%5)) = 0 ] && echo 'PRAGMA wal_checkpoint(TRUNCATE);'
    echo '.once saying'
    echo "SELECT $g;"
    echo '.system mv saying said'
    sleep 0.003
  done
} | /usr/bin/sqlite3 -bail store.db >/dev/null
"#;

/// The writer, told to stop when the test ends however it ends.
struct Writer {
    process: Child,
    dir: PathBuf,
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join("run"));
        let _ = self.process.wait();
    }
}

/// The last generation whose commit the writer has reported.
fn said(writer: &mut Writer) -> u64 {
    let began = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(writer.dir.join("said")) {
            return text.trim().parse().unwrap();
        }
        assert!(writer.process.try_wait().unwrap().is_none(), "it ended");
        assert!(began.elapsed() < Duration::from_secs(60), "it said nothing");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn clones(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

// Rules: clone_writer
#[test]
fn beside_a_writer_that_checkpoints_nothing_read_is_mixed_or_old() {
    let serial = serial();
    let (dir, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let index = scratch.path().join("index.db");
    fs::write(dir.path().join("run"), "").unwrap();
    let mut writer = Writer {
        process: shell(&serial, WRITER)
            .current_dir(dir.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
        dir: dir.path().to_owned(),
    };
    let first = said(&mut writer);
    let (mut read, mut last) = (0, first);
    let began = Instant::now();
    while read < 40 || last < first + 40 {
        assert!(began.elapsed() < Duration::from_secs(90), "{read} read");
        let committed = said(&mut writer);
        let db = match clone::open(&dir.path().join("store.db"), &index, TABLES, None) {
            Ok((db, _)) => db,
            Err(Refused::Busy(_)) => continue,
            Err(other) => panic!("{other:?}"),
        };
        let (generation, rows): (u64, u64) = db
            .query_row("SELECT generation, rows FROM total", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let (count, whole): (u64, u64) = db
            .query_row(
                "SELECT count(*), coalesce(sum(generation = ?1 AND body = printf('%0800d',?1)),0) \
                 FROM row",
                [generation],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((count, whole), (rows, rows), "generation {generation}");
        assert!(
            generation >= committed && generation >= last,
            "{generation} after {committed} and {last}"
        );
        (read, last) = (read + 1, generation);
    }
    assert_eq!(clones(scratch.path()), 0);
}
