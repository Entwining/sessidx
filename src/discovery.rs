use crate::adapters::{ADAPTERS, Adapter, CLAUDE, COPILOT, Find, Listing};
use crate::{
    clone::rested,
    source::{self, plain_path},
    store::Look,
};
use anyhow::Result;
use std::{
    borrow::Cow,
    collections::HashMap,
    ffi::OsStr,
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::SystemTime,
};

/// What a root holds: one agent's session logs, or the log of commands a
/// person typed in an interactive shell. Rule: docs/formats.md `typed_commands`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RootKind {
    Agent(&'static Adapter),
    Shell,
}

const SHELL: &str = "shell";

impl RootKind {
    /// What `--root` and `files.source` call it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Agent(adapter) => adapter.name,
            Self::Shell => SHELL,
        }
    }

    pub(crate) fn database(self) -> Option<(&'static Adapter, &'static crate::adapters::Database)> {
        if let Self::Agent(a) = self
            && let Find::Database(db) = a.find
        {
            Some((a, db))
        } else {
            None
        }
    }

    /// The names [`Self::named`] accepts, in the order errors list them.
    pub fn names() -> impl Iterator<Item = &'static str> {
        ADAPTERS.iter().map(|a| a.name).chain([SHELL])
    }

    pub fn named(name: &str) -> Option<Self> {
        match name {
            SHELL => Some(Self::Shell),
            _ => crate::adapters::named(name).map(Self::Agent),
        }
    }

    /// The version of the parsers that turn a file of this kind into rows: the
    /// shared one and its own, which both only grow. Rule: docs/formats.md
    /// `parser_version`.
    pub fn version(self) -> i64 {
        crate::store::PARSER_VERSION
            + match self {
                Self::Agent(adapter) => adapter.version,
                Self::Shell => crate::adapters::typed::VERSION,
            }
    }
}

#[derive(Clone, Debug)]
pub struct Root {
    pub source: RootKind,
    pub path: PathBuf,
}

/// A listed log may open under its other name. Apply the walk's policy
/// to each candidate at open, including one that replaced a listed file.
/// Rule: docs/formats.md `source_links`.
pub(crate) fn open_log(
    plain: &Path,
    roots: &[Root],
) -> io::Result<Option<(source::Source, PathBuf)>> {
    let direct = roots.iter().find(|root| {
        root.path.as_os_str() == plain.as_os_str()
            || root.path.extension() == Some(OsStr::new("zst"))
                && plain_path(&root.path).as_deref() == Some(plain)
    });
    let mut disk = PathBuf::new();
    let source = source::open_with(plain, |path| {
        let file = match direct {
            Some(root) if root.path == path => fs::File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?,
            Some(_) => return Err(io::ErrorKind::NotFound.into()),
            None => match open_entry(path) {
                Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                    return Err(io::ErrorKind::NotFound.into());
                }
                other => other?,
            },
        };
        disk = path.to_owned();
        Ok(file)
    })?;
    source
        .map(|source| regular(source).map(|source| (source, disk)))
        .transpose()
}

pub(crate) fn open_entry(path: &Path) -> io::Result<fs::File> {
    fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

pub(crate) fn regular(source: source::Source) -> io::Result<source::Source> {
    if !source.meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(source)
}

/// The shell log is where the XDG Base Directory specification puts state
/// when `XDG_STATE_HOME` is unset; Sessidx reads no environment variables.
/// Rule: docs/formats.md `typed_commands`.
pub fn defaults(home: &Path) -> Vec<Root> {
    ADAPTERS
        .iter()
        .flat_map(|adapter| adapter.roots.iter().map(|p| (RootKind::Agent(adapter), *p)))
        .chain([(RootKind::Shell, ".local/state/zsh/commands.tsv")])
        .map(|(source, p)| Root {
            source,
            path: home.join(p),
        })
        .collect()
}

/// One discovered session transcript or shell log, carrying the metadata of
/// the disk entry that discovery already visited so unchanged files avoid
/// extra `stat` calls.
pub struct DiscoveredFile {
    pub source: RootKind,
    pub path: PathBuf,
    pub plain_on_disk: bool,
    pub meta: Option<fs::Metadata>,
    root_order: usize,
}

pub struct Discovered {
    /// Source, plain path, and disk metadata of every file, sorted by path.
    pub files: Vec<DiscoveredFile>,
    /// Whether each root exists, in the order of the roots.
    pub presence: Vec<Presence>,
    /// The [`crate::adapters::Listing::sign`] of each root that was listed.
    pub signs: Vec<Option<&'static str>>,
    /// The directories that were read, by path, but those that had just changed.
    pub listed: Vec<(PathBuf, Directory)>,
}

/// What a directory held when it was read. Rule: docs/formats.md `stored_list`.
#[derive(Clone)]
pub struct Directory {
    /// From before it was read.
    pub(crate) look: Look,
    /// The names of the files that can be logs, each with a `/` after it.
    pub(crate) logs: Vec<u8>,
    /// Those of the directories.
    pub(crate) directories: Vec<u8>,
}

/// Directories that an earlier refresh read, by path.
pub type Directories = HashMap<String, Directory>;

/// The names in a field of [`Directory`].
pub(crate) fn names(field: &[u8]) -> impl Iterator<Item = &OsStr> {
    let names = field.split_inclusive(|&byte| byte == b'/');
    names.map(|name| OsStr::from_bytes(&name[..name.len() - 1]))
}

/// Whether a root exists and can be read. Only a lookup that finds nothing makes a root
/// missing; one that fails otherwise, as under a directory the process cannot
/// search, leaves it unchecked, since it may still hold what was indexed; so
/// does a directory below it that cannot be listed.
/// Rule: docs/formats.md `root_unchecked`.
#[derive(Clone, Debug)]
pub enum Presence {
    Present,
    Missing,
    Unchecked(String),
}

pub fn presence(roots: &[Root]) -> Vec<Presence> {
    roots
        .iter()
        .map(|root| match root.path.try_exists() {
            Ok(true) => Presence::Present,
            Ok(false) => Presence::Missing,
            Err(e) => Presence::Unchecked(format!("{}: {e}", root.path.display())),
        })
        .collect()
}

/// Threads that walk the roots, whose calls mostly wait for the file system.
const WALK_WORKERS: usize = 8;

/// A directory to be walked, with the order of its root.
type Place = (usize, PathBuf);

#[derive(Default)]
struct Walked {
    files: Vec<DiscoveredFile>,
    failed: Vec<(usize, String)>,
    listed: Vec<(PathBuf, Directory)>,
    below: Vec<Place>,
}

/// Finds the logs under `roots`. A directory of `known` is read only when it
/// changed.
pub fn files(roots: &[Root], known: &Directories) -> Result<Discovered> {
    let mut found = Walked::default();
    let mut presence = presence(roots);
    let mut signs = vec![None; roots.len()];
    let present = roots
        .iter()
        .zip(&presence)
        .enumerate()
        .filter(|(_, (_, p))| matches!(p, Presence::Present));
    for (root_order, (root, _)) in present {
        let RootKind::Agent(agent) = root.source else {
            // A shell root names its log file.
            found.files.push(DiscoveredFile {
                source: root.source,
                path: root.path.clone(),
                plain_on_disk: true,
                meta: fs::metadata(&root.path).ok(),
                root_order,
            });
            continue;
        };
        if !matches!(agent.find, Find::Walk { .. }) {
            match agent_list(root_order, agent, &root.path, &mut found.files) {
                Ok(sign) => signs[root_order] = sign,
                Err(e) => found.failed.push((root_order, e.to_string())),
            }
            continue;
        }
        match fs::metadata(&root.path) {
            Ok(meta) if meta.is_file() => {
                push_if_session(root_order, root, &root.path, Some(meta), &mut found.files);
            }
            // It can be a link to a directory. One below it is not followed.
            _ => found.directory(
                &(root_order, root.path.clone()),
                roots,
                |path| fs::metadata(path),
                known,
            ),
        }
    }
    loop {
        let pending = std::mem::take(&mut found.below);
        if pending.is_empty() {
            break;
        }
        let next = AtomicUsize::new(0);
        let walk = || {
            let mut walked = Walked::default();
            while let Some(place) = pending.get(next.fetch_add(1, Ordering::Relaxed)) {
                walked.directory(place, roots, |path| fs::symlink_metadata(path), known);
            }
            walked
        };
        let walked: Result<Vec<Walked>> = std::thread::scope(|scope| {
            let threads = WALK_WORKERS.min(pending.len());
            let handles: Vec<_> = (0..threads).map(|_| scope.spawn(walk)).collect();
            (handles.into_iter())
                .map(|h| {
                    h.join()
                        .map_err(|_| anyhow::anyhow!("session discovery panicked"))
                })
                .collect()
        });
        for walked in walked? {
            found.files.extend(walked.files);
            found.failed.extend(walked.failed);
            found.listed.extend(walked.listed);
            found.below.extend(walked.below);
        }
    }
    let Walked {
        mut files,
        failed,
        listed,
        ..
    } = found;
    // What was not listed may still be there, so its root's rows stay.
    for (root_order, error) in failed {
        presence[root_order] = Presence::Unchecked(error);
    }
    // Preserve root order when roots overlap, and prefer the plain `.jsonl`
    // entry when both plain and `.jsonl.zst` exist during a rollout
    // compression transition, matching `source::open`.
    files.sort_by(|a, b| {
        // As bytes, because comparing the parts of each path is much slower.
        (a.path.as_os_str())
            .cmp(b.path.as_os_str())
            .then_with(|| a.root_order.cmp(&b.root_order))
            .then_with(|| b.plain_on_disk.cmp(&a.plain_on_disk))
    });
    // A rollout caught between its plain and compressed forms is one session.
    files.dedup_by(|a, b| a.path.as_os_str() == b.path.as_os_str());
    Ok(Discovered {
        files,
        presence,
        signs,
        listed,
    })
}

/// Takes in what an agent's own list of one root's sessions holds, and returns
/// its sign.
fn agent_list(
    root_order: usize,
    agent: &'static Adapter,
    root: &Path,
    files: &mut Vec<DiscoveredFile>,
) -> io::Result<Option<&'static str>> {
    let Listing { logs, sign } = match agent.find {
        Find::List(list) => list(root)?,
        Find::Database(db) => {
            let file = root.join(db.file);
            let logs = match fs::metadata(&file) {
                Ok(meta) => vec![(file, meta)],
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", file.display()))),
            };
            Listing { logs, sign: None }
        }
        Find::Walk { .. } => unreachable!(),
    };
    let source = RootKind::Agent(agent);
    files.extend(logs.into_iter().map(|(path, meta)| DiscoveredFile {
        source,
        path,
        plain_on_disk: true,
        meta: Some(meta),
        root_order,
    }));
    Ok(sign)
}

impl Walked {
    fn directory(
        &mut self,
        (root_order, path): &Place,
        roots: &[Root],
        look: impl Fn(&Path) -> io::Result<fs::Metadata>,
        known: &Directories,
    ) {
        let (directory, keep) = match read(path, look, known) {
            Ok(read) => read,
            // What vanished since it was listed is gone, not unreadable: agents
            // move and delete their directories.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(e) => {
                let error = format!("{}: {e}", path.display());
                return self.failed.push((*root_order, error));
            }
        };
        let root = &roots[*root_order];
        for log in names(&directory.logs) {
            let log = path.join(log);
            let meta = fs::symlink_metadata(&log).ok();
            push_if_session(*root_order, root, &log, meta, &mut self.files);
        }
        let below = names(&directory.directories).map(|name| path.join(name));
        self.below.extend(below.map(|path| (*root_order, path)));
        if keep {
            self.listed.push((path.clone(), directory.into_owned()));
        }
    }
}

/// What `path` holds, and whether that is new and can be kept. Adding, removing
/// or renaming an entry changes the times of the directory, so one that looks as
/// it did in `known` still holds the same.
fn read<'k>(
    path: &Path,
    look: impl Fn(&Path) -> io::Result<fs::Metadata>,
    known: &'k Directories,
) -> io::Result<(Cow<'k, Directory>, bool)> {
    let now = SystemTime::now();
    let meta = look(path)?;
    let seen = Look::of(&meta);
    if let Some(directory) = path.to_str().and_then(|path| known.get(path))
        && directory.look == seen
    {
        return Ok((Cow::Borrowed(directory), false));
    }
    let (mut logs, mut directories) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let (name, kind) = (entry.file_name(), entry.file_type()?);
        let names = if kind.is_dir() {
            &mut directories
        } else if kind.is_file() && plain_path(Path::new(&name)).is_some() {
            &mut logs
        } else {
            continue;
        };
        names.extend_from_slice(name.as_bytes());
        names.push(b'/');
    }
    let directory = Directory {
        look: seen,
        logs,
        directories,
    };
    // The next change can leave the same time, and the path can have led to
    // another directory when it was read.
    let keep = rested(now, meta.ctime(), meta.ctime_nsec())
        && look(path).is_ok_and(|meta| Look::of(&meta) == directory.look);
    Ok((Cow::Owned(directory), keep))
}

/// Whether a directory is a session's, not `memory` or a copy of it.
pub(crate) fn is_uuid(name: &[u8]) -> bool {
    name.len() == 36
        && name.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// The plain log path for a live file or archive member. `below` is its
/// location relative to the session root, empty for a single-file root.
/// Rules: docs/formats.md `archive_side_files`, `claude_workflow_journal`, `copilot_session_log`.
pub(crate) fn transcript(agent: &Adapter, disk: &Path, below: &Path) -> Option<PathBuf> {
    let Find::Walk { not_session } = agent.find else {
        return None;
    };
    let plain = plain_path(disk)?;
    let mut parts = below.iter();
    if *agent == COPILOT {
        return (!not_session(disk) && parts.nth(2).is_none()).then_some(plain);
    }
    if *agent == CLAUDE
        && parts
            .nth(1)
            .is_some_and(|name| is_uuid(name.as_encoded_bytes()))
        && parts.next().is_none_or(|dir| dir != "subagents")
    {
        return None;
    }
    (!not_session(&plain)).then_some(plain)
}

fn push_if_session(
    root_order: usize,
    root: &Root,
    disk_path: &Path,
    meta: Option<fs::Metadata>,
    files: &mut Vec<DiscoveredFile>,
) {
    if let RootKind::Agent(agent) = root.source
        && let Ok(below) = disk_path.strip_prefix(&root.path)
        && let Some(plain) = transcript(agent, disk_path, below)
    {
        let plain_on_disk = plain == disk_path;
        files.push(DiscoveredFile {
            source: RootKind::Agent(agent),
            path: plain,
            plain_on_disk,
            meta,
            root_order,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Rules: stored_list
    #[test]
    fn a_directory_that_changes_while_it_is_read_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        // What changes before the look is in what is read after it.
        let look = |path: &Path| {
            fs::write(path.join("new.jsonl"), "")?;
            fs::metadata(path)
        };
        let none = Directories::new();
        let (first, _) = read(path, look, &none).unwrap();
        let known = [(path.to_str().unwrap().into(), first.into_owned())].into();
        let (next, _) = read(path, |path| fs::metadata(path), &known).unwrap();
        assert_eq!(next.logs, b"new.jsonl/");
    }

    /// The directory above is exchanged for another one while a walk reads.
    // Rules: stored_list
    #[test]
    fn what_another_directory_at_the_same_path_holds_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let [place, other, aside] = ["place", "other", "aside"].map(|name| dir.path().join(name));
        for parent in [&place, &other] {
            fs::create_dir_all(parent.join("logs")).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        let path = place.join("logs");
        let kept = |exchange: bool| {
            let look = |path: &Path| {
                let meta = fs::metadata(path);
                if exchange && !aside.exists() {
                    fs::rename(&place, &aside)?;
                    fs::rename(&other, &place)?;
                }
                meta
            };
            read(&path, look, &Directories::new()).unwrap().1
        };
        assert!(kept(false));
        assert!(!kept(true));
    }
}
