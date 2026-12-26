//! What the directories below the session roots held, so that a refresh reads
//! only those that changed. Rule: docs/formats.md `stored_list`.

use super::{Look, Store};
use crate::discovery::{Directories, Directory, names};
use anyhow::Result;
use rusqlite::params;
use std::{collections::HashSet, ffi::OsStr, path::PathBuf};

impl Store {
    /// What earlier refreshes kept; nothing for a `reset`.
    pub(super) fn known_directories(&self, reset: bool) -> Result<Directories> {
        if reset || !self.db.table_exists(None, "listed_directories")? {
            return Ok(Directories::new());
        }
        Ok(self
            .db
            .prepare("SELECT path,logs,directories,dev,inode,size,stamp FROM listed_directories")?
            .query_map([], |r| {
                let (logs, directories, look) = (r.get(1)?, r.get(2)?, Look::read(r, 3)?);
                let directory = Directory {
                    look,
                    logs,
                    directories,
                };
                Ok((r.get(0)?, directory))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps what the directories of `listed` hold in place of what they held
    /// before, and nothing of what is no longer in them.
    pub(super) fn keep_directories(&mut self, listed: Vec<(PathBuf, Directory)>) -> Result<()> {
        let tx = self.db.transaction()?;
        for (path, now) in listed {
            let (path, look) = (path.to_string_lossy(), &now.look);
            let there: HashSet<_> = names(&now.directories).collect();
            // `0` is the character after `/`.
            let below: Vec<String> = tx
                .prepare_cached(
                    "SELECT path FROM listed_directories WHERE path>?1||'/' AND path<?1||'0'",
                )?
                .query_map([&path], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for row in below {
                let name = row[path.len() + 1..].split('/').next().unwrap_or_default();
                if !there.contains(OsStr::new(name)) {
                    tx.prepare_cached("DELETE FROM listed_directories WHERE path=?")?
                        .execute([row])?;
                }
            }
            tx.prepare_cached("INSERT OR REPLACE INTO listed_directories(path,logs,directories,dev,inode,size,stamp) VALUES (?,?,?,?,?,?,?)")?
                .execute(params![path, now.logs, now.directories, look.dev, look.inode, look.size, look.stamp])?;
        }
        Ok(tx.commit()?)
    }
}
