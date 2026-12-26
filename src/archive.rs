//! The archive: the agents' own logs, but for the values that [`opaque`] names,
//! in packs that are written once. It is a copy of the evidence, not of the
//! index, and holds text that no redaction has passed, so nothing here prints
//! any. Rule: docs/formats.md `archive_pack`.
mod container;
mod opaque;
#[cfg(test)]
mod tests;
mod trees;

use crate::{discovery::Root, source};
use anyhow::{Context, Result, bail, ensure};
pub use container::FRAME;
use container::{Hashing, Writer};
pub(crate) use container::{Newer, Pack, Reader, ends};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Display,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};
pub(crate) use trees::AGENTS;
use trees::Original;

/// How long after its last activity a session tree is archived.
const AGE: Duration = Duration::from_secs(90 * 24 * 60 * 60);

pub(crate) const REPLACED: &str = "another pack has its name or its frame table is damaged";
const MANIFEST: &str = "sessidx-manifest.json";
/// The version of the manifest and of what a member's bytes are.
const VERSION: u32 = 1;
const EXTENSION: &str = ".tar.zst";
const UNSEALED: &str = "unsealed";
const NOTICE: &str = "reasoning that only the agent's vendor can read was left out of these files when they were archived, so the agent cannot continue the session from them as they are";

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub sealed_at: Timestamp,
    /// The rules by which values were emptied: [`opaque::NAME`].
    pub rules: String,
    /// The directory each root's label stood for when the pack was sealed.
    pub roots: BTreeMap<String, PathBuf>,
    /// In the order they have in the pack.
    pub members: Vec<Member>,
    /// What links in the sessions' directories led to in another's, by path.
    pub links: BTreeMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Member {
    pub path: String,
    /// The main session of its tree.
    pub session: String,
    /// Whether it is a transcript, not a file beside one.
    pub transcript: bool,
    /// Where its bytes start in the decoded pack.
    pub offset: u64,
    /// Of the bytes in the pack.
    #[serde(flatten)]
    pub digest: Digest,
    pub modified: Timestamp,
    /// Absent where the bytes in the pack are the original's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emptied: Option<Emptied>,
}

impl Member {
    /// The digest of the file the agent wrote, decoded.
    pub(crate) fn original(&self) -> &Digest {
        (self.emptied.as_ref()).map_or(&self.digest, |emptied| &emptied.original)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Emptied {
    #[serde(flatten)]
    pub count: Count,
    pub original: Digest,
}

/// Values emptied, and the bytes they had.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub values: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    pub length: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
pub struct Left {
    pub path: PathBuf,
    pub reason: String,
}

impl Left {
    fn new(path: &Path, reason: impl Display) -> Self {
        Self {
            path: path.to_path_buf(),
            reason: reason.to_string(),
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub pack: PathBuf,
    pub sessions: usize,
    pub members: usize,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emptied: Option<Count>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Summary {
    fn new<'a>(pack: &Path, members: impl IntoIterator<Item = &'a Member>) -> Self {
        let mut sessions = BTreeSet::new();
        let mut summary = Self {
            pack: pack.to_path_buf(),
            ..Self::default()
        };
        for member in members {
            sessions.insert(&member.session);
            summary.members += 1;
            summary.bytes += member.digest.length;
            if let Some(Emptied { count, .. }) = member.emptied {
                let sum = summary.emptied.get_or_insert_default();
                sum.values += count.values;
                sum.bytes += count.bytes;
            }
        }
        summary.sessions = sessions.len();
        summary
    }
}

/// `pack` and session `restore` take the last copy in file name order.
/// The index orders copies by the manifest's sealing time, then by path.
pub(crate) fn sealed(archive: &Path) -> Result<Option<Vec<PathBuf>>> {
    let entries = match fs::read_dir(archive) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        entries => entries.with_context(|| format!("cannot read {}", archive.display()))?,
    };
    let mut packs = entries
        .map(|entry| Ok(entry?.path()))
        .collect::<io::Result<Vec<_>>>()?;
    packs.retain(|path| path.to_str().is_some_and(|p| p.ends_with(EXTENSION)));
    packs.sort();
    Ok(Some(packs))
}

/// Field order groups logs for searches by month or project (`archive_order`).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Session {
    agent: &'static str,
    month: String,
    /// None when only a subagent named the main session.
    main_projects: Option<BTreeSet<String>>,
    id: String,
    files: Vec<Original>,
}

/// The latest copy of each file, including a rollout at its former path.
type Archived = HashMap<String, Member>;

fn member_key(path: &str) -> &str {
    let agent = path.split('/').next().unwrap_or_default();
    crate::store::log_key(agent, path)
}

enum Taken {
    Written(Member),
    /// The latest manifest already accounts for this file.
    Held,
    /// Omit the whole session and retry the pack (`archive_left`).
    Left(anyhow::Error),
}

impl Session {
    /// A pack error aborts the run even if the input also failed.
    fn write(
        &self,
        file: &Original,
        source: &source::Source,
        archived: &Archived,
        before: &mut Vec<u8>,
        pack: &mut Writer<File>,
    ) -> Result<Taken> {
        let previous = archived.get(member_key(&file.member));
        let read = || {
            if let Some(m) = previous
                && m.path == file.member
                && m.session == self.id
                && m.transcript == file.transcript
                && container::digest(source.records_from(0)?)? == *m.original()
            {
                return Ok(None);
            }
            source.records_from(0).map(Some)
        };
        let data = match read() {
            Ok(Some(data)) => data,
            Ok(None) => return Ok(Taken::Held),
            Err(e) => return Ok(Taken::Left(e.into())),
        };
        let modified = Timestamp::try_from(file.modified)?;
        let mut taking = Taking {
            rules: if file.transcript {
                opaque::rules(self.agent)
            } else {
                Vec::new()
            },
            data,
            transcript: file.transcript,
            before,
            original: Hashing::default(),
            stored: None,
            values: 0,
        };
        let mut broken = None;
        let (offset, length) = pack.append(&file.member, modified, |line| {
            taking.next(line).unwrap_or_else(|e| {
                broken = Some(e);
                false
            })
        })?;
        if let Some(e) = broken {
            return Ok(Taken::Left(e));
        }
        let original = taking.original.digest();
        let (digest, emptied) = match taking.stored {
            None => (original, None),
            Some(stored) => {
                let count = Count {
                    values: taking.values,
                    bytes: original.length - length,
                };
                (stored.digest(), Some(Emptied { count, original }))
            }
        };
        Ok(Taken::Written(Member {
            path: file.member.clone(),
            session: self.id.clone(),
            transcript: file.transcript,
            offset,
            digest,
            modified,
            emptied,
        }))
    }
}

struct Taking<'a> {
    data: Box<dyn BufRead + 'a>,
    transcript: bool,
    rules: Vec<&'static opaque::Rule>,
    before: &'a mut Vec<u8>,
    original: Hashing,
    /// The two hashes share their prefix until the first omission.
    stored: Option<Hashing>,
    values: u64,
}

impl Taking<'_> {
    fn next(&mut self, line: &mut Vec<u8>) -> Result<bool> {
        line.clear();
        if self.transcript {
            self.data.read_until(b'\n', line)?;
        } else {
            (&mut self.data).take(1 << 20).read_to_end(line)?;
        }
        let so_far = self.original.clone();
        self.original.write_all(line)?;
        let values = opaque::emptied(line, self.before, &self.rules)
            .context("what it would lack is more than the values left out")?;
        if values > 0 {
            self.values += values;
            self.stored.get_or_insert(so_far);
        }
        if let Some(stored) = &mut self.stored {
            stored.write_all(line)?;
        }
        Ok(!line.is_empty())
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub recent_sessions: usize,
    pub archived_files: usize,
    pub left: Vec<Left>,
    pub not_covered: BTreeSet<&'static str>,
}

pub fn pack(
    archive: &Path,
    roots: &[Root],
    given: bool,
    frame: usize,
) -> Result<(Option<Summary>, Report)> {
    pack_at(archive, roots, given, frame, SystemTime::now())
}

fn pack_at(
    archive: &Path,
    roots: &[Root],
    given: bool,
    frame: usize,
    now: SystemTime,
) -> Result<(Option<Summary>, Report)> {
    outside(archive, roots)?;
    let lock = lock(archive)?;
    for entry in fs::read_dir(archive)? {
        let entry = entry?;
        if entry.file_name() == UNSEALED && entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
        }
    }
    let mut found = trees::find(roots, given, archive)?;
    let sessions = idle(&mut found, now)?;
    let pack = write_pack(
        archive,
        &lock,
        &mut found,
        &sessions,
        now.try_into()?,
        frame,
    )?;
    Ok((pack, found.report))
}

fn idle(found: &mut trees::Found, now: SystemTime) -> Result<Vec<Session>> {
    let mut idle = Vec::new();
    for ((agent, id), mut files) in std::mem::take(&mut found.trees) {
        let tree = (agent, id);
        let broken = found.broken.remove(&tree);
        let written = files.iter().map(|file| file.modified).max();
        let written = written.expect("a tree has a file");
        if !now.duration_since(written).is_ok_and(|age| age >= AGE) {
            found.report.recent_sessions += 1;
        } else if let Some(left) = broken {
            found.report.left.extend(left);
        } else {
            files.sort_by(|a, b| a.member.cmp(&b.member));
            idle.push(Session {
                agent,
                month: Timestamp::try_from(written)?.strftime("%Y-%m").to_string(),
                main_projects: found.projects.remove(&tree),
                id: tree.1,
                files,
            });
        }
    }
    // A broken tree with no readable files has no known age.
    let broken = std::mem::take(&mut found.broken);
    found.report.left.extend(broken.into_values().flatten());
    idle.sort();
    Ok(idle)
}

fn write_pack(
    archive: &Path,
    lock: &File,
    found: &mut trees::Found,
    sessions: &[Session],
    now: Timestamp,
    frame: usize,
) -> Result<Option<Summary>> {
    let unsealed = archive.join(UNSEALED);
    let mut sessions = Vec::from_iter(sessions);
    let mut before = Vec::new();
    // Leave CPU for other work and bound the number of frame buffers.
    let processors = thread::available_parallelism().map_or(1, usize::from);
    let width = (processors / 2).clamp(1, 4);
    'pack: loop {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&unsealed)
            .with_context(|| {
                format!(
                    "cannot create {}. Choose another --archive",
                    unsealed.display()
                )
            })?;
        let mut pack = Writer::new(file, frame, width)?;
        let mut members = Vec::new();
        let mut read = Vec::new();
        let mut originals = Vec::new();
        // Keep side files last so searches can skip their frames.
        for transcripts in [true, false] {
            for (at, &session) in sessions.iter().enumerate() {
                for file in session.files.iter().filter(|f| f.transcript == transcripts) {
                    let taken = match file.open() {
                        Ok(source) => {
                            read.push((session, file, source.meta.len()));
                            session.write(file, &source, &found.archived, &mut before, &mut pack)?
                        }
                        Err(e) if trees::gone(&e) => continue,
                        Err(e) => Taken::Left(e.into()),
                    };
                    match taken {
                        Taken::Written(member) => {
                            originals.push((session, file));
                            members.push(member);
                        }
                        Taken::Held => {}
                        Taken::Left(e) => {
                            let left = Left::new(&file.path, format!("{e:#}"));
                            found.report.left.push(left);
                            sessions.remove(at);
                            fs::remove_file(&unsealed)?;
                            continue 'pack;
                        }
                    }
                }
                pack.end_session()?;
            }
        }
        found.report.archived_files = read.len() - members.len();
        let sealed = if members.is_empty() {
            fs::remove_file(&unsealed)?;
            None
        } else {
            let manifest = finish(&unsealed, pack, found, members, now)?;
            // A log can be rewritten without changing its length or mtime.
            let mut changed = BTreeSet::new();
            let mut exclude = |session, file: &Original, error: Option<io::Error>| {
                if changed.insert(session) {
                    let reason = error.map_or_else(
                        || "it changed while it was archived".to_owned(),
                        |e| e.to_string(),
                    );
                    found.report.left.push(Left::new(&file.path, reason));
                }
            };
            for ((session, file), member) in originals.into_iter().zip(&manifest.members) {
                let digest = || container::digest(file.open()?.records_from(0)?);
                match digest() {
                    Ok(now) if now == *member.original() => {}
                    other => exclude(session, file, other.err()),
                }
            }
            for &(session, file, length) in &read {
                if !file.is_still(length) {
                    exclude(session, file, None);
                }
            }
            if changed.is_empty() {
                Some(seal(&unsealed, &manifest)?)
            } else {
                sessions.retain(|s| !changed.contains(s));
                fs::remove_file(&unsealed)?;
                continue 'pack;
            }
        };
        lock.sync_all()?;
        for (_, file, length) in read {
            if !file.is_still(length) {
                let left = Left::new(&file.path, "it changed meanwhile");
                found.report.left.push(left);
            }
        }
        return Ok(sealed);
    }
}

fn finish(
    unsealed: &Path,
    pack: Writer<File>,
    found: &trees::Found,
    members: Vec<Member>,
    now: Timestamp,
) -> Result<Manifest> {
    let links = found
        .links
        .iter()
        .filter(|((_, id), ..)| members.iter().any(|m| m.session == *id));
    let manifest = Manifest {
        version: VERSION,
        sealed_at: now,
        rules: opaque::NAME.into(),
        roots: found.roots.clone(),
        links: links
            .map(|(_, link, target)| (link.clone(), target.clone()))
            .collect(),
        members,
    };
    pack.finish(&manifest)?.sync_all()?;
    Pack::open(unsealed)?.check()?;
    Ok(manifest)
}

fn seal(unsealed: &Path, manifest: &Manifest) -> Result<Summary> {
    let time = manifest.sealed_at.strftime("%Y-%m-%dT%H%M%S%.3fZ");
    let path = unsealed.with_file_name(format!("{time}{EXTENSION}"));
    ensure!(
        !path.try_exists()?,
        "{} exists already; run this again",
        path.display()
    );
    let size = fs::metadata(unsealed)?.len();
    fs::rename(unsealed, &path)?;
    let mut summary = Summary::new(&path, &manifest.members);
    summary.pack_bytes = Some(size);
    Ok(summary)
}

fn open_pack(path: &Path, recovery: &'static str) -> Result<Pack> {
    match Pack::open(path) {
        Err(e) if !e.is::<Newer>() => Err(e.context(recovery)),
        result => result,
    }
}

fn archived(archive: &Path) -> Result<Archived> {
    let mut archived = HashMap::new();
    for path in sealed(archive)?.into_iter().flatten() {
        let pack = open_pack(
            &path,
            "move the pack out of the archive and run this again, which archives what is still in the agents' directories",
        )?;
        for member in pack.manifest.members {
            archived.insert(member_key(&member.path).to_owned(), member);
        }
    }
    Ok(archived)
}

fn lock(archive: &Path) -> Result<File> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(archive)
        .with_context(|| format!("cannot create {}", archive.display()))?;
    let lock = File::open(archive)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(fs::TryLockError::WouldBlock) => {
            bail!("another sessidx archive pack is running; run this again when it has ended")
        }
        Err(e) => Err(e.into()),
    }
}

pub fn verify(archive: &Path) -> Result<Vec<Summary>> {
    let verify = |path: PathBuf| {
        let (mut summary, error) = match Pack::open(&path) {
            Ok(pack) => (
                Summary::new(&path, &pack.manifest.members),
                pack.check().err(),
            ),
            Err(e) => (Summary::new(&path, []), Some(e)),
        };
        summary.error = error.map(|e| format!("{e:#}"));
        summary
    };
    Ok(sealed(archive)?.into_iter().flatten().map(verify).collect())
}

/// Of a file archived more than once, a session gets the latest copy.
pub fn restore(archive: &Path, target: &str, to: &Path, roots: &[Root]) -> Result<Vec<Summary>> {
    let mut paths = sealed(archive)?.unwrap_or_default();
    let whole = target.ends_with(EXTENSION) && paths.iter().any(|path| path.ends_with(target));
    if whole {
        paths.retain(|path| path.ends_with(target));
    }
    let manifests = (paths.iter())
        .map(|path| {
            open_pack(
                path,
                "nothing was restored; restore a whole pack by its file name, or move the damaged one out of the archive",
            )
            .map(|pack| pack.manifest)
        })
        .collect::<Result<Vec<_>>>()?;
    let wanted = if whole {
        manifests
            .iter()
            .map(|manifest| manifest.members.iter().collect())
            .collect()
    } else {
        of_session(&manifests, target)
    };
    let mut selected = paths
        .iter()
        .zip(wanted)
        .filter(|(_, members)| !members.is_empty())
        .peekable();
    ensure!(
        selected.peek().is_some(),
        "the archive {} holds no {target}; name a pack by its file name, or a session by its main session's ID or the path of one of its files",
        archive.display()
    );
    prepare(to, roots)?;
    let mut restored = Vec::new();
    for (path, members) in selected {
        let mut pack = Reader::open(path)?;
        for member in &members {
            extract(pack.at(member.offset, member.digest.length), member, to)
                .with_context(|| format!("{} from {}", member.path, path.display()))?;
        }
        let mut summary = Summary::new(path, members);
        summary.notice = summary.emptied.map(|_| NOTICE);
        restored.push(summary);
    }
    Ok(restored)
}

fn of_session<'a>(manifests: &'a [Manifest], target: &str) -> Vec<Vec<&'a Member>> {
    // Codex's compressed rollouts are archived under their plain path.
    let plain = source::plain_path(Path::new(target));
    // A log whose first record was cut off may be of another session later.
    let named = manifests.iter().rev().find_map(|manifest| {
        manifest.members.iter().find(|member| {
            manifest.place(member).is_some_and(|(_, path)| {
                path == Path::new(target)
                    || Some(&path) == plain.as_ref() && manifest.transcript(member).is_some()
            })
        })
    });
    // Its old path identifies the file. Only its latest copy names its session.
    let named = named.map(|m| member_key(&m.path));
    let mut session = target;
    let mut taken = std::collections::HashSet::new();
    let mut wanted = vec![Vec::new(); manifests.len()];
    for (manifest, members) in manifests.iter().zip(&mut wanted).rev() {
        for member in &manifest.members {
            let key = member_key(&member.path);
            if taken.insert(key) {
                if named == Some(key) {
                    session = &member.session;
                }
                members.push(member);
            }
        }
    }
    for members in &mut wanted {
        members.retain(|m| m.session == session);
    }
    wanted
}

impl Manifest {
    /// The name of the agent that wrote a member, and where it kept it.
    pub fn place(&self, member: &Member) -> Option<(&str, PathBuf)> {
        let (agent, root, below) = self.location(member)?;
        Some((agent, root.join(below)))
    }

    /// Earlier packs also marked some side files as transcripts.
    pub(crate) fn transcript(&self, member: &Member) -> Option<(&str, PathBuf)> {
        if !member.transcript {
            return None;
        }
        let (agent, root, below) = self.location(member)?;
        let plain = crate::discovery::transcript(crate::adapters::named(agent)?, below, below)?;
        Some((agent, root.join(plain)))
    }

    pub(crate) fn location<'a>(&self, member: &'a Member) -> Option<(&str, &Path, &'a Path)> {
        let (label, root) = (self.roots.iter()).find(|(label, _)| {
            let below = member.path.strip_prefix(label.as_str());
            below.is_some_and(|below| below.starts_with('/'))
        })?;
        let agent = label.split('/').next()?;
        Some((agent, root, Path::new(&member.path[label.len() + 1..])))
    }
}

/// Rule: docs/formats.md `archive_outside`.
pub fn outside(path: &Path, roots: &[Root]) -> Result<()> {
    trees::check_destination(path, roots, true)
}

/// Rule: docs/formats.md `archive_restore`.
fn prepare(to: &Path, roots: &[Root]) -> Result<()> {
    trees::check_destination(to, roots, false)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(to)
        .with_context(|| format!("cannot create {}", to.display()))?;
    ensure!(
        fs::read_dir(to)?.next().is_none(),
        "{} is not empty; name an empty directory",
        to.display()
    );
    Ok(())
}

fn extract(mut data: impl BufRead, member: &Member, to: &Path) -> Result<()> {
    let below = Path::new(&member.path);
    ensure!(
        (below.components()).all(|part| matches!(part, Component::Normal(_))),
        "its path leaves the directory"
    );
    let path = to.join(below);
    if let Some(parent) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let mut hash = Hashing::default();
    let damaged = "the pack is damaged; run sessidx archive verify";
    loop {
        let bytes = data.fill_buf().context(damaged)?;
        if bytes.is_empty() {
            break;
        }
        file.write_all(bytes)?;
        hash.write_all(bytes)?;
        let read = bytes.len();
        data.consume(read);
    }
    if hash.digest() != member.digest {
        fs::remove_file(&path)?;
        bail!(damaged);
    }
    file.set_modified(member.modified.try_into()?)?;
    Ok(())
}
