use crate::adapters::{ADAPTERS, Adapter, Find, Listing};
use anyhow::Result;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
use walkdir::WalkDir;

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

/// Maximum worker threads for parallel directory walking: enough to overlap
/// APFS `readdir`/`stat` calls across session roots without oversubscribing.
const WALK_WORKERS: usize = 8;

pub fn files(roots: &[Root]) -> Result<Discovered> {
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let mut failed = Vec::new();
    let mut presence = presence(roots);
    let mut signs = vec![None; roots.len()];
    // Read only top-level entries on the main thread; expand a root one level
    // further only when it has very few top-level subdirectories (such as
    // Codex's year-sharded tree), so flat project trees parallelize at once.
    let present = roots
        .iter()
        .zip(&presence)
        .enumerate()
        .filter(|(_, (_, p))| matches!(p, Presence::Present));
    for (root_order, (root, _)) in present {
        let RootKind::Agent(agent) = root.source else {
            // A shell root names its log file.
            files.push(DiscoveredFile {
                source: root.source,
                path: root.path.clone(),
                plain_on_disk: true,
                meta: fs::metadata(&root.path).ok(),
                root_order,
            });
            continue;
        };
        if !matches!(agent.find, Find::Walk { .. }) {
            match listed(root_order, agent, &root.path, &mut files) {
                Ok(sign) => signs[root_order] = sign,
                Err(e) => failed.push((root_order, e.to_string())),
            }
            continue;
        }
        let mut root_dirs = Vec::new();
        seed_dir(
            root_order,
            agent,
            &root.path,
            &mut files,
            &mut root_dirs,
            &mut failed,
        );
        if root_dirs.len() <= WALK_WORKERS {
            for (order, agent, dir) in root_dirs {
                seed_dir(order, agent, &dir, &mut files, &mut subdirs, &mut failed);
            }
        } else {
            subdirs.extend(root_dirs);
        }
    }
    if subdirs.len() <= 1 {
        for (order, agent, dir) in subdirs {
            walk_subtree(order, agent, &dir, &mut files, &mut failed);
        }
    } else {
        let next = AtomicUsize::new(0);
        let workers = WALK_WORKERS.min(subdirs.len());
        type Walked = (Vec<DiscoveredFile>, Vec<(usize, String)>);
        let chunks: Result<Vec<Walked>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let subdirs = &subdirs;
                    let next = &next;
                    scope.spawn(move || -> Walked {
                        let (mut local, mut failed) = Walked::default();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&(order, agent, ref dir)) = subdirs.get(i) else {
                                break;
                            };
                            walk_subtree(order, agent, dir, &mut local, &mut failed);
                        }
                        (local, failed)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .map_err(|_| anyhow::anyhow!("session discovery panicked"))
                })
                .collect()
        });
        for (chunk, errors) in chunks? {
            files.extend(chunk);
            failed.extend(errors);
        }
    }
    // What was not listed may still be there, so its root's rows stay.
    for (root_order, error) in failed {
        presence[root_order] = Presence::Unchecked(error);
    }
    // Preserve root order when roots overlap, and prefer the plain `.jsonl`
    // entry when both plain and `.jsonl.zst` exist during a rollout
    // compression transition, matching `source::open`.
    files.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.root_order.cmp(&b.root_order))
            .then_with(|| b.plain_on_disk.cmp(&a.plain_on_disk))
    });
    // A rollout caught between its plain and compressed forms is one session.
    files.dedup_by(|a, b| a.path == b.path);
    Ok(Discovered {
        files,
        presence,
        signs,
    })
}

/// Takes in what an agent's own list of one root's sessions holds, and returns
/// its sign.
fn listed(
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

fn seed_dir(
    root_order: usize,
    agent: &'static Adapter,
    dir: &Path,
    files: &mut Vec<DiscoveredFile>,
    subdirs: &mut Vec<(usize, &'static Adapter, PathBuf)>,
    failed: &mut Vec<(usize, String)>,
) {
    // What vanished since it was listed is gone, not unreadable: agents move
    // and delete their directories.
    let mut fail = |e: std::io::Error| {
        if e.kind() != std::io::ErrorKind::NotFound {
            failed.push((root_order, format!("{}: {e}", dir.display())));
        }
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {
            match fs::metadata(dir) {
                Ok(meta) if meta.is_file() => {
                    push_if_session(root_order, agent, dir, || Some(meta), files);
                }
                Ok(_) => {}
                Err(e) => fail(e),
            }
            return;
        }
        Err(e) => return fail(e),
    };
    for entry in entries {
        let (entry, file_type) = match entry.and_then(|e| e.file_type().map(|t| (e, t))) {
            Ok(found) => found,
            Err(e) => {
                fail(e);
                continue;
            }
        };
        let path = entry.path();
        if file_type.is_dir() {
            subdirs.push((root_order, agent, path));
        } else if file_type.is_file() {
            push_if_session(root_order, agent, &path, || entry.metadata().ok(), files);
        }
    }
}

fn walk_subtree(
    root_order: usize,
    agent: &'static Adapter,
    dir: &Path,
    files: &mut Vec<DiscoveredFile>,
    failed: &mut Vec<(usize, String)>,
) {
    for entry in WalkDir::new(dir).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e)
                if e.io_error()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(e) => {
                let cause = match (e.path(), e.io_error()) {
                    (Some(path), Some(cause)) => format!("{}: {cause}", path.display()),
                    _ => format!("{}: {e}", dir.display()),
                };
                failed.push((root_order, cause));
                continue;
            }
        };
        if entry.file_type().is_file() {
            push_if_session(
                root_order,
                agent,
                entry.path(),
                || fs::symlink_metadata(entry.path()).ok(),
                files,
            );
        }
    }
}

fn push_if_session(
    root_order: usize,
    agent: &'static Adapter,
    disk_path: &Path,
    metadata: impl FnOnce() -> Option<fs::Metadata>,
    files: &mut Vec<DiscoveredFile>,
) {
    if let Find::Walk { not_session } = agent.find
        && !not_session(disk_path)
        && let Some(plain) = crate::source::plain_path(disk_path)
    {
        let plain_on_disk = plain == disk_path;
        files.push(DiscoveredFile {
            source: RootKind::Agent(agent),
            path: plain,
            plain_on_disk,
            meta: metadata(),
            root_order,
        });
    }
}
