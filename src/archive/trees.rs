//! The session trees below the agents' roots: a main transcript, its
//! subagents' transcripts, and the files beside them. Rule: docs/formats.md
//! `archive_tree`.
use super::{Digest, Left, Report, container::digest};
use crate::{
    adapters::{Adapter, CLAUDE, CODEX, COPILOT, Find, PI, Transcript},
    discovery::{Presence, Root, RootKind, presence},
    model::{SessionKind, State},
    redaction::Label,
    source,
    store::MAX_RECORD,
};
use anyhow::{Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{self, BufRead, Read},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};
use walkdir::{DirEntry, WalkDir};

/// The agents whose logs are archived.
pub const AGENTS: [&Adapter; 4] = [&CLAUDE, &CODEX, &PI, &COPILOT];

#[derive(Clone, Debug)]
pub struct Original {
    /// Where the agent keeps it; for a transcript its plain path, whichever
    /// form is on disk.
    pub path: PathBuf,
    /// Its path in a pack: the root's label, then its path below the root.
    pub member: String,
    pub transcript: bool,
    /// When the file on disk was last written.
    pub modified: SystemTime,
}

impl Original {
    pub fn open(&self) -> io::Result<source::Source> {
        source::open(&self.path)?.ok_or(io::ErrorKind::NotFound.into())
    }

    pub fn digest(&self) -> io::Result<Digest> {
        digest(self.open()?.records_from(0)?)
    }
}

/// An agent and the ID of its main session.
pub type Tree = (&'static str, String);

#[derive(Default)]
pub struct Found {
    pub roots: BTreeMap<String, PathBuf>,
    pub trees: BTreeMap<Tree, Vec<Original>>,
    /// The projects each session states, a subagent its own.
    pub projects: BTreeMap<Tree, BTreeSet<String>>,
    /// What cannot be archived in a tree, which then stays out whole.
    pub broken: BTreeMap<Tree, Vec<Left>>,
    /// Links to what is archived with its own session: the tree with the link,
    /// and the paths in a pack of the link and its target.
    pub links: Vec<(Tree, String, String)>,
    pub report: Report,
}

/// Transcripts that state their session in their header, and the parent of each
/// session that is a subagent. A parent can lie in another root.
#[derive(Default)]
struct Stated {
    files: Vec<(Tree, Original)>,
    parents: HashMap<Tree, Tree>,
}

pub fn find(roots: &[Root], given: bool) -> Result<Found> {
    find_with(roots, given, WalkDir::new)
}

/// [`find`] with the listing of a root supplied, so a test can change the
/// files behind it as an agent can.
pub fn find_with<E>(roots: &[Root], given: bool, list: impl Fn(PathBuf) -> E) -> Result<Found>
where
    E: IntoIterator<Item = Result<DirEntry, walkdir::Error>>,
{
    let mut found = Found::default();
    let mut stated = Stated::default();
    for (root, presence) in roots.iter().zip(presence(roots)) {
        let RootKind::Agent(agent) = root.source else {
            continue;
        };
        if !AGENTS.contains(&agent) {
            if matches!(presence, Presence::Present) {
                found.report.not_covered.insert(agent.name);
            }
            continue;
        }
        match presence {
            Presence::Present => {}
            Presence::Missing if given => bail!("--root {} is not there", root.path.display()),
            Presence::Missing => continue,
            Presence::Unchecked(reason) => {
                (found.report.left).push(Left::new(&root.path, reason));
                continue;
            }
        }
        let Some(name) = root.path.file_name().and_then(|name| name.to_str()) else {
            bail!("--root {} has no name of its own", root.path.display());
        };
        let label = format!("{}/{name}", agent.name);
        ensure!(
            found
                .roots
                .insert(label.clone(), root.path.clone())
                .is_none(),
            "two roots are named {label}; pack them into archives of their own"
        );
        let entries = list(root.path.clone());
        walk(agent, &root.path, &label, entries, &mut found, &mut stated);
    }
    for (tree, file) in stated.files {
        found.insert(main(tree, &stated.parents), file);
    }
    Ok(found)
}

fn walk(
    agent: &'static Adapter,
    root: &Path,
    label: &str,
    entries: impl IntoIterator<Item = Result<DirEntry, walkdir::Error>>,
    found: &mut Found,
    stated: &mut Stated,
) {
    for entry in entries {
        let path = match &entry {
            Ok(entry) if entry.file_type().is_dir() => continue,
            Ok(entry) => entry.path(),
            Err(e) => e.path().unwrap_or(root),
        }
        .to_path_buf();
        let place = path.strip_prefix(root).ok().and_then(|p| place(agent, p));
        if entry.is_ok() && place.is_none() {
            continue;
        }
        let Place {
            session,
            project,
            transcript,
        } = place.unwrap_or_default();
        // What cannot be read and states no session is a tree of its own.
        let own = || path.display().to_string();
        let tree = (agent.name, session.clone().unwrap_or_else(own));
        let taken = entry.map_err(io::Error::from).and_then(|entry| {
            if session.is_some()
                && let Some((member, target)) = linked(agent, root, label, &entry)
            {
                found.links.push((tree.clone(), member, target));
                return Ok(());
            }
            let file = original(root, label, entry, transcript)?;
            if session.is_some() {
                found.insert(tree.clone(), file.clone());
                let project = match project {
                    None if transcript => Some(header(agent, &file)?.cwd.to_string()),
                    stated => stated,
                };
                (found.projects.entry(tree.clone()).or_default()).extend(project);
                return Ok(());
            }
            let state = header(agent, &file).inspect_err(|_| {
                // For its age.
                found.insert(tree.clone(), file.clone());
            })?;
            let tree = (agent.name, state.session_id.to_string());
            if state.session_kind == SessionKind::Subagent
                && let Some(parent) = state.parent_id
            {
                let parent = (agent.name, parent.to_string());
                stated.parents.insert(tree.clone(), parent);
            }
            (found.projects.entry(tree.clone()).or_default()).insert(state.cwd.to_string());
            stated.files.push((tree, file));
            Ok(())
        });
        if let Err(e) = taken
            && !gone(&e)
        {
            let left = Left::new(&path, e);
            found.broken.entry(tree).or_default().push(left);
        }
    }
}

/// Agents move, compress, and delete files at any time: one that vanished
/// since it was listed is not unreadable. Rule: docs/formats.md `archive_gone`.
pub fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

/// The paths in a pack of a link and of its target, where that is archived
/// with the session it lies in.
fn linked(agent: &Adapter, root: &Path, label: &str, entry: &DirEntry) -> Option<(String, String)> {
    if !entry.path_is_symlink() {
        return None;
    }
    let target = fs::canonicalize(entry.path()).ok()?;
    let real = fs::canonicalize(root).ok()?;
    place(agent, target.strip_prefix(&real).ok()?)?;
    Some((
        member(root, label, entry.path())?,
        member(&real, label, &target)?,
    ))
}

fn member(root: &Path, label: &str, path: &Path) -> Option<String> {
    let below = path.strip_prefix(root).ok()?.to_str()?;
    Some(format!("{label}/{below}"))
}

impl Found {
    fn insert(&mut self, tree: Tree, file: Original) {
        let files = self.trees.entry(tree).or_default();
        // A rollout caught between its plain and compressed forms is one file.
        if !files.iter().any(|f| f.member == file.member) {
            files.push(file);
        }
    }
}

/// The tree at the top of the chain of `parents` above `tree`.
fn main(mut tree: Tree, parents: &HashMap<Tree, Tree>) -> Tree {
    // No chain is longer than the map, unless it is a circle.
    for _ in 0..parents.len() {
        match parents.get(&tree) {
            Some(parent) => tree.clone_from(parent),
            None => break,
        }
    }
    tree
}

fn original(root: &Path, label: &str, entry: DirEntry, transcript: bool) -> io::Result<Original> {
    if !entry.file_type().is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let path = source::plain_path(entry.path()).unwrap_or_else(|| entry.path().to_path_buf());
    let member = member(root, label, &path);
    Ok(Original {
        member: member.ok_or_else(|| io::Error::other("its name is not UTF-8"))?,
        path,
        transcript,
        modified: entry.metadata()?.modified()?,
    })
}

#[derive(Default)]
struct Place {
    /// The main session, where the path states it.
    session: Option<String>,
    /// Where the path states it.
    project: Option<String>,
    transcript: bool,
}

/// `None` for a file that is not session history.
fn place(agent: &Adapter, path: &Path) -> Option<Place> {
    let Find::Walk { not_session } = agent.find else {
        return None;
    };
    let transcript = source::plain_path(path).is_some() && !not_session(path);
    let mut parts = path.components().map(Component::as_os_str);
    if *agent == COPILOT {
        // Everything below `<session>/`, but not `.session-operation-locks/`.
        let session = parts.next()?.to_str()?;
        parts.next()?;
        return (!session.starts_with('.')).then(|| Place {
            session: Some(session.to_owned()),
            project: None,
            transcript,
        });
    }
    if *agent != CLAUDE {
        return transcript.then_some(Place {
            transcript,
            ..Place::default()
        });
    }
    // `<project>/<session>.jsonl`, and everything below `<project>/<session>/`.
    let project = parts.next()?;
    let second = parts.next()?;
    let session = if is_uuid(second.as_encoded_bytes()) {
        second
    } else {
        let own = transcript && parts.next().is_none();
        Path::new(second).file_stem().filter(|_| own)?
    };
    Some(Place {
        session: Some(session.to_str()?.to_owned()),
        project: Some(project.to_string_lossy().into_owned()),
        transcript,
    })
}

/// Whether a directory is a session's, not `memory` or a copy of it.
fn is_uuid(name: &[u8]) -> bool {
    name.len() == 36
        && name.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// What a transcript's first record states of its session.
fn header(agent: &'static Adapter, file: &Original) -> io::Result<State> {
    let name = (agent.session)(&file.path).unwrap_or_default();
    let mut transcript = Transcript::new(
        agent,
        State {
            session_id: Label::new(&name.to_string_lossy()),
            ..State::default()
        },
    );
    let source = file.open()?;
    let mut line = Vec::new();
    (source.records_from(0)?)
        .take(MAX_RECORD as u64)
        .read_until(b'\n', &mut line)?;
    if let Ok(record) = (agent.record)(&line) {
        transcript.parse(&record);
    }
    Ok(transcript.state)
}

/// Whether `path` lies in one of `roots`, none of which need exist.
pub fn inside(path: &Path, roots: &[Root]) -> io::Result<bool> {
    let path = resolve(path)?;
    for root in roots {
        if path.starts_with(resolve(&root.path)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `path` without links, as far as it exists.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    for above in path.ancestors() {
        if let Ok(real) = fs::canonicalize(above) {
            let below = path.strip_prefix(above).map_err(io::Error::other)?;
            if below.components().any(|part| part == Component::ParentDir) {
                return Err(io::Error::other(
                    "it goes up from a directory that does not exist",
                ));
            }
            return Ok(real.join(below));
        }
    }
    Ok(path)
}
