//! Time just the SQL for a transcript overview. Both queries read the same
//! snapshot, including the same copied history and injected user-role lines.
use super::timing::rank;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{path::Path, time::Instant};

pub fn inventory(path: &Path, runs: u32) -> Result<Value> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("BEGIN")?;
    // A previous release can be the candidate in a reversed comparison.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='user_lines')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(json!({"type":"user_lines","skipped":"candidate has no user_lines view"}));
    }
    let read = |relation: &str| {
        let sql = format!(
            "SELECT file_id,min(line_no),max(line_no),count(*) FROM {relation}
             GROUP BY file_id ORDER BY file_id"
        );
        db.prepare(&sql)?
            .query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))?
            .collect::<rusqlite::Result<Vec<[i64; 4]>>>()
    };
    let (rows, [events, user_lines]) = compare(runs, read)?;
    let lines = rows.iter().map(|r| r[3]).sum::<i64>();
    // The total is also a single-row SQL workload on histories where the
    // per-file result exceeds the CLI row limit.
    let (total, [old, new]) = compare(runs, |relation| {
        db.query_row(&format!("SELECT count(*) FROM {relation}"), [], |row| {
            row.get::<_, i64>(0)
        })
    })?;
    ensure!(
        lines == total,
        "user line total differs from grouped counts"
    );
    Ok(json!({
        "type":"user_lines","transcripts":rows.len(),"lines":lines,"runs":runs,
        "events":events,"user_lines":user_lines,"total":{"events":old,"user_lines":new}
    }))
}

fn compare<T: PartialEq>(
    runs: u32,
    read: impl Fn(&str) -> rusqlite::Result<T>,
) -> Result<(T, [Value; 2])> {
    let queries = [
        "(SELECT DISTINCT file_id,line_no FROM events WHERE role='user')",
        "user_lines",
    ];
    let expected = read(queries[0])?;
    ensure!(
        read(queries[1])? == expected,
        "user line inventories differ"
    );
    let mut times = [Vec::new(), Vec::new()];
    for run in 0..runs {
        for i in if run % 2 == 0 { [0, 1] } else { [1, 0] } {
            let started = Instant::now();
            let rows = read(queries[i])?;
            times[i].push(started.elapsed().as_secs_f64());
            ensure!(rows == expected, "user line inventories differ");
        }
    }
    let timings = times.map(|mut seconds| {
        seconds.sort_by(f64::total_cmp);
        json!({"p50_seconds":rank(&seconds,0.5),"p95_seconds":rank(&seconds,0.95)})
    });
    Ok((expected, timings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparing_in_either_order_reports_only_available_inventories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE events(file_id,line_no,role);
            INSERT INTO events VALUES (1,1,'user'),(1,1,'user'),(1,2,'assistant'),(1,3,'user'),(2,1,'user');").unwrap();
        assert!(inventory(&path, 2).unwrap()["skipped"].is_string());
        db.execute_batch("CREATE VIEW user_lines AS SELECT DISTINCT file_id,line_no FROM events WHERE role='user'").unwrap();
        let report = inventory(&path, 2).unwrap();
        assert_eq!(report["lines"], 3);
        assert_eq!(report["transcripts"], 2);
        assert!(report["total"]["user_lines"]["p50_seconds"].is_number());
        db.execute_batch(
            "DROP VIEW user_lines; CREATE VIEW user_lines AS SELECT file_id,line_no FROM events",
        )
        .unwrap();
        assert!(inventory(&path, 2).is_err());
    }
}
