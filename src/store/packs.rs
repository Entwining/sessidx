//! The archive's packs as places where logs are read once their originals are
//! gone. Rules: docs/formats.md `packed_log`, `packed_moved`, `pack_trouble`.

use super::{
    Refresh, Store,
    files::{FileCoverage, FileMeta, Look, Member},
};
use crate::{
    adapters::Adapter,
    archive::{self, AGENTS, Newer, Pack, REPLACED, Reader},
    discovery::{Presence, RootKind},
    sources::{Archive, Status},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

pub(super) type Checked = (i64, PathBuf, [u8; 32]);

fn expected(db: &Connection, path: &Path) -> rusqlite::Result<[u8; 32]> {
    db.prepare_cached("SELECT manifest_hash FROM packs WHERE path=?")?
        .query_row([path.to_string_lossy()], |r| r.get(0))
}

/// What a refresh found in the archive directory. It opens no pack.
pub(super) struct Listing {
    pub(super) seen: Archive,
    /// Includes known packs whose manifests still need indexing after a reset.
    new: BTreeSet<PathBuf>,
    /// Current path and indexed path, which can differ after a move.
    kept: Vec<(PathBuf, PathBuf)>,
    pub(super) missing: Vec<PathBuf>,
}

impl Listing {
    /// Why an index of these packs would lack what the index has now, if it
    /// would. Rule: docs/formats.md `pack_trouble`.
    /// Every pack is read whole for that, which takes seconds of the minutes
    /// that a rebuild does.
    pub(super) fn refuse_reset(&self, db: &Connection) -> Result<Vec<Checked>> {
        let path = self.seen.path.display();
        match &self.seen.presence {
            Presence::Unchecked(error) => anyhow::bail!(
                "the archive cannot be checked: cannot read {error}; make it readable, or pass --archive with the directory of the packs that remain"
            ),
            Presence::Missing if self.seen.given => {
                anyhow::bail!("nothing is at {path}, given as --archive; correct the path")
            }
            Presence::Missing if self.seen.held => anyhow::bail!(
                "the archive {path} is missing but holds indexed sessions; restore or mount it, or pass --archive with the directory of the packs that remain"
            ),
            Presence::Present if !self.seen.given && !self.missing.is_empty() => anyhow::bail!(
                "the pack {} is missing but holds indexed sessions; put it back, or pass --archive {path} to rebuild from the packs that remain",
                self.missing[0].display()
            ),
            _ => {}
        }
        let mut checked = Vec::new();
        let hashes = db.column_exists(None, "packs", "manifest_hash")?;
        for (pack, old) in &self.kept {
            let read = Pack::open(pack).and_then(|read| {
                let hash = read.reader.manifest_hash()?;
                let time = read.manifest.sealed_at;
                read.check()?;
                Ok((hash, time))
            });
            let (hash, time) = match read {
                Ok(checked) => checked,
                Err(e) => {
                    ensure!(!e.is::<Newer>(), "{e:#}");
                    anyhow::bail!(
                        "the pack {} holds indexed sessions and cannot be read: {}; put a sound copy in its place, or move it out of the archive and pass --archive {path} to rebuild from the packs that remain",
                        pack.display(),
                        e.root_cause()
                    )
                }
            };
            if !self.seen.given {
                let same = if hashes {
                    expected(db, old)? == hash
                } else {
                    db.query_row(
                        "SELECT sealed_at='' OR sealed_at=? FROM packs WHERE path=?",
                        params![time.to_string(), old.to_string_lossy()],
                        |row| row.get(0),
                    )?
                };
                ensure!(
                    same,
                    "the pack {} is missing ({REPLACED}); put it back, or pass --archive {path} to rebuild from the packs that remain",
                    pack.display()
                );
            }
            let id = db.query_row(
                "SELECT id FROM packs WHERE path=?",
                [old.to_string_lossy()],
                |row| row.get(0),
            )?;
            checked.push((id, pack.clone(), hash));
        }
        Ok(checked)
    }

    /// Adds the packs that are gone to what the refresh could not read.
    pub(super) fn report(&self, report: &mut Refresh) {
        if matches!(self.seen.presence, Presence::Present) {
            let gone = |path: &PathBuf| {
                let reason = "nothing has its name".to_owned();
                (path.clone(), Status::Missing, reason)
            };
            report.problems.extend(self.missing.iter().map(gone));
        }
        report.archive = Some(self.seen.clone());
    }
}

/// Agents with multiple roots move logs between them without renaming them.
/// Rule: docs/formats.md `packed_moved`.
pub(crate) fn key<'p>(source: &str, path: &'p str) -> &'p str {
    let moves = crate::adapters::named(source).is_some_and(|a| a.roots.len() > 1);
    let name = moves
        .then(|| Path::new(path).file_name()?.to_str())
        .flatten();
    name.unwrap_or(path)
}

/// Changing the live log's agent can bring a packed copy back into use,
/// so look in the manifests even when the copy has no rows in `files`.
pub(super) fn recheck_moved(db: &Connection, source: &str, path: &str) -> Result<()> {
    db.prepare_cached(
        "UPDATE packs SET settled=0 WHERE id IN (SELECT pack_id FROM pack_members WHERE key=? AND source=? AND path<>?)",
    )?
    .execute([key(source, path), source, path])?;
    Ok(())
}

/// The newest copy without a live file. A path can change agents when a root
/// is corrected. Only within an agent can a key match a different path.
/// Files in `?1` have vanished but still have rows until the replacement is known.
/// A pack whose manifest is pending after an upgrade may hold the newest copy.
const WANTED: &str = "SELECT m.*,p.path AS pack_path,p.sealed_at
 FROM pack_members m JOIN packs p ON p.id=m.pack_id
 WHERE NOT EXISTS (SELECT 1 FROM files f
   WHERE (f.path=m.path OR f.key=m.key AND f.source=m.source)
   AND (f.pack_id IS NULL AND f.id NOT IN (SELECT value FROM json_each(?1))
        OR f.pack_id IN (SELECT id FROM packs WHERE sealed_at='')))
  AND NOT EXISTS (SELECT 1 FROM pack_members n JOIN packs q ON q.id=n.pack_id
   WHERE (n.path=m.path OR n.key=m.key AND n.source=m.source)
   AND (q.sealed_at,q.path)>(p.sealed_at,p.path))";

struct Wanted {
    pack: i64,
    path: PathBuf,
    name: String,
    copy: Copy,
}

pub(super) struct Copy {
    pub(super) offset: u64,
    pub(super) length: u64,
    /// The original file's timestamp in [`Look::modified`] format.
    pub(super) modified: String,
    /// Bytes omitted from the original log.
    pub(super) emptied: u64,
}

/// What `packs.settled` says of a pack whose logs are all read as this version
/// reads them.
fn settled() -> i64 {
    AGENTS.iter().map(|a| RootKind::Agent(a).version()).sum()
}

fn archived(source: &str) -> bool {
    AGENTS.iter().any(|agent| agent.name == source)
}

impl Store {
    /// Lists the archive this store was given, or else the one its packs were
    /// read from; `None` when there is neither.
    pub(super) fn list_packs(&self) -> Result<Option<Listing>> {
        // An index that is about to be replaced can have other columns.
        let mut known: Vec<(PathBuf, bool)> = Vec::new();
        if self.db.column_exists(None, "packs", "sealed_at")? {
            let mut packs = self
                .db
                .prepare("SELECT path,sealed_at<>'' FROM packs ORDER BY path")?;
            let packs = packs.query_map([], |r| Ok((r.get::<_, String>(0)?.into(), r.get(1)?)))?;
            known = packs.collect::<rusqlite::Result<_>>()?;
        }
        let (path, given) = match &self.archive {
            Some(archive) => (archive.path.clone(), archive.given),
            None => match known.last().and_then(|(path, _)| path.parent()) {
                Some(parent) => (parent.to_owned(), false),
                None => return Ok(None),
            },
        };
        let (mut presence, mut new) = (Presence::Missing, BTreeSet::new());
        match archive::sealed(&path) {
            Ok(Some(sealed)) => (presence, new) = (Presence::Present, sealed.into_iter().collect()),
            Ok(None) => {}
            Err(e) => {
                presence = Presence::Unchecked(format!("{}: {}", path.display(), e.root_cause()));
            }
        }
        let held = !known.is_empty();
        let (mut kept, mut missing) = (Vec::new(), Vec::new());
        for (old, read) in known {
            // By name so that an archive can be moved.
            let pack = path.join(old.file_name().context("a pack has a name")?);
            let present = if read {
                new.remove(&pack)
            } else {
                new.contains(&pack)
            };
            if present {
                kept.push((pack, old));
            } else {
                missing.push(pack);
            }
        }
        Ok(Some(Listing {
            seen: Archive {
                path,
                given,
                presence,
                held,
            },
            new,
            kept,
            missing,
        }))
    }

    /// Returns false while a missing log could be in an unindexed pack.
    pub(super) fn read_manifests(
        &mut self,
        listing: &Listing,
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<bool> {
        let mut whole =
            listing.missing.is_empty() && !matches!(listing.seen.presence, Presence::Unchecked(_));
        for (path, old) in listing.kept.iter().filter(|(path, old)| path != old) {
            let paths = [path, old].map(|path| path.to_string_lossy());
            self.db
                .execute("UPDATE packs SET path=? WHERE path=?", paths)?;
        }
        for path in &listing.new {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(path);
                return Ok(false);
            }
            let pack = Pack::open(path).and_then(|pack| {
                let manifest = &pack.manifest;
                ensure!(
                    manifest.members.iter().all(|m| manifest
                        .location(m)
                        .is_some_and(|(agent, ..)| archived(agent))),
                    Newer("sessions of another agent".into())
                );
                Ok(pack)
            });
            let (status, reason) = match pack {
                Ok(pack) => {
                    if self.add_pack(path, pack)? {
                        continue;
                    }
                    (Status::Missing, REPLACED.into())
                }
                Err(e) => match e.downcast_ref::<Newer>() {
                    Some(newer) => (Status::Unsupported, newer.to_string()),
                    None => (Status::Unreadable, e.root_cause().to_string()),
                },
            };
            whole = false;
            report.problems.push((path.clone(), status, reason));
        }
        Ok(whole)
    }

    /// A rebuild can stop after saving the digest and before adding any member.
    fn add_pack(&mut self, path: &Path, pack: Pack) -> Result<bool> {
        let hash = pack.reader.manifest_hash()?;
        let manifest = pack.manifest;
        let tx = self.db.transaction()?;
        let add = "INSERT INTO packs(path,sealed_at,manifest_hash) VALUES (?,?,?)
                   ON CONFLICT(path) DO UPDATE SET sealed_at=excluded.sealed_at,settled=0
                   WHERE packs.manifest_hash=excluded.manifest_hash RETURNING id";
        let sealed_at = format!("{:.9}", manifest.sealed_at);
        let values = (path.to_string_lossy(), sealed_at, hash);
        let Some(pack) = tx
            .query_row(add, values, |r| r.get::<_, i64>(0))
            .optional()?
        else {
            return Ok(false);
        };
        for member in &manifest.members {
            let Some((agent, original)) = manifest.transcript(member) else {
                continue;
            };
            let original = original.to_string_lossy();
            let emptied = member.original().length - member.digest.length;
            let modified = Look::modified(
                member.modified.as_second(),
                member.modified.subsec_nanosecond().into(),
            );
            tx.prepare_cached("INSERT INTO pack_members(pack_id,byte_off,byte_len,modified,emptied,source,path,key) VALUES (?,?,?,?,?,?,?,?)")?
                .execute(params![pack, member.offset, member.digest.length, modified, emptied, agent, original, key(agent, &original)])?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Return logs safe to delete and leave possible replacements in `vanished`.
    pub(super) fn keep_packed(
        &mut self,
        vanished: &mut Vec<(i64, String)>,
        existing: &HashMap<String, FileMeta>,
        whole: bool,
    ) -> Result<Vec<(i64, String)>> {
        let mut gone = Vec::new();
        if vanished.is_empty() {
            return Ok(gone);
        }
        let tx = self.db.transaction()?;
        let mut unsettle = tx.prepare(
            "UPDATE packs SET settled=0 WHERE id IN (SELECT m.pack_id FROM pack_members m
             JOIN files f ON f.path=m.path OR f.key=m.key AND f.source=m.source WHERE f.id=?)",
        )?;
        for (id, path) in std::mem::take(vanished) {
            if unsettle.execute([id])? > 0 || !whole && archived(&existing[&path].source) {
                vanished.push((id, path));
            } else {
                gone.push((id, path));
            }
        }
        drop(unsettle);
        tx.commit()?;
        Ok(gone)
    }

    /// Failed packs must stay unsettled so the next refresh retries them.
    pub(super) fn settle_packs(
        &mut self,
        vanished: &[(i64, String)],
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<()> {
        let unsettled = "SELECT count(*) FROM packs WHERE settled<>?";
        if self
            .db
            .query_row(unsettled, [settled()], |r| r.get::<_, i64>(0))?
            == 0
        {
            return Ok(());
        }
        let vanished = serde_json::to_string(&Vec::from_iter(vanished.iter().map(|(id, _)| id)))?;
        for (id, path) in self.elsewhere(&vanished)? {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(Path::new(&path));
                return Ok(());
            }
            self.delete_file(id)?;
        }
        let mut failed = HashSet::new();
        for agent in AGENTS {
            let wanted = self.wanted(agent, &vanished)?;
            for logs in wanted.chunk_by(|a, b| a.pack == b.pack) {
                let path = &logs[0].path;
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    report.leave(path);
                    return Ok(());
                }
                let mut fail = |report: &mut Refresh, status, reason| {
                    if failed.insert(logs[0].pack)
                        && !report.problems.iter().any(|(file, ..)| file == path)
                    {
                        report.problems.push((path.clone(), status, reason));
                    }
                };
                let hash = expected(&self.db, path)?;
                let read = Reader::open(path).and_then(|r| Ok((r.manifest_hash()?, r)));
                let mut reader = match read {
                    Ok((found, reader)) if hash == found => reader,
                    Ok(_) => {
                        fail(report, Status::Missing, REPLACED.into());
                        continue;
                    }
                    Err(e) => {
                        fail(report, Status::Unreadable, e.root_cause().to_string());
                        continue;
                    }
                };
                for log in logs {
                    let copy = &log.copy;
                    if let Err(e) = reader.sound(copy.offset, copy.length) {
                        fail(report, Status::Unreadable, e.to_string());
                        continue;
                    }
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        report.leave(path);
                        return Ok(());
                    }
                    let (kind, name) = (RootKind::Agent(agent), Path::new(&log.name));
                    let member = Member::new(log.pack, &mut reader, copy);
                    let old = FileMeta::named(&self.db, &log.name)?;
                    let indexed = self.index_member(kind, name, member, old.as_ref(), deadline)?;
                    let coverage = indexed.coverage;
                    report.add(name, indexed);
                    if coverage == FileCoverage::BudgetExhausted {
                        report.leave(name);
                        return Ok(());
                    }
                }
            }
        }
        self.db.execute(
            "UPDATE packs SET settled=? WHERE id NOT IN (SELECT value FROM json_each(?))",
            params![settled(), serde_json::to_string(&failed)?],
        )?;
        Ok(())
    }

    /// A missing manifest after an interrupted upgrade cannot prove a path superseded.
    fn elsewhere(&self, vanished: &str) -> Result<Vec<(i64, String)>> {
        let sql = format!(
            "SELECT f.id,f.path FROM files f
             WHERE (f.pack_id IN (SELECT id FROM packs WHERE sealed_at<>'')
                OR f.id IN (SELECT value FROM json_each(?1)) AND EXISTS
                   (SELECT 1 FROM pack_members m WHERE f.path=m.path OR f.key=m.key AND f.source=m.source))
              AND f.path NOT IN (SELECT path FROM ({WANTED}))"
        );
        let files = self
            .db
            .prepare(&sql)?
            .query_map([vanished], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(files)
    }

    fn wanted(&self, agent: &'static Adapter, vanished: &str) -> Result<Vec<Wanted>> {
        let sql = format!(
            "SELECT m.pack_id,m.pack_path,m.path,m.byte_off,m.byte_len,m.modified,m.emptied FROM ({WANTED}) m
             LEFT JOIN files f ON f.path=m.path AND f.pack_id=m.pack_id AND f.parser=?3 AND f.status<>'budget_exhausted'
             WHERE m.source=?2 AND f.id IS NULL ORDER BY m.sealed_at DESC,m.pack_path,m.byte_off"
        );
        let version = RootKind::Agent(agent).version();
        let wanted = self
            .db
            .prepare(&sql)?
            .query_map(params![vanished, agent.name, version], |r| {
                Ok(Wanted {
                    pack: r.get(0)?,
                    path: PathBuf::from(r.get::<_, String>(1)?),
                    name: r.get(2)?,
                    copy: Copy {
                        offset: r.get(3)?,
                        length: r.get(4)?,
                        modified: r.get(5)?,
                        emptied: r.get(6)?,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(wanted)
    }
}
