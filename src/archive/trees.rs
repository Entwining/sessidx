//! The session trees below the agents' roots: a main transcript, its
//! subagents' transcripts, and the files beside them. Rule: docs/formats.md
//! `archive_tree`.
use super::{Archived, Left, Report, archived, member_key};
use crate::{
    adapters::{Adapter, CLAUDE, CODEX, COPILOT, PI, Transcript},
    discovery::{self, Presence, Root, RootKind, is_uuid, presence, transcript},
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Original {
    /// Where the agent keeps it; for a transcript its plain path, whichever
    /// form is on disk.
    pub path: PathBuf,
    /// Its path in a pack: the root's label, then its path below the root.
    pub member: String,
    pub transcript: bool,
    /// Codex rollouts and logs already found compressed have a plain path.
    either_form: bool,
    /// When the file on disk was last written.
    pub modified: SystemTime,
}

impl Original {
    pub fn open(&self) -> io::Result<source::Source> {
        if self.either_form {
            return discovery::open_log(&self.path, &[])?
                .map(|(source, _)| source)
                .ok_or(io::ErrorKind::NotFound.into());
        }
        let file = discovery::open_entry(&self.path)?;
        discovery::regular(source::Source {
            meta: file.metadata()?,
            file,
            compressed: false,
        })
    }

    pub fn is_still(&self, length: u64) -> bool {
        self.open().is_ok_and(|source| {
            let now = source.meta;
            now.modified().is_ok_and(|now| now == self.modified) && now.len() == length
        })
    }
}

/// An agent and the ID of its main session.
pub type Tree = (&'static str, String);

#[derive(Default)]
pub struct Found {
    pub archived: Archived,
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

/// Files and failures whose session may depend on a parent in another root.
#[derive(Default)]
struct Stated {
    entries: Vec<(Tree, Result<Original, Left>)>,
    parents: HashMap<Tree, Tree>,
}

pub fn find(roots: &[Root], given: bool, archive: &Path) -> Result<Found> {
    find_with(roots, given, archive, WalkDir::new)
}

/// [`find`] with the listing of a root supplied, so a test can change the
/// files behind it as an agent can.
pub fn find_with<E>(
    roots: &[Root],
    given: bool,
    archive: &Path,
    list: impl Fn(PathBuf) -> E,
) -> Result<Found>
where
    E: IntoIterator<Item = Result<DirEntry, walkdir::Error>>,
{
    let mut found = Found {
        archived: archived(archive)?,
        ..Found::default()
    };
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
        let path = &root.path;
        let entries = list(path.clone());
        walk(agent, path, given, &label, entries, &mut found, &mut stated)?;
    }
    // When the walk stops at a missing parent, a previous copy identifies
    // the main session for the entire branch, including new descendants.
    let mut known = HashMap::new();
    for (tree, entry) in &mut stated.entries {
        follow_parents(tree, &stated.parents);
        if let Ok(file) = entry
            && !found.projects.contains_key(tree)
            && let Some(previous) = found.archived.get(member_key(&file.member))
        {
            // A former owner may itself have turned up as a subagent.
            let mut owner = (tree.0, previous.session.clone());
            follow_parents(&mut owner, &stated.parents);
            if owner != *tree {
                known.insert(tree.clone(), owner);
            }
        }
    }
    for (tree, entry) in stated.entries {
        let tree = known.get(&tree).cloned().unwrap_or(tree);
        match entry {
            Ok(file) => found.insert(tree, file),
            Err(left) => found.broken.entry(tree).or_default().push(left),
        }
    }
    Ok(found)
}

fn walk(
    agent: &'static Adapter,
    root: &Path,
    given: bool,
    label: &str,
    entries: impl IntoIterator<Item = Result<DirEntry, walkdir::Error>>,
    found: &mut Found,
    stated: &mut Stated,
) -> Result<()> {
    for entry in entries {
        let path = match &entry {
            Ok(entry) if entry.file_type().is_dir() => continue,
            Ok(entry) => entry.path(),
            Err(e) => e.path().unwrap_or(root),
        }
        .to_path_buf();
        let place = path.strip_prefix(root).ok().and_then(|p| place(agent, p));
        if let Ok(entry) = &entry
            && place.is_none()
        {
            if given {
                let reason = match entry.depth() {
                    0 if !path.is_dir() => "is not a directory",
                    1 if entry.file_type().is_file()
                        && transcript(agent, &path, Path::new(entry.file_name())).is_some() =>
                    {
                        "lies directly under the root"
                    }
                    _ => continue,
                };
                bail!(
                    "{} {reason}. To pack whole sessions, give --root {}=DIR at the level of {}",
                    path.display(),
                    agent.name,
                    agent.roots[0]
                );
            }
            continue;
        }
        let Place {
            session,
            project,
            transcript,
        } = place.unwrap_or_default();
        // When the header cannot be read, a pack may still identify the log.
        let own = || {
            source::plain_path(&path)
                .and_then(|plain| member(root, label, &plain))
                .and_then(|name| found.archived.get(member_key(&name)))
                .map_or_else(|| path.display().to_string(), |m| m.session.clone())
        };
        let tree = (agent.name, session.clone().unwrap_or_else(own));
        let taken = entry.map_err(io::Error::from).and_then(|entry| {
            if session.is_some()
                && let Some((member, target)) = linked(agent, root, label, &entry)
            {
                found.links.push((tree.clone(), member, target));
                return Ok(());
            }
            let file = original(agent, root, label, entry, transcript)?;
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
                stated.entries.push((tree.clone(), Ok(file.clone())));
            })?;
            let tree = (agent.name, state.session_id.to_string());
            if state.session_kind == SessionKind::Subagent
                && let Some(parent) = state.parent_id
            {
                let parent = (agent.name, parent.to_string());
                stated.parents.insert(tree.clone(), parent);
            }
            (found.projects.entry(tree.clone()).or_default()).insert(state.cwd.to_string());
            stated.entries.push((tree, Ok(file)));
            Ok(())
        });
        if let Err(e) = taken
            && !gone(&e)
        {
            stated.entries.push((tree, Err(Left::new(&path, e))));
        }
    }
    Ok(())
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

fn follow_parents(tree: &mut Tree, parents: &HashMap<Tree, Tree>) {
    // No chain is longer than the map, unless it is a circle.
    for _ in 0..parents.len() {
        match parents.get(tree) {
            Some(parent) => tree.clone_from(parent),
            None => break,
        }
    }
}

fn original(
    agent: &Adapter,
    root: &Path,
    label: &str,
    entry: DirEntry,
    transcript: bool,
) -> io::Result<Original> {
    if !entry.file_type().is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let path = if transcript {
        source::plain_path(entry.path()).expect("a transcript has a plain path")
    } else {
        entry.path().to_path_buf()
    };
    let member =
        member(root, label, &path).ok_or_else(|| io::Error::other("its name is not UTF-8"))?;
    let metadata = entry.metadata()?;
    Ok(Original {
        member,
        either_form: *agent == CODEX || path != entry.path(),
        path,
        transcript,
        modified: metadata.modified()?,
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
    let plain = transcript(agent, path, path);
    let transcript = plain.is_some();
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
        plain.as_ref()?.file_stem().filter(|_| own)?
    };
    Some(Place {
        session: Some(session.to_str()?.to_owned()),
        project: Some(project.to_string_lossy().into_owned()),
        transcript,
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

/// Rules: docs/formats.md `archive_restore`, `archive_outside`.
pub fn check_destination(path: &Path, roots: &[Root], packing: bool) -> Result<()> {
    let dir = resolve(path)?;
    for root in roots {
        let source = resolve(&root.path)?;
        ensure!(
            !dir.starts_with(&source),
            "{} is inside an agent's session directory; name a directory elsewhere",
            path.display()
        );
        ensure!(
            packing || !source.starts_with(&dir),
            "{} would contain a source; name a directory elsewhere",
            path.display()
        );
        if packing && source == dir.join(super::UNSEALED) {
            bail!(
                "a temporary pack would replace {}. Choose another --archive directory",
                root.path.display()
            );
        }
    }
    Ok(())
}

/// A comparison path. On the default macOS volume, canonicalize supplies
/// the spelling of existing names. Fold ASCII case in the missing suffix.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let if_present = |result| match result {
        Ok(path) => Ok(Some(path)),
        Err(e) if gone(&e) => Ok(None),
        Err(e) => Err(e),
    };
    let path: PathBuf = std::path::absolute(path)?.components().collect();
    for above in path.ancestors() {
        let below = path.strip_prefix(above).map_err(io::Error::other)?;
        if let Some(real) = if_present(fs::canonicalize(above))? {
            return Ok(real.join(below.as_os_str().to_ascii_lowercase()));
        }
        if above.ends_with("..") {
            return Err(io::Error::other(
                "it goes up from a directory that does not exist",
            ));
        }
        // A link to a future root looks missing to canonicalize.
        if let Some(target) = if_present(fs::read_link(above))? {
            return resolve(&above.with_file_name(target).join(below));
        }
    }
    Err(io::ErrorKind::NotFound.into())
}
