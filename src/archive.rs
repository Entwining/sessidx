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
use container::{FRAME, Hashing, Pack, Writer, copy};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Display,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufReader, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};
use trees::{Original, Tree};

/// How long after its last activity a session tree is archived.
const AGE: Duration = Duration::from_secs(90 * 24 * 60 * 60);

const MANIFEST: &str = "sessidx-manifest.json";
/// The version of the manifest and of what a member's bytes are.
const VERSION: u32 = 1;
const EXTENSION: &str = ".tar.zst";
/// The pack being written. A run that was cut off leaves it, and the next one
/// writes over it.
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
    fn original(&self) -> &Digest {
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

/// The sealed packs, the earliest first.
fn sealed(archive: &Path) -> Result<Vec<PathBuf>> {
    let mut packs = Vec::new();
    match fs::read_dir(archive) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if path.to_str().is_some_and(|p| p.ends_with(EXTENSION)) {
                    packs.push(path);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", archive.display())),
    }
    packs.sort();
    Ok(packs)
}

/// A file chosen for a pack, with its bytes as they were when it was chosen.
struct Chosen {
    file: Original,
    tree: Tree,
    digest: Digest,
}

/// What a pack stores of a file that was read once.
#[derive(PartialEq)]
struct Stored {
    original: Digest,
    digest: Digest,
    values: u64,
}

impl Chosen {
    fn rules(&self) -> Vec<&'static opaque::Rule> {
        if self.file.transcript {
            opaque::rules(self.tree.0)
        } else {
            Vec::new()
        }
    }

    /// Gives `to` the bytes that a pack stores of the file.
    fn store<T>(&self, to: impl FnOnce(&mut dyn Read) -> io::Result<T>) -> io::Result<(T, Stored)> {
        let source = self.file.open()?;
        let original = BufReader::new(Hashing::new(source.records_from(0)?));
        let mut data = Hashing::new(opaque::Emptying::new(original, self.rules()));
        let done = to(&mut data)?;
        let (data, digest) = data.finish();
        let values = data.values;
        let (_, original) = data.into_inner().into_inner().finish();
        let stored = Stored {
            original,
            digest,
            values,
        };
        Ok((done, stored))
    }

    /// Whether the original still is what was chosen, and an error if what the
    /// pack has of it is anything but the original with values emptied.
    fn check(&self, member: &Member, stored: impl Read) -> Result<bool> {
        let Some(emptied) = &member.emptied else {
            return Ok(self.file.digest().is_ok_and(|now| now == self.digest));
        };
        let read = || {
            let source = self.file.open()?;
            let mut original = BufReader::new(Hashing::new(source.records_from(0)?));
            let values = opaque::prove(&mut original, BufReader::new(stored), &self.rules())?;
            io::Result::Ok((values, original.into_inner().finish().1))
        };
        // The pack was read whole before, so it is the original that fails.
        let Ok((values, now)) = read() else {
            return Ok(false);
        };
        let same = now == self.digest;
        ensure!(
            !same || values == Some(emptied.count.values),
            "{} differs from its original by more than the values left out",
            member.path
        );
        Ok(same)
    }
}

struct Batch {
    chosen: Vec<Chosen>,
    roots: BTreeMap<String, PathBuf>,
    links: Vec<(Tree, String, String)>,
    report: Report,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub recent_sessions: usize,
    pub archived_files: usize,
    pub left: Vec<Left>,
    pub not_covered: BTreeSet<&'static str>,
}

/// Seals the session trees idle for [`AGE`] that the archive does not hold as
/// one new pack, if there are any.
pub fn pack(archive: &Path, roots: &[Root], given: bool) -> Result<(Option<Summary>, Report)> {
    let now = SystemTime::now();
    let writing = Writing::begin(archive)?;
    let mut batch = writing.choose(roots, given, now)?;
    let pack = writing.seal(&mut batch, now.try_into()?)?;
    Ok((pack, batch.report))
}

struct Writing {
    archive: PathBuf,
    /// The archive directory, locked until this is dropped.
    lock: File,
}

impl Writing {
    fn begin(archive: &Path) -> Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(archive)
            .with_context(|| format!("cannot create {}", archive.display()))?;
        let lock = File::open(archive)?;
        match lock.try_lock() {
            Ok(()) => Ok(Self {
                archive: archive.to_path_buf(),
                lock,
            }),
            Err(fs::TryLockError::WouldBlock) => {
                bail!("another sessidx archive pack is running; run this again when it has ended")
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The files of the trees last active [`AGE`] before `now` or earlier that
    /// the archive does not hold with the same bytes.
    fn choose(&self, roots: &[Root], given: bool, now: SystemTime) -> Result<Batch> {
        self.take(trees::find(roots, given)?, now)
    }

    fn take(&self, found: trees::Found, now: SystemTime) -> Result<Batch> {
        let archived = self.archived()?;
        let trees::Found {
            roots,
            trees,
            mut broken,
            links,
            report,
        } = found;
        let mut batch = Batch {
            chosen: Vec::new(),
            roots,
            links,
            report,
        };
        for (tree, files) in trees {
            let broken = broken.remove(&tree);
            let old = |file: &Original| now.duration_since(file.modified).is_ok_and(|a| a >= AGE);
            if !files.iter().all(old) {
                batch.report.recent_sessions += 1;
                continue;
            }
            if let Some(left) = broken {
                batch.report.left.extend(left);
                continue;
            }
            let mut chosen = Vec::new();
            let mut held = 0;
            let read = files.into_iter().try_for_each(|file| {
                let digest = match file.digest() {
                    Err(e) if trees::gone(&e) => return Ok(()),
                    digest => digest.map_err(|e| Left::new(&file.path, e))?,
                };
                if archived.get(&file.member) == Some(&digest) {
                    held += 1;
                } else {
                    chosen.push(Chosen {
                        file,
                        tree: tree.clone(),
                        digest,
                    });
                }
                Ok(())
            });
            match read {
                Ok(()) => {
                    batch.report.archived_files += held;
                    batch.chosen.extend(chosen);
                }
                Err(left) => batch.report.left.push(left),
            }
        }
        // Nothing says how old these are.
        (batch.report.left).extend(broken.into_values().flatten());
        // Like beside like compresses better, and a reader of transcripts need
        // not decode the side files.
        batch.chosen.sort_by(|a, b| {
            let key = |c: &Chosen| (c.tree.0, !c.file.transcript);
            (key(a), &a.file.member).cmp(&(key(b), &b.file.member))
        });
        Ok(batch)
    }

    /// The digest of the latest copy of each file.
    fn archived(&self) -> Result<HashMap<String, Digest>> {
        let mut archived = HashMap::new();
        for path in sealed(&self.archive)? {
            let pack = Pack::open(&path).context(
                "move the pack out of the archive and run this again, which archives what is still in the agents' directories",
            )?;
            archived.extend(pack.manifest.members.into_iter().map(|m| {
                let original = m.original().clone();
                (m.path, original)
            }));
        }
        Ok(archived)
    }

    /// Writes the batch as one pack and seals it, unless nothing is left of
    /// it. A tree whose original changes meanwhile is left out.
    fn seal(&self, batch: &mut Batch, now: Timestamp) -> Result<Option<Summary>> {
        let unsealed = self.archive.join(UNSEALED);
        let sealed = loop {
            if batch.chosen.is_empty() {
                break None;
            }
            let changed = match write(&unsealed, batch, now)? {
                Ok(manifest) => {
                    let changed = compare(&unsealed, batch)?;
                    if changed.is_empty() {
                        break Some(manifest);
                    }
                    changed
                }
                Err(changed) => vec![changed],
            };
            for (tree, left) in changed {
                batch.chosen.retain(|c| c.tree != tree);
                batch.report.left.push(left);
            }
        };
        let Some(manifest) = sealed else {
            // An earlier run that was cut off can have left it, too.
            if unsealed.try_exists()? {
                fs::remove_file(&unsealed)?;
            }
            return Ok(None);
        };
        let path = self.archive.join(self.name(now)?);
        fs::rename(&unsealed, &path)?;
        self.lock.sync_all()?;
        let mut summary = Summary::new(&path, &manifest.members);
        summary.pack_bytes = Some(fs::metadata(&path)?.len());
        Ok(Some(summary))
    }

    /// The month of sealing in UTC, and the next number in it.
    fn name(&self, now: Timestamp) -> Result<String> {
        let month = now.strftime("%Y-%m-").to_string();
        let last = sealed(&self.archive)?
            .iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?.strip_suffix(EXTENSION)?;
                name.strip_prefix(&month)?.parse::<u32>().ok()
            })
            .max();
        Ok(format!("{month}{:03}{EXTENSION}", last.unwrap_or(0) + 1))
    }
}

type Changed = (Tree, Left);

fn changed(chosen: &Chosen) -> Changed {
    let left = Left::new(&chosen.file.path, "it changed while it was archived");
    (chosen.tree.clone(), left)
}

/// Writes the batch to `path` and syncs it. The inner error is an original
/// that is no longer what was chosen.
fn write(
    path: &Path,
    batch: &Batch,
    now: Timestamp,
) -> Result<std::result::Result<Manifest, Changed>> {
    let out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    let mut pack = Writer::new(out, FRAME);
    let mut members = Vec::new();
    for chosen in &batch.chosen {
        let file = &chosen.file;
        let modified = Timestamp::try_from(file.modified)?;
        // The length stands before the data in a `tar`.
        let Ok((_, stored)) = chosen.store(|data| io::copy(data, &mut io::sink())) else {
            return Ok(Err(changed(chosen)));
        };
        let length = stored.digest.length;
        let (offset, written) =
            chosen.store(|data| pack.append(&file.member, length, modified, data))?;
        if written != stored || written.original != chosen.digest {
            return Ok(Err(changed(chosen)));
        }
        let emptied = (stored.values > 0).then(|| Emptied {
            count: Count {
                values: stored.values,
                bytes: stored.original.length - length,
            },
            original: stored.original,
        });
        members.push(Member {
            path: file.member.clone(),
            session: chosen.tree.1.clone(),
            transcript: file.transcript,
            offset,
            digest: stored.digest,
            modified,
            emptied,
        });
    }
    let manifest = Manifest {
        version: VERSION,
        sealed_at: now,
        rules: opaque::NAME.into(),
        roots: batch.roots.clone(),
        members,
        links: (batch.links.iter())
            .filter(|(tree, ..)| batch.chosen.iter().any(|c| c.tree == *tree))
            .map(|(_, link, target)| (link.clone(), target.clone()))
            .collect(),
    };
    pack.finish(&manifest)?.sync_all()?;
    Ok(Ok(manifest))
}

/// Reads the pack back, and then every original again beside it. Returns those
/// that changed since they were chosen; a pack that holds anything else than
/// what was chosen, with values emptied, is an error.
fn compare(path: &Path, batch: &Batch) -> Result<Vec<Changed>> {
    let pack = Pack::open(path)?;
    pack.check()?;
    let members = &pack.manifest.members;
    ensure!(
        members.len() == batch.chosen.len()
            && (members.iter().zip(&batch.chosen))
                .all(|(m, c)| m.path == c.file.member && *m.original() == c.digest),
        "{} does not hold what was written to it",
        path.display()
    );
    let mut reader = pack.reader();
    let mut different = Vec::new();
    for (member, chosen) in members.iter().zip(&batch.chosen) {
        if !chosen.check(member, reader.member(member))? {
            different.push(changed(chosen));
        }
    }
    Ok(different)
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
    Ok(sealed(archive)?.into_iter().map(verify).collect())
}

/// Of a file archived more than once, a session gets the latest copy.
pub fn restore(archive: &Path, target: &str, to: &Path, roots: &[Root]) -> Result<Vec<Summary>> {
    let mut paths = sealed(archive)?;
    let whole = target.ends_with(EXTENSION);
    if whole {
        paths.retain(|path| path.file_name() == Path::new(target).file_name());
    }
    let packs = (paths.iter())
        .map(|path| {
            Pack::open(path).context(
                "nothing was restored; restore a whole pack by its file name, or move the damaged one out of the archive",
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let wanted = if whole {
        packs
            .iter()
            .map(|p| p.manifest.members.iter().collect())
            .collect()
    } else {
        of_session(&packs, target)
    };
    ensure!(
        wanted.iter().any(|members| !members.is_empty()),
        "the archive {} holds no {target}; name a pack by its file name, or a session by its main session's ID or the path of one of its files",
        archive.display()
    );
    prepare(to, roots)?;
    let mut restored = Vec::new();
    for ((path, pack), members) in paths.iter().zip(&packs).zip(wanted) {
        let mut reader = pack.reader();
        for member in &members {
            extract(reader.member(member), member, to)
                .with_context(|| format!("{} from {}", member.path, path.display()))?;
        }
        if !members.is_empty() {
            let mut summary = Summary::new(path, members);
            summary.notice = summary.emptied.map(|_| NOTICE);
            restored.push(summary);
        }
    }
    Ok(restored)
}

fn of_session<'a>(packs: &'a [Pack], target: &str) -> Vec<Vec<&'a Member>> {
    // Codex's compressed rollouts are archived under their plain path.
    let plain = source::plain_path(Path::new(target)).unwrap_or_else(|| target.into());
    // A log whose first record was cut off may be of another session later.
    let named = packs.iter().rev().find_map(|Pack { manifest, .. }| {
        manifest
            .members
            .iter()
            .find(|member| manifest.original(member).as_deref() == Some(&*plain))
    });
    let session = named.map_or(target, |member| &member.session);
    let mut taken = BTreeSet::new();
    let mut wanted: Vec<Vec<&Member>> = (packs.iter().rev())
        .map(|pack| {
            (pack.manifest.members.iter())
                .filter(|m| m.session == session && taken.insert(&m.path))
                .collect()
        })
        .collect();
    wanted.reverse();
    wanted
}

impl Manifest {
    fn original(&self, member: &Member) -> Option<PathBuf> {
        let (label, root) = (self.roots.iter()).find(|(label, _)| {
            let below = member.path.strip_prefix(label.as_str());
            below.is_some_and(|below| below.starts_with('/'))
        })?;
        Some(root.join(&member.path[label.len() + 1..]))
    }
}

/// Rule: docs/formats.md `archive_restore`.
fn prepare(to: &Path, roots: &[Root]) -> Result<()> {
    ensure!(
        !trees::inside(to, roots)?,
        "{} is inside an agent's session directory; name an empty directory elsewhere",
        to.display()
    );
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

fn extract(data: impl Read, member: &Member, to: &Path) -> Result<()> {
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
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let written = copy(data, &file)?;
    file.set_modified(member.modified.try_into()?)?;
    ensure!(
        written == member.digest,
        "the pack is damaged; run sessidx archive verify"
    );
    Ok(())
}
