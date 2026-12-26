use super::{
    SCHEMA_VERSION, Store, WriterLock,
    derived::create_work_tables,
    packs::{self, Checked},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

/// Bytes in a page of an index this binary creates. Rule: docs/formats.md
/// `page_size`.
const PAGE_SIZE: i64 = 16_384;

pub(super) struct Reconciled {
    /// Indexes still differ because this budgeted refresh could not build them.
    pub(super) pending_indexes: bool,
    /// Indexes were created or dropped during this unbudgeted reconcile.
    pub(super) changed_indexes: bool,
}

impl Store {
    /// Begins the read transaction a query answers from. `BEGIN` alone takes
    /// no snapshot, so it reads the version: called while the writer lock is
    /// held, nothing can change the index between the refresh and the answer.
    /// Without the lock, another Sessidx can have changed the version since
    /// this one opened the index. Rule: docs/formats.md `query_snapshot`.
    ///
    /// A query that lost the writer lock can read a compatible index whose
    /// views predate this binary. Supply current definitions only for this
    /// read transaction. Rule: docs/formats.md `busy_views`.
    pub(super) fn begin_snapshot(&self, refresh: &super::Refresh) -> Result<()> {
        self.db.execute_batch("BEGIN;")?;
        anyhow::ensure!(
            schema_version(&self.db, &self.path, false)? != 0,
            "another command is still creating this index; run this one again"
        );
        if refresh.writer_busy {
            let have = definitions(&self.db, "view")?;
            for (name, sql) in definitions(&expected_schema()?, "view")? {
                if have.get(&name) != Some(&sql) {
                    self.db
                        .execute_batch(&sql.replacen("CREATE VIEW ", "CREATE TEMP VIEW ", 1))?;
                }
            }
        }
        Ok(())
    }

    /// Brings views and indexes to the definitions in `schema.sql`, which
    /// change without a schema version. Views are recreated at once, because
    /// the query that follows reads them; indexes only when `build_indexes`,
    /// because building one reads a whole table and cannot stop at a deadline.
    /// Rule: docs/formats.md `schema_definitions`.
    pub(super) fn reconcile_definitions(&mut self, build_indexes: bool) -> Result<Reconciled> {
        let expected = expected_schema()?;
        let tx = self.db.transaction()?;
        if definitions(&tx, "view")? != definitions(&expected, "view")? {
            for name in definitions(&tx, "view")?.keys() {
                tx.execute_batch(&format!("DROP VIEW \"{name}\";"))?;
            }
            for sql in creation_order(&expected, "view")? {
                tx.execute_batch(&sql)?;
            }
        }
        let (have, want) = (definitions(&tx, "index")?, definitions(&expected, "index")?);
        let differ = have != want;
        if build_indexes && differ {
            for (name, sql) in &have {
                if want.get(name) != Some(sql) {
                    tx.execute_batch(&format!("DROP INDEX \"{name}\";"))?;
                }
            }
            for (name, sql) in &want {
                if have.get(name) != Some(sql) {
                    tx.execute_batch(sql)?;
                }
            }
        }
        tx.commit()?;
        Ok(Reconciled {
            pending_indexes: !build_indexes && differ,
            changed_indexes: build_indexes && differ,
        })
    }

    /// A reset has the new index know the packs that `packs` says the old one
    /// had read. Without a budget, an index that holds no file yet gets its
    /// page size.
    pub(super) fn initialize(
        &mut self,
        _lock: &WriterLock,
        reset: bool,
        packs: &[Checked],
        budgeted: bool,
        reuse: bool,
    ) -> Result<()> {
        self.db
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
        let version = schema_version(&self.db, &self.path, reset)?;
        if version == 0 {
            self.db.execute_batch(&format!(
                "PRAGMA page_size={PAGE_SIZE}; PRAGMA journal_mode=WAL;"
            ))?;
            // All of it or nothing, so that a database with objects and
            // without our `files` table is never one of ours.
            let tx = self.db.transaction()?;
            tx.execute_batch(include_str!("../schema.sql"))?;
            tx.commit()?;
        }
        let replacing = reset && version != 0;
        if replacing {
            // With foreign keys on, each DROP TABLE first deletes its rows,
            // firing triggers on tables that may already be gone.
            self.db.execute_batch("PRAGMA foreign_keys=OFF;")?;
            let result = replace_tables(&mut self.db, packs, reuse);
            self.db.execute_batch("PRAGMA foreign_keys=ON;")?;
            result.context(
                "could not update the index; resolve the cause, then run `sessidx index` again",
            )?;
        }
        self.lay_out(replacing && !reuse, budgeted).context(
            "the index file is not ready; resolve the cause, then run `sessidx index`, which goes on from here",
        )?;
        // After any change of the page size, for which SQLite would keep the
        // number of pages it had worked out for the old one.
        self.db.execute_batch("PRAGMA cache_size=-8192;")?;
        // Checkpointing every 40 MB instead of SQLite's default 1,000 pages, then
        // of 4 KiB, built the maintainer's logs 7-13% faster, with the WAL peaking
        // near 100 MiB instead of 80 MiB.
        self.db.pragma_update(
            None,
            "wal_autocheckpoint",
            40_960_000 / page_size(&self.db)?,
        )?;
        create_work_tables(&self.db)
    }

    /// Gives the file its page size and WAL mode, and compacts it if a reset
    /// `emptied` it. What is left to do shows in the file, so a later refresh
    /// goes on after a stop. Rule: docs/formats.md `page_size`.
    fn lay_out(&self, emptied: bool, budgeted: bool) -> Result<()> {
        let resize = !budgeted
            && page_size(&self.db)? != PAGE_SIZE
            && self
                .db
                .query_row("SELECT NOT EXISTS(SELECT 1 FROM files)", [], |r| r.get(0))?;
        let resized = resize && self.resize_pages()?;
        // Read to its end, where the change commits. SQLite keeps another mode
        // without an error only where the file system has no shared memory.
        self.db
            .prepare("PRAGMA journal_mode=WAL")?
            .query_map([], |_| Ok(()))?
            .collect::<rusqlite::Result<()>>()?;
        if emptied && !resized {
            self.db.execute_batch("VACUUM;")?;
        }
        Ok(())
    }

    /// Compacts an empty index into pages of [`PAGE_SIZE`], or returns false
    /// when another connection stays open for two seconds: SQLite changes the
    /// size only outside WAL mode, which it leaves only for the last connection,
    /// without waiting for the others. Rule: docs/formats.md `page_size`.
    fn resize_pages(&self) -> Result<bool> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let resized = self.db.execute_batch(&format!(
                "PRAGMA journal_mode=DELETE; PRAGMA page_size={PAGE_SIZE}; VACUUM;"
            ));
            match resized {
                Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {}
                done => return Ok(done.map(|()| true)?),
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn replace_tables(db: &mut Connection, packs: &[Checked], reuse: bool) -> Result<()> {
    let tx = db.transaction()?;
    if !reuse {
        // A new index identity refuses earlier cursors when file IDs restart.
        let objects: Vec<(String, String)> = tx
            .prepare("SELECT type,name FROM pragma_table_list WHERE schema='main' AND type IN ('view','table','virtual') AND name NOT LIKE 'sqlite_%' ORDER BY type='view' DESC")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (kind, name) in objects {
            let kind = if kind == "view" { "VIEW" } else { "TABLE" };
            tx.execute_batch(&format!("DROP {kind} IF EXISTS \"{name}\";"))?;
        }
    } else {
        // The old catalog has no manifest hashes. Compare archived records
        // before trusting even a file at the same pack ID and offset.
        tx.execute_batch(
            "ALTER TABLE files ADD COLUMN key TEXT NOT NULL DEFAULT '';
             UPDATE files SET status='budget_exhausted',reason=NULL,stamp='' WHERE pack_id IS NOT NULL;
             DROP TABLE pack_members;
             DROP TABLE packs;",
        )?;
        let files = tx
            .prepare("SELECT id,source,path FROM files")?
            .query_map([], |r| <(i64, String, String)>::try_from(r))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut set = tx.prepare("UPDATE files SET key=? WHERE id=?")?;
        for (id, agent, path) in files {
            set.execute((packs::key(&agent, &path), id))?;
        }
    }
    tx.execute_batch(include_str!("../schema.sql"))?;
    for (id, path, hash) in packs {
        tx.execute(
            "INSERT INTO packs(id,path,manifest_hash) VALUES (?,?,?)",
            (id, path.to_string_lossy(), hash),
        )?;
    }
    Ok(tx.commit()?)
}

fn page_size(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA page_size", [], |r| r.get(0))?)
}

/// The database's schema version: 0 for a new one, this binary's, or when
/// `replacing`, an older one. A database that holds anything, or carries a
/// version, is opened only if it is ours. Rules: docs/formats.md
/// `schema_replacement`, `schema_refusal`.
pub(super) fn schema_version(db: &Connection, path: &Path, replacing: bool) -> Result<i64> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let empty: bool = db.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
        r.get(0)
    })?;
    if empty && version == 0 {
        return Ok(0);
    }
    // Every schema has had these columns. A database without them is another
    // program's, to be neither replaced nor offered for deletion.
    let ours: bool = db.query_row(
        "SELECT count(*)=3 FROM pragma_table_info('files') WHERE name IN ('path','bytes_indexed','state_json')",
        [],
        |r| r.get(0),
    )?;
    let path = path.display();
    anyhow::ensure!(
        ours,
        "{path} is not a Sessidx index; pass --db with another path"
    );
    if version == 0 || version == SCHEMA_VERSION {
        return Ok(version);
    }
    anyhow::ensure!(
        version < SCHEMA_VERSION,
        "a newer Sessidx wrote {path}; upgrade Sessidx, or delete that file and run `sessidx index`"
    );
    anyhow::ensure!(
        replacing,
        "an earlier Sessidx wrote this index; run `sessidx index`. Rebuilding a long history can take minutes. If interrupted, run it again"
    );
    Ok(version)
}

/// The views and indexes this binary's `schema.sql` creates.
fn expected_schema() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../schema.sql"))?;
    Ok(db)
}

/// The definition of each view or index, as SQLite stored its statement.
fn definitions(db: &Connection, kind: &str) -> Result<BTreeMap<String, String>> {
    Ok(db
        .prepare("SELECT name,sql FROM sqlite_master WHERE type=? AND sql IS NOT NULL")?
        .query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The statements that create each view or index, in the order `schema.sql`
/// creates them, since a view can read another.
fn creation_order(db: &Connection, kind: &str) -> Result<Vec<String>> {
    Ok(db
        .prepare("SELECT sql FROM sqlite_master WHERE type=? AND sql IS NOT NULL ORDER BY rowid")?
        .query_map([kind], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
