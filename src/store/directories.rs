use super::Store;
use crate::{
    adapters::Directories,
    clone,
    discovery::{Root, RootKind},
    redaction::Label,
};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::{collections::HashMap, path::Path, time::Instant};

impl Store {
    /// A failed lookup leaves the directory NULL. No record's meaning
    /// depends on it. Rules: docs/formats.md `agy_directory`, `agy_directory_retry`.
    pub(super) fn fill_directories(
        &mut self,
        roots: &[Root],
        deadline: Option<Instant>,
    ) -> Result<()> {
        for root in roots {
            let RootKind::Agent(adapter) = root.source else {
                continue;
            };
            let Some(source) = adapter.directories else {
                continue;
            };
            let database = root.path.join(source.file);
            let Ok(look) = clone::Look::of(&database) else {
                continue;
            };
            let without: Vec<(i64, String)> = self
                .db
                .prepare(
                    "SELECT id,session_id,path FROM transcripts WHERE agent=?1 AND cwd IS NULL
                     AND (revision IS NULL OR revision IS NOT ?2)",
                )?
                .query_map(params![adapter.name, look.stamp()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
                })?
                .filter(|row| {
                    row.as_ref()
                        .map_or(true, |(.., path)| Path::new(path).starts_with(&root.path))
                })
                .map(|row| row.map(|(id, session, _)| (id, session)))
                .collect::<rusqlite::Result<_>>()?;
            if without.is_empty() {
                continue;
            }
            let Ok((database, snapshot)) =
                clone::open(&database, &self.path, source.tables, deadline)
            else {
                continue;
            };
            let Ok(stated) = stated(&database, source) else {
                continue;
            };
            // Remember the snapshot we actually read, even for an absent
            // summary. The log may never change again.
            let stamp = snapshot.stamp();
            let tx = self.db.transaction()?;
            for (id, session) in without {
                tx.prepare_cached(
                    "UPDATE transcripts SET cwd=?2,revision=CASE WHEN ?2 IS NULL THEN ?3 END WHERE id=?1",
                )?
                    .execute(params![id, stated.get(&session), stamp])?;
            }
            tx.commit()?;
        }
        Ok(())
    }
}

/// The directory of each session the database states one for.
fn stated(database: &Connection, source: &Directories) -> rusqlite::Result<HashMap<String, Label>> {
    let mut statement = database.prepare(source.statement)?;
    let mut rows = statement.query([])?;
    let mut stated = HashMap::new();
    while let Some(row) = rows.next()? {
        if let (Ok(session), Ok(text)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str())
            && let Some(directory) = (source.directory)(text)
        {
            stated.insert(session.to_owned(), Label::new(&directory));
        }
    }
    Ok(stated)
}
