//! A database is one file with a transaction per session. Only the last
//! commit can make the file current. Rule: docs/formats.md `database_refresh`.

use super::{FileCoverage, FileMeta, IndexedFile, Reading, file_row, stored_from};
use crate::{
    adapters::{Adapter, Database, Transcript},
    clone::{self, Refused},
    discovery::RootKind,
    model::State,
    normalize::sha256,
    redaction::Label,
    store::{
        MAX_RECORD, Store,
        derived::{delete_from, delete_transcript},
        rows::Place,
    },
};
use anyhow::{Context, Result};
use rusqlite::{Connection, Statement, Transaction, params};
use std::{collections::HashMap, path::Path, time::Instant};

/// Only errors from the source connection leave the index usable.
#[derive(Debug)]
struct SourceRead;

impl std::fmt::Display for SourceRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot read session data")
    }
}

struct Previous {
    id: i64,
    revision: Option<String>,
    start: Option<String>,
}

impl Store {
    pub(super) fn index_database(
        &mut self,
        adapter: &'static Adapter,
        db: &Database,
        path: &Path,
        cached: Option<&FileMeta>,
        deadline: Option<Instant>,
    ) -> Result<Option<IndexedFile>> {
        let kind = RootKind::Agent(adapter);
        let version = kind.version();
        let look = clone::Look::of(path);
        let stamp = look.as_ref().ok().and_then(clone::Look::stamp);
        if let Some(old) = cached
            && old.source == adapter.name
            && old.parser == version
            && matches!(old.status, FileCoverage::Ready | FileCoverage::Unsupported)
            && stamp.as_ref() == Some(&old.look.stamp)
        {
            return Ok(Some(IndexedFile {
                reason: old.reason.clone(),
                ..IndexedFile::unchanged(old.status)
            }));
        }
        let opened = look.and_then(|_| clone::open(path, &self.path, db.tables, deadline));
        if matches!(opened, Err(Refused::Gone)) {
            return Ok(None);
        }
        let tx = self.db.transaction()?;
        let (file, old) = file_row(&tx, kind, path, cached)?;
        if let Some(old) = old
            && old.parser != version
        {
            // Even a session without a counter must lose the previous parser's
            // rows, including when this refresh stops before reaching it.
            tx.execute(
                "UPDATE transcripts SET revision='' WHERE file_id=? AND revision IS NULL",
                [file],
            )?;
        }
        tx.execute(
            "UPDATE files SET status='budget_exhausted',reason=NULL,stamp='',parser=? WHERE id=?",
            [version, file],
        )?;
        tx.commit()?;
        let mut result = IndexedFile {
            changed: true,
            ..IndexedFile::unchanged(FileCoverage::BudgetExhausted)
        };
        let stamp = match opened {
            Ok((source, look)) => {
                match self.sessions(file, adapter, db, &source, deadline, &mut result.records) {
                    Ok(true) => {
                        result.coverage = FileCoverage::Ready;
                        look.stamp()
                    }
                    Ok(false) => return Ok(Some(result)),
                    Err(e) if e.is::<SourceRead>() => {
                        result.coverage = FileCoverage::Unreadable;
                        result.reason = Some(format!("{e:#}"));
                        None
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(why) => match self.older(&why, db, path, deadline) {
                Some(older) => {
                    if !self.empty_database(file, deadline)? {
                        return Ok(Some(result));
                    }
                    result.coverage = FileCoverage::Unsupported;
                    result.reason = Some(older.to_owned());
                    stamp
                }
                None => {
                    result.coverage = FileCoverage::Unreadable;
                    result.reason = Some(match why {
                        Refused::Gone => unreachable!(),
                        Refused::Busy(message) | Refused::Unreadable(message) => message,
                        Refused::Lacks { what, .. } => format!("{what}. Update Sessidx"),
                    });
                    None
                }
            },
        };
        self.db.execute(
            "UPDATE files SET status=?,reason=?,stamp=? WHERE id=?",
            params![
                result.coverage,
                result.reason,
                stamp.unwrap_or_default(),
                file
            ],
        )?;
        Ok(Some(result))
    }

    /// What to tell of a database that an older version of the agent wrote and
    /// a current one converts. Rule: docs/formats.md `database_older`.
    fn older(
        &self,
        why: &Refused,
        db: &Database,
        path: &Path,
        deadline: Option<Instant>,
    ) -> Option<&'static str> {
        let Refused::Lacks { tables, .. } = why else {
            return None;
        };
        let has = |name| tables.iter().any(|table| table == name);
        if !has(db.tables[0].0) {
            return has(db.older.0).then_some(db.older.1);
        }
        // Without `session_part`, only the upgrades OpenCode has run tell an
        // earlier database from one of a version that dropped the table.
        let (upgrades, _) =
            clone::open(path, &self.path, &[("migration", &["id"])], deadline).ok()?;
        let before = upgrades
            .query_row("SELECT max(id)<'20261029002625' FROM migration", [], |r| {
                r.get::<_, Option<bool>>(0)
            })
            .ok()??;
        before.then_some(
            "sessions of an OpenCode 2 from before 2026-10-29, which Sessidx does not read; updating OpenCode and starting it once upgrades them",
        )
    }

    fn previous(&self, file: i64) -> Result<HashMap<String, Previous>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT session_id,id,revision,started_at FROM transcripts WHERE file_id=?",
            )?
            .query_map([file], |r| {
                Ok((
                    r.get(0)?,
                    Previous {
                        id: r.get(1)?,
                        revision: r.get(2)?,
                        start: r.get(3)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(in crate::store) fn empty_database(
        &mut self,
        file: i64,
        deadline: Option<Instant>,
    ) -> Result<bool> {
        self.db.execute(
            "UPDATE files SET status='budget_exhausted',reason=NULL,stamp='' WHERE id=?",
            [file],
        )?;
        self.remove_sessions(self.previous(file)?, deadline)
    }

    fn remove_sessions(
        &mut self,
        removed: HashMap<String, Previous>,
        deadline: Option<Instant>,
    ) -> Result<bool> {
        for session in removed.into_values() {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(false);
            }
            let tx = self.db.transaction()?;
            delete_transcript(&tx, session.id)?;
            tx.commit()?;
        }
        Ok(true)
    }

    fn sessions(
        &mut self,
        file: i64,
        adapter: &'static Adapter,
        db: &Database,
        source: &Connection,
        deadline: Option<Instant>,
        written: &mut usize,
    ) -> Result<bool> {
        let parser = format!("{}:", RootKind::Agent(adapter).version());
        let mut previous = self.previous(file)?;
        let mut records = source.prepare(db.records).context(SourceRead)?;
        let mut list = source.prepare(db.sessions).context(SourceRead)?;
        let mut rows = list.query([]).context(SourceRead)?;
        while let Some(row) = rows.next().context(SourceRead)? {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(false);
            }
            let session = Label::new(
                row.get_ref(0)
                    .context(SourceRead)?
                    .as_str()
                    .context(SourceRead)?,
            );
            let old = previous.remove(&*session);
            let revision = row
                .get::<_, Option<String>>(1)
                .context(SourceRead)?
                .map(|change| format!("{parser}{change}"));
            let last = old.as_ref().and_then(|o| o.revision.as_deref());
            if last.is_some() && last == revision.as_deref() {
                continue;
            }
            let tx = self.db.transaction()?;
            let mut transcript = Transcript::new(
                adapter,
                State {
                    session_id: session,
                    ..State::default()
                },
            );
            transcript.parse(
                &(adapter.record)(
                    row.get_ref(2)
                        .context(SourceRead)?
                        .as_bytes()
                        .context(SourceRead)?,
                )
                .context(SourceRead)?,
            );
            let id = if let Some(old) = &old {
                if last.is_some_and(|r| !r.starts_with(&parser)) {
                    tx.prepare_cached(
                        "UPDATE files SET records_indexed=records_indexed-
                         (SELECT count(*) FROM records WHERE transcript_id=?) WHERE id=?",
                    )?
                    .execute([old.id, file])?;
                    delete_from(&tx, old.id, 0)?;
                }
                old.id
            } else {
                tx.prepare_cached(
                    "INSERT INTO transcripts(file_id,path,agent,session_id,session_kind)
                     SELECT id,path||'#'||?1,source,?1,'unknown' FROM files WHERE id=?2",
                )?
                .execute(params![transcript.state.session_id, file])?;
                tx.last_insert_rowid()
            };
            let complete = read_session(
                &tx,
                id,
                transcript,
                &mut records,
                old.as_ref(),
                deadline,
                written,
            )?;
            tx.prepare_cached("UPDATE transcripts SET revision=? WHERE id=?")?
                .execute(params![revision.filter(|_| complete), id])?;
            tx.commit()?;
            if !complete {
                return Ok(false);
            }
        }
        self.remove_sessions(previous, deadline)
    }
}

fn read_session(
    tx: &Transaction,
    id: i64,
    transcript: Transcript,
    records: &mut Statement,
    old: Option<&Previous>,
    deadline: Option<Instant>,
    written: &mut usize,
) -> Result<bool> {
    let session = transcript.state.session_id.clone();
    let mut rows = records.query(params![session, 0]).context(SourceRead)?;
    let stored = stored_from(tx, id, 0)?;
    let before = stored.len();
    let mut reading = Reading::new(tx, id, transcript, stored);
    let mut errors = 0;
    let mut total = 0;
    let complete = loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break false;
        }
        let Some(row) = rows.next().context(SourceRead)? else {
            break true;
        };
        let line = row.get(0).context(SourceRead)?;
        let bytes = row
            .get_ref(1)
            .context(SourceRead)?
            .as_bytes_or_null()
            .context(SourceRead)?
            .unwrap_or_default();
        let length = bytes.len() as u64;
        let place = Place {
            offset: None,
            length,
            digest: sha256(&bytes[..bytes.len().min(MAX_RECORD)]),
        };
        if !reading.record(line, (bytes.len() <= MAX_RECORD).then_some(bytes), place)? {
            errors += 1
        }
        total += 1;
    };
    if !complete && reading.stored.len() != 0 {
        tx.execute(
            "UPDATE transcripts SET parse_errors=? WHERE id=?",
            params![errors, id],
        )?;
    } else {
        if let Some((line, ..)) = reading.stored.next() {
            delete_from(tx, id, line)?
        }
        reading.finish(old.map(|o| (&*session, &o.start)), errors)?;
        tx.prepare_cached(
            "UPDATE files SET records_indexed=records_indexed+?
             WHERE id=(SELECT file_id FROM transcripts WHERE id=?)",
        )?
        .execute([total - before as i64, id])?;
        tx.prepare_cached("UPDATE index_identity SET written=written+? WHERE id=1")?
            .execute([reading.records as i64])?;
        *written += reading.records;
    }
    Ok(complete)
}
