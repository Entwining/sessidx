use crate::adapters::{ADAPTERS, Adapter};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    fs,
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
    /// What `--root` and `files.agent` call it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Agent(adapter) => adapter.name,
            Self::Shell => SHELL,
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
}

/// Whether a root exists. Only a lookup that finds nothing makes a root
/// missing; one that fails otherwise, as under a directory the process cannot
/// search, leaves it unchecked, since it may still hold what was indexed.
/// Rule: docs/formats.md `root_unchecked`.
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
            Err(e) => Presence::Unchecked(e.to_string()),
        })
        .collect()
}

/// A root whose existence could not be determined, and why.
#[derive(Debug, Serialize)]
pub struct UncheckedRoot {
    pub root: String,
    pub error: String,
}

/// Each root that does not exist and each that could not be checked, as the
/// `SOURCE=PATH` that `--root` accepts.
pub fn absent(roots: &[Root], presence: &[Presence]) -> (Vec<String>, Vec<UncheckedRoot>) {
    let mut missing = Vec::new();
    let mut unchecked = Vec::new();
    for (root, presence) in roots.iter().zip(presence) {
        let spelled = format!("{}={}", root.source.name(), root.path.display());
        match presence {
            Presence::Present => {}
            Presence::Missing => missing.push(spelled),
            Presence::Unchecked(error) => unchecked.push(UncheckedRoot {
                root: spelled,
                error: error.clone(),
            }),
        }
    }
    (missing, unchecked)
}

/// Maximum worker threads for parallel directory walking: enough to overlap
/// APFS `readdir`/`stat` calls across session roots without oversubscribing.
const WALK_WORKERS: usize = 8;

pub fn files(roots: &[Root]) -> Result<Discovered> {
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let presence = presence(roots);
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
        let mut root_dirs = Vec::new();
        seed_dir(root_order, agent, &root.path, &mut files, &mut root_dirs)?;
        if root_dirs.len() <= WALK_WORKERS {
            for (order, agent, dir) in root_dirs {
                seed_dir(order, agent, &dir, &mut files, &mut subdirs)?;
            }
        } else {
            subdirs.extend(root_dirs);
        }
    }
    if subdirs.len() <= 1 {
        for (order, agent, dir) in subdirs {
            walk_subtree(order, agent, &dir, &mut files)?;
        }
    } else {
        let next = AtomicUsize::new(0);
        let workers = WALK_WORKERS.min(subdirs.len());
        let chunks: Result<Vec<Vec<DiscoveredFile>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let subdirs = &subdirs;
                    let next = &next;
                    scope.spawn(move || -> Result<Vec<DiscoveredFile>> {
                        let mut local = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&(order, agent, ref dir)) = subdirs.get(i) else {
                                break;
                            };
                            walk_subtree(order, agent, dir, &mut local)?;
                        }
                        Ok(local)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("session discovery panicked")))
                })
                .collect()
        });
        for chunk in chunks? {
            files.extend(chunk);
        }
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
    Ok(Discovered { files, presence })
}

fn seed_dir(
    root_order: usize,
    agent: &'static Adapter,
    dir: &Path,
    files: &mut Vec<DiscoveredFile>,
    subdirs: &mut Vec<(usize, &'static Adapter, PathBuf)>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {
            let meta = fs::metadata(dir).context("session discovery failed")?;
            if meta.is_file() {
                push_if_session(root_order, agent, dir, || Some(meta), files);
            }
            return Ok(());
        }
        Err(e) => return Err(e).context("session discovery failed"),
    };
    for entry in entries {
        let entry = entry.context("session discovery failed")?;
        let file_type = entry.file_type().context("session discovery failed")?;
        let path = entry.path();
        if file_type.is_dir() {
            subdirs.push((root_order, agent, path));
        } else if file_type.is_file() {
            push_if_session(root_order, agent, &path, || entry.metadata().ok(), files);
        }
    }
    Ok(())
}

fn walk_subtree(
    root_order: usize,
    agent: &'static Adapter,
    dir: &Path,
    files: &mut Vec<DiscoveredFile>,
) -> Result<()> {
    for entry in WalkDir::new(dir).follow_links(false) {
        let entry = entry.context("session discovery failed")?;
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
    Ok(())
}

fn push_if_session(
    root_order: usize,
    agent: &'static Adapter,
    disk_path: &Path,
    metadata: impl FnOnce() -> Option<fs::Metadata>,
    files: &mut Vec<DiscoveredFile>,
) {
    if !(agent.not_session)(disk_path)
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
