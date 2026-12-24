//! The archive's packs as places where logs are read once their originals are
//! gone. Rules: docs/formats.md `packed_log`, `packed_moved`, `pack_trouble`.

use super::{
    Refresh, Store,
    files::{FileCoverage, FileMeta, Held, Look, Member},
};
use crate::{
    archive::{self, AGENTS, Newer, Pack, Reader, Table},
    discovery::{Presence, RootKind},
    sources::{Archive, Status},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::Instant,
};

/// What a refresh found in the archive directory. It opens no pack.
pub(super) struct Listing {
    pub(super) seen: Archive,
    packs: Vec<(PathBuf, Look)>,
    /// The packs that were read before and whose names are there now, each with
    /// when it was sealed.
    kept: Vec<(PathBuf, String)>,
    /// The packs that were read before and are not there now.
    missing: Vec<PathBuf>,
}

impl Listing {
    /// Why an index of these packs would lack what the index has now, if it
    /// would. Rule: docs/formats.md `pack_trouble`.
    /// Every pack is read whole for that, which takes seconds of the minutes
    /// that a rebuild does.
    pub(super) fn refuse_reset(&self) -> Result<()> {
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
        for (pack, sealed_at) in &self.kept {
            let name = pack.display();
            let read = Pack::open(pack).and_then(|read| read.check().map(|()| read));
            match read {
                Err(e) => anyhow::bail!(
                    "the pack {name} holds indexed sessions and cannot be read: {}; put a sound copy in its place, or move it out of the archive and pass --archive {path} to rebuild from the packs that remain",
                    e.root_cause()
                ),
                Ok(read) if !self.seen.given && !same(sealed_at, &read) => anyhow::bail!(
                    "the pack {name} holds indexed sessions and is gone, and another pack has its name; rename that one and put the pack back, or pass --archive {path} to rebuild from the packs that remain"
                ),
                Ok(_) => {}
            }
        }
        Ok(())
    }

    /// Has an index that was just reset know the packs that the one before it
    /// had read, each still to be read again, so that a rebuild that is cut off
    /// goes on with them. Rule: docs/formats.md `pack_trouble`.
    pub(super) fn keep(&self, tx: &Transaction) -> Result<()> {
        for (pack, _) in &self.kept {
            tx.execute(
                "INSERT INTO packs(path,dev,inode,size,stamp,sealed_at) VALUES (?,0,0,0,'','')",
                [pack.to_string_lossy()],
            )?;
        }
        Ok(())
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

/// The logs whose rows are read from the agent's own file, but for `vanished`,
/// by the names of the agents that move them. A walk does not say it: it lists
/// a file that cannot be read, and none below a root that it cannot list.
/// Rule: docs/formats.md `packed_moved`.
struct Live(HashSet<(String, String)>);

impl Live {
    fn read(db: &Connection, vanished: &HashSet<&str>) -> Result<Self> {
        let mut names = HashSet::new();
        let mut files = db.prepare("SELECT source,path FROM files WHERE pack_id IS NULL")?;
        let mut rows = files.query([])?;
        while let Some(row) = rows.next()? {
            let (source, path): (String, String) = (row.get(0)?, row.get(1)?);
            if !vanished.contains(&*path)
                && let Some(name) = moving_name(&source, Path::new(&path))
            {
                names.insert((source, name.to_owned()));
            }
        }
        Ok(Self(names))
    }

    /// Whether the log at `path`, which is not there, is read at another place.
    fn moved(&self, source: &str, path: &Path) -> bool {
        moving_name(source, path)
            .is_some_and(|name| self.0.contains(&(source.to_owned(), name.to_owned())))
    }
}

/// The file name of a log that its agent can move to another directory, which
/// tells it from every other log of that agent. An agent with one session
/// directory moves none. Rule: docs/formats.md `packed_moved`.
fn moving_name<'p>(source: &str, path: &'p Path) -> Option<&'p str> {
    crate::adapters::named(source).filter(|a| a.roots.len() > 1)?;
    path.file_name()?.to_str()
}

/// A pack that was read, as the index knows it.
struct Known {
    id: i64,
    path: PathBuf,
    look: Look,
    sealed_at: String,
    settled: i64,
}

/// Whether `pack` is the one that was read under its name, sealed at
/// `sealed_at`, which a reset forgets. Rule: docs/formats.md `pack_replaced`.
fn same(sealed_at: &str, pack: &Pack) -> bool {
    sealed_at.is_empty() || sealed_at == pack.manifest.sealed_at.to_string()
}

/// Opens the pack at `path` for a caller that has its catalog, if the file is
/// still the one that `look` describes.
pub(crate) fn open_known(path: &Path, look: &Look) -> Result<File> {
    let file = File::open(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => anyhow::anyhow!("it is gone"),
        _ => e.into(),
    })?;
    let now = Look::of(&file.metadata()?);
    anyhow::ensure!(now == *look, "it is not the file that was read");
    Ok(file)
}

/// What `packs.settled` says of a pack whose logs are all read as this version
/// reads them.
fn settled() -> i64 {
    AGENTS.iter().map(|a| RootKind::Agent(a).version()).sum()
}

fn known(db: &Connection) -> Result<Vec<Known>> {
    Ok(db
        .prepare_cached("SELECT id,path,sealed_at,settled,dev,inode,size,stamp FROM packs ORDER BY sealed_at DESC,path DESC")?
        .query_map([], |r| {
            Ok(Known {
                id: r.get(0)?,
                path: PathBuf::from(r.get::<_, String>(1)?),
                sealed_at: r.get(2)?,
                settled: r.get(3)?,
                look: Look::read(r, 4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The pack that holds the latest copy of a log, and whether under this path.
/// Two files of one name in one pack were there at once, so they are two logs.
fn latest(db: &Connection, source: &str, path: &str) -> Result<Option<(i64, bool)>> {
    Ok(db
        .prepare_cached(
            "SELECT m.pack_id,m.path=?1 FROM pack_members m JOIN packs p ON p.id=m.pack_id
             WHERE m.path=?1 OR (m.file_name=?2 AND m.source=?3)
             ORDER BY p.sealed_at DESC,p.path DESC,m.path=?1 DESC LIMIT 1",
        )?
        .query_row(
            params![path, moving_name(source, Path::new(path)), source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Has the packs settled again that gave rows to a log which is now found at
/// `path`, live or in another pack. Rule: docs/formats.md `packed_moved`.
pub(super) fn replace_moved(db: &Connection, source: &str, path: &Path) -> Result<()> {
    if let Some(name) = moving_name(source, path) {
        db.prepare_cached(
            "UPDATE packs SET settled=0 WHERE id IN
             (SELECT f.pack_id FROM pack_members m JOIN files f ON f.path=m.path
              WHERE m.file_name=? AND m.source=? AND m.path<>? AND f.pack_id IS NOT NULL)",
        )?
        .execute(params![name, source, path.to_string_lossy()])?;
    }
    Ok(())
}

impl Store {
    /// Lists the archive this store was given, or else the one its packs were
    /// read from; `None` when there is neither.
    pub(super) fn list_packs(&self) -> Result<Option<Listing>> {
        // An index that is about to be replaced can have other columns.
        let known: Vec<(PathBuf, String)> = if self.db.table_exists(None, "packs")? {
            self.db
                .prepare("SELECT path,sealed_at FROM packs ORDER BY path")?
                .query_map([], |r| {
                    Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?
        } else {
            Vec::new()
        };
        let (path, given) = match &self.archive {
            Some(archive) => (archive.path.clone(), archive.given),
            None => match known.last().and_then(|(path, _)| path.parent()) {
                Some(parent) => (parent.to_owned(), false),
                None => return Ok(None),
            },
        };
        let unchecked = |path: &Path, e: &dyn std::fmt::Display| {
            Presence::Unchecked(format!("{}: {e}", path.display()))
        };
        let mut presence = match path.try_exists() {
            Ok(true) => Presence::Present,
            Ok(false) => Presence::Missing,
            Err(e) => unchecked(&path, &e),
        };
        let mut packs = Vec::new();
        if matches!(presence, Presence::Present) {
            match archive::sealed(&path) {
                Ok(sealed) => {
                    for pack in sealed {
                        match fs::metadata(&pack) {
                            Ok(meta) => packs.push((pack, Look::of(&meta))),
                            Err(e) => presence = unchecked(&pack, &e),
                        }
                    }
                }
                Err(e) => presence = unchecked(&path, &e.root_cause()),
            }
        }
        let held = !known.is_empty();
        let (mut kept, mut missing) = (Vec::new(), Vec::new());
        for (old, sealed_at) in known {
            let Some(name) = old.file_name() else {
                continue;
            };
            let old = path.join(name);
            if packs.iter().any(|(pack, _)| *pack == old) {
                kept.push((old, sealed_at));
            } else {
                missing.push(old);
            }
        }
        Ok(Some(Listing {
            seen: Archive {
                path,
                given,
                presence,
                held,
            },
            packs,
            kept,
            missing,
        }))
    }

    /// Reads the manifests of the packs that are new or no longer look as they
    /// did, and returns whether the index now knows every pack there is. While
    /// it does not, a log that is gone may be in the one it does not know.
    pub(super) fn read_manifests(
        &mut self,
        listing: &Listing,
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<bool> {
        let mut whole =
            listing.missing.is_empty() && !matches!(listing.seen.presence, Presence::Unchecked(_));
        let known = known(&self.db)?;
        for (path, look) in &listing.packs {
            let old = known
                .iter()
                .find(|k| k.path.file_name() == path.file_name());
            if old.is_some_and(|old| old.path == *path && old.look == *look) {
                continue;
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(path);
                return Ok(false);
            }
            if let Err((status, reason)) = self.read_manifest(path, look, old)? {
                whole = false;
                report.problems.push((path.clone(), status, reason));
            }
        }
        Ok(whole)
    }

    /// The inner error is the pack's, whose catalog then stays as it was. `old`
    /// is the pack that was read under its name. Rule: docs/formats.md
    /// `pack_replaced`.
    fn read_manifest(
        &mut self,
        path: &Path,
        look: &Look,
        old: Option<&Known>,
    ) -> Result<Result<(), (Status, String)>> {
        let newer = |e: &Newer| Ok(Err((Status::Unsupported, e.to_string())));
        let pack = match Pack::open(path) {
            Ok(pack) => pack,
            Err(e) => {
                return match e.downcast_ref::<Newer>() {
                    Some(e) => newer(e),
                    None => Ok(Err((Status::Unreadable, e.root_cause().to_string()))),
                };
            }
        };
        if old.is_some_and(|old| !same(&old.sealed_at, &pack)) {
            let reason = "another pack has its name, and is not read until it is renamed";
            return Ok(Err((Status::Missing, reason.into())));
        }
        let manifest = pack.manifest;
        if manifest.roots.values().any(|root| root.is_relative()) {
            let reason = "an unreleased Sessidx packed it by a relative --root, which does not say where its logs were; move it to a directory of its own, run `sessidx archive pack` again for the logs that are still there, and get the others with `sessidx archive restore`";
            return Ok(Err((Status::Unsupported, reason.into())));
        }
        let tx = self.db.transaction()?;
        let name = path.to_string_lossy();
        let sealed_at = manifest.sealed_at.to_string();
        let pack = match old {
            Some(&Known { id, .. }) => {
                tx.execute("DELETE FROM pack_members WHERE pack_id=?", [id])?;
                tx.execute(
                    "UPDATE packs SET path=?,dev=?,inode=?,size=?,stamp=?,sealed_at=?,settled=0 WHERE id=?",
                    params![name, look.dev, look.inode, look.size, look.stamp, sealed_at, id],
                )?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO packs(path,dev,inode,size,stamp,sealed_at) VALUES (?,?,?,?,?,?)",
                    params![name, look.dev, look.inode, look.size, look.stamp, sealed_at],
                )?;
                tx.last_insert_rowid()
            }
        };
        for member in manifest.members.iter().filter(|m| m.transcript) {
            let place = manifest
                .place(member)
                .filter(|(agent, _)| AGENTS.iter().any(|a| a.name == *agent));
            let Some((agent, original)) = place else {
                return newer(&Newer("sessions of another agent".into()));
            };
            let length = member.digest.length;
            let emptied = member.original().length.saturating_sub(length);
            let modified = Look::modified(
                member.modified.as_second(),
                member.modified.subsec_nanosecond().into(),
            );
            tx.prepare_cached("INSERT INTO pack_members(pack_id,byte_off,byte_len,modified,emptied,source,path,file_name) VALUES (?,?,?,?,?,?,?,?)")?
                .execute(params![pack, member.offset, length, modified, emptied, agent, original.to_string_lossy(), moving_name(agent, &original)])?;
            replace_moved(&tx, agent, &original)?;
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Tells the logs of `vanished` that a pack holds from those that are gone
    /// for good, which it returns. The packs of the others are to be settled
    /// again.
    pub(super) fn keep_packed(
        &mut self,
        vanished: &mut Vec<(i64, String)>,
        source: impl Fn(&str) -> String,
        whole: bool,
    ) -> Result<Vec<(i64, String)>> {
        if vanished.is_empty() {
            return Ok(Vec::new());
        }
        let paths = vanished.iter().map(|(_, path)| path.as_str()).collect();
        let live = Live::read(&self.db, &paths)?;
        let mut gone = Vec::new();
        let mut kept = Vec::new();
        let mut packs = BTreeSet::new();
        for (id, path) in vanished.drain(..) {
            let source = source(&path);
            if !AGENTS.iter().any(|a| a.name == source) || live.moved(&source, Path::new(&path)) {
                gone.push((id, path));
                continue;
            }
            match latest(&self.db, &source, &path)? {
                Some((pack, same)) => {
                    packs.insert(pack);
                    if same { &mut kept } else { &mut gone }.push((id, path));
                }
                None if whole => gone.push((id, path)),
                None => {}
            }
        }
        *vanished = kept;
        // Before any row goes, so that a refresh that is cut off comes back.
        let tx = self.db.transaction()?;
        for pack in packs {
            tx.prepare_cached("UPDATE packs SET settled=0 WHERE id=?")?
                .execute([pack])?;
        }
        tx.commit()?;
        Ok(gone)
    }

    /// Reads from the packs, the latest first, the logs that no agent's file
    /// holds: those that the index lacks, those of `vanished`, and those that
    /// an earlier parser or an older copy gave their rows.
    pub(super) fn settle_packs(
        &mut self,
        vanished: &[(i64, String)],
        deadline: Option<Instant>,
        report: &mut Refresh,
    ) -> Result<()> {
        let mut packs = known(&self.db)?;
        packs.retain(|pack| pack.settled != settled());
        if packs.is_empty() {
            return Ok(());
        }
        let vanished: HashSet<&str> = vanished.iter().map(|(_, path)| path.as_str()).collect();
        let live = Live::read(&self.db, &vanished)?;
        for pack in packs {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(&pack.path);
                return Ok(());
            }
            let mut problem = None;
            if !self.settle_pack(&pack, &vanished, &live, deadline, report, &mut problem)? {
                return Ok(());
            }
            if let Some(reason) = problem
                && !report.problems.iter().any(|(path, ..)| *path == pack.path)
            {
                report
                    .problems
                    .push((pack.path, Status::Unreadable, reason));
            }
        }
        Ok(())
    }

    /// Returns whether time was left. `problem` is the first reason why the
    /// pack could not be read.
    fn settle_pack(
        &mut self,
        pack: &Known,
        vanished: &HashSet<&str>,
        live: &Live,
        deadline: Option<Instant>,
        report: &mut Refresh,
        problem: &mut Option<String>,
    ) -> Result<bool> {
        let members: Vec<(String, String, Held)> = self
            .db
            .prepare_cached("SELECT path,source,byte_off,byte_len,modified,emptied FROM pack_members WHERE pack_id=? ORDER BY byte_off")?
            .query_map([pack.id], |r| {
                let held = Held {
                    offset: r.get(2)?,
                    length: r.get(3)?,
                    modified: r.get(4)?,
                    emptied: r.get(5)?,
                };
                Ok((r.get(0)?, r.get(1)?, held))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut reader: Option<RefCell<Reader>> = None;
        let mut settled_now = true;
        for (name, source, held) in members {
            let path = Path::new(&name);
            let kind = RootKind::named(&source).context("unknown agent in pack_members")?;
            let file = FileMeta::named(&self.db, &name)?;
            // The agent's file is read, or lies under a root that is not now.
            if (file.as_ref()).is_some_and(|f| f.pack.is_none() && !vanished.contains(&*name)) {
                continue;
            }
            let copy = latest(&self.db, &source, &name)?;
            let replaced = live.moved(&source, path) || matches!(copy, Some((_, false)));
            if !replaced && copy != Some((pack.id, true)) {
                continue;
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.leave(path);
                return Ok(false);
            }
            if replaced {
                if let Some(file) = file {
                    self.delete_file(file.id)?;
                }
                continue;
            }
            let reader = match &reader {
                Some(reader) => reader,
                None => match open_known(&pack.path, &pack.look)
                    .and_then(|file| Ok(Table::read(&file)?.reader(file)))
                {
                    Ok(opened) => reader.insert(RefCell::new(opened)),
                    Err(e) => {
                        problem.get_or_insert(format!("{e:#}"));
                        return Ok(true);
                    }
                },
            };
            let member = Member::new(pack.id, &pack.sealed_at, reader, held);
            if file.as_ref().is_some_and(|f| f.describes(kind, &member)) {
                continue;
            }
            let indexed = self.index_member(kind, path, &member, file.as_ref(), deadline)?;
            let coverage = indexed.coverage;
            if let Some(reason) = report.add(path, indexed) {
                problem.get_or_insert(reason);
                settled_now = false;
            }
            if coverage == FileCoverage::BudgetExhausted {
                return Ok(false);
            }
        }
        if settled_now {
            self.db.execute(
                "UPDATE packs SET settled=? WHERE id=?",
                [settled(), pack.id],
            )?;
        }
        Ok(true)
    }
}
