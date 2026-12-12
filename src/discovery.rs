use crate::model::{Agent, Source, name};
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
use walkdir::WalkDir;

#[derive(Clone, Debug)]
pub struct Root {
    pub source: Source,
    pub path: PathBuf,
}

/// The shell log is where the XDG Base Directory specification puts state
/// when `XDG_STATE_HOME` is unset; Sessidx reads no environment variables.
/// Rule: docs/formats.md `typed_commands`.
pub fn defaults(home: &Path) -> Vec<Root> {
    [
        (Source::Claude, ".claude/projects"),
        (Source::Codex, ".codex/sessions"),
        (Source::Codex, ".codex/archived_sessions"),
        (Source::Pi, ".pi/agent/sessions"),
        (Source::Shell, ".local/state/zsh/commands.tsv"),
    ]
    .into_iter()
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
    pub source: Source,
    pub path: PathBuf,
    pub plain_on_disk: bool,
    pub meta: Option<fs::Metadata>,
    root_order: usize,
}

pub struct Discovered {
    /// Source, plain path, and disk metadata of every file, sorted by path.
    pub files: Vec<DiscoveredFile>,
    /// Each root that does not exist, as the `SOURCE=PATH` that `--root` accepts.
    pub missing_roots: Vec<String>,
}

/// Each root that does not exist, as the `SOURCE=PATH` that `--root` accepts.
pub fn missing_roots(roots: &[Root]) -> Vec<String> {
    roots
        .iter()
        .filter(|root| !root.path.exists())
        .map(|root| format!("{}={}", name(root.source), root.path.display()))
        .collect()
}

/// Maximum worker threads for parallel directory walking: enough to overlap
/// APFS `readdir`/`stat` calls across session roots without oversubscribing.
const WALK_WORKERS: usize = 8;

pub fn files(roots: &[Root]) -> Result<Discovered> {
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let missing_roots = missing_roots(roots);
    // Read only top-level entries on the main thread; expand a root one level
    // further only when it has very few top-level subdirectories (such as
    // Codex's year-sharded tree), so flat project trees parallelize at once.
    for (root_order, root) in roots.iter().enumerate().filter(|(_, r)| r.path.exists()) {
        let Some(agent) = root.source.agent() else {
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
                            let Some((order, agent, dir)) = subdirs.get(i) else {
                                break;
                            };
                            walk_subtree(*order, *agent, dir, &mut local)?;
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
    Ok(Discovered {
        files,
        missing_roots,
    })
}

fn seed_dir(
    root_order: usize,
    agent: Agent,
    dir: &Path,
    files: &mut Vec<DiscoveredFile>,
    subdirs: &mut Vec<(usize, Agent, PathBuf)>,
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
    agent: Agent,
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
                || entry.metadata().ok(),
                files,
            );
        }
    }
    Ok(())
}

fn push_if_session(
    root_order: usize,
    agent: Agent,
    disk_path: &Path,
    metadata: impl FnOnce() -> Option<fs::Metadata>,
    files: &mut Vec<DiscoveredFile>,
) {
    if !(agent == Agent::Claude && workflow_journal(disk_path))
        && let Some(plain) = crate::source::plain_path(disk_path)
    {
        let plain_on_disk = plain == disk_path;
        files.push(DiscoveredFile {
            source: agent.into(),
            path: plain,
            plain_on_disk,
            meta: metadata(),
            root_order,
        });
    }
}

/// Claude writes a workflow run's journal of agent starts and results beside
/// its agents' transcripts; it is not a session. Rule: docs/formats.md
/// `claude_workflow_journal`.
fn workflow_journal(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "journal.jsonl")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|n| n == "workflows")
}
