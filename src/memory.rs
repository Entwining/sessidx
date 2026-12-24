//! The memory files Claude Code and Codex keep in the home directory, read on
//! request and never indexed: a session log records what an agent wrote at the
//! time, while these files hold what each agent loads now, which consolidation,
//! manual edits, and deletions change without a log record. Rule:
//! docs/formats.md `memory_sources`.

use crate::{
    adapters::{Adapter, CLAUDE, CODEX},
    output::{Print, Room, counted, directory, number, one_line, push_block, time},
    query::{Cut, Terms},
    redaction::redact,
};
use serde::Serialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Instant, SystemTime},
};

/// What a memory file is, which says how far it can be trusted, in the order
/// results list them: a `note` is a Codex ad hoc note, which records what the
/// user asked it to keep and which its next consolidation folds in; `memory`
/// is a fact Claude Code wrote down; `summary` and `consolidated` are what a
/// Codex model wrote from sessions and notes, and `index` the list of Claude
/// Code's memories, which repeat them; a `rollout_summary` describes one past
/// Codex session, so it is history rather than current state. Rule:
/// docs/formats.md `memory_sections`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Note,
    Memory,
    Summary,
    Consolidated,
    Index,
    RolloutSummary,
}

impl Kind {
    fn words(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Memory => "memory",
            Self::Summary => "summary",
            Self::Consolidated => "consolidated memory",
            Self::Index => "index of memories",
            Self::RolloutSummary => "summary of one session",
        }
    }
}

/// How much of a matched section a record shows.
pub const EXCERPT_BYTES: usize = 1024;

struct File {
    agent: &'static Adapter,
    kind: Kind,
    path: PathBuf,
    modified: Option<SystemTime>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub agent: &'static Adapter,
    pub kind: Kind,
    pub path: String,
    pub first_line: usize,
    pub last_line: usize,
    pub heading: Option<String>,
    pub modified_at: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<Cut>,
}

impl Print for Hit {
    fn kind(&self) -> &'static str {
        "memory"
    }

    fn text(&self, out: &mut String) {
        *out += &format!(
            "{}:{}-{} · {} {}",
            directory(&self.path),
            self.first_line,
            self.last_line,
            self.agent.name,
            self.kind.words()
        );
        if let Some(modified) = &self.modified_at {
            *out += &format!(" · changed {}", time(modified, None));
        }
        let mut marks = ("", "");
        if let Some(cut) = self.cut.first() {
            *out += &format!(" · {} of {} bytes", number(cut.kept), number(cut.bytes));
            if cut.offset > 0 {
                marks.0 = "…";
                // The part shown may not hold the heading.
                if let Some(heading) = &self.heading {
                    *out += &format!("\n    {}", one_line(heading));
                }
            }
            if cut.offset + cut.kept < cut.bytes {
                marks.1 = "…";
            }
        }
        out.push('\n');
        push_block(
            out,
            "    ",
            &format!("{}{}{}", marks.0, self.text.trim_end(), marks.1),
        );
    }
}

/// A directory an agent keeps memory in, the memory files found there, and
/// the sections of them that matched, on this page or not.
#[derive(Debug, Serialize)]
pub struct Store {
    pub agent: &'static Adapter,
    pub path: String,
    pub files: usize,
    pub matched_sections: usize,
}

/// A file or directory that exists but could not be read, and why.
#[derive(Debug, Serialize)]
pub struct Unreadable {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Default)]
pub struct Found {
    /// Every matched section, by kind, then newest file first.
    pub hits: Vec<Hit>,
    pub stores: Vec<Store>,
    pub unreadable: Vec<Unreadable>,
    /// Files the deadline left unread, the last in result order.
    pub files_left: usize,
    pub sections: usize,
    pub bytes: u64,
    pub files: usize,
}

impl Found {
    /// What was not read, each with what to do, and nothing once all was. Rule:
    /// docs/formats.md `memory_page`.
    pub fn incomplete(&self) -> Vec<String> {
        let mut causes = Vec::new();
        if self.files_left > 0 {
            causes.push(format!(
                "the time ran out with {} unread; run this again, or with --agent",
                counted(self.files_left, "file", "files")
            ));
        }
        let failed = self.unreadable.iter().map(|failed| {
            format!(
                "cannot read {}: {}; make it readable and run this again",
                failed.path, failed.error
            )
        });
        causes.extend(failed.take(3));
        if self.unreadable.len() > 3 {
            let others = self.unreadable.len() - 3;
            causes.push(format!(
                "{} more cannot be read either",
                counted(others, "path", "paths")
            ));
        }
        causes
    }
}

/// Why a page held fewer sections than were matched, as in `search`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    Limit,
    PageSize,
}

/// Every section of the memory files under `home` of `agents`, or of every
/// agent, that holds the terms once redacted, by kind, then newest file first.
/// Rule: docs/formats.md `memory_sections`.
pub fn search(home: &Path, agents: &[&Adapter], terms: &Terms, deadline: Instant) -> Found {
    let terms = terms.lowercase();
    let mut found = Found::default();
    let mut files = Vec::new();
    let wanted = |agent| agents.is_empty() || agents.contains(&agent);
    if wanted(&CLAUDE) {
        let projects = home.join(".claude/projects");
        for project in entries(&projects, &mut found) {
            markdown(
                &project.join("memory"),
                &CLAUDE,
                &mut files,
                &mut found,
                |name| {
                    Some(if name == "MEMORY.md" {
                        Kind::Index
                    } else {
                        Kind::Memory
                    })
                },
            );
        }
        found.stores.push(store(&CLAUDE, &projects, files.len()));
    }
    if wanted(&CODEX) {
        // Codex reads `memories_v2` once a setting in `config.toml` says so,
        // and Sessidx does not read that file, which can hold credentials. A
        // `memories_v2` that cannot be checked is not taken to be absent.
        let v2 = home.join(".codex/memories_v2");
        let codex = match fs::metadata(&v2) {
            Err(e) if absent(&e) => home.join(".codex/memories"),
            _ => v2,
        };
        let before = files.len();
        markdown(&codex, &CODEX, &mut files, &mut found, |name| match name {
            "memory_summary.md" => Some(Kind::Summary),
            "MEMORY.md" => Some(Kind::Consolidated),
            _ => None,
        });
        let notes = codex.join("extensions/ad_hoc/notes");
        markdown(&notes, &CODEX, &mut files, &mut found, |_| Some(Kind::Note));
        let rollouts = codex.join("rollout_summaries");
        markdown(&rollouts, &CODEX, &mut files, &mut found, |_| {
            Some(Kind::RolloutSummary)
        });
        found
            .stores
            .push(store(&CODEX, &codex, files.len() - before));
    }

    // Codex rewrites every rollout summary when it consolidates, so their
    // names, which start with the session's time, order them.
    files.sort_by(|a, b| {
        (a.kind.cmp(&b.kind))
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| b.path.cmp(&a.path))
    });
    for (read, file) in files.iter().enumerate() {
        if Instant::now() >= deadline {
            found.files_left = files[read..].len();
            break;
        }
        let bytes = match fs::read(&file.path) {
            Ok(bytes) => bytes,
            Err(e) if absent(&e) => continue,
            Err(e) => {
                found.unreadable.push(unreadable(&file.path, &e));
                continue;
            }
        };
        found.files += 1;
        found.bytes += bytes.len() as u64;
        let text = String::from_utf8_lossy(&bytes);
        for section in sections(&text) {
            found.sections += 1;
            if let Some(hit) = matched(file, &section, &terms) {
                found.hits.push(hit);
                for store in found.stores.iter_mut().filter(|s| s.agent == file.agent) {
                    store.matched_sections += 1;
                }
            }
        }
    }
    found
}

/// Cuts `hits` to one page of at most `limit` sections, and says why when that
/// left some out. Rule: docs/formats.md `memory_page`.
pub fn page(hits: &mut Vec<Hit>, limit: usize, room: Room) -> Option<EndedBy> {
    let mut bytes = 0;
    for (i, hit) in hits.iter().enumerate() {
        let why = if i == limit {
            EndedBy::Limit
        } else {
            let line = room.len(hit);
            if i > 0 && bytes + line > room.bytes {
                EndedBy::PageSize
            } else {
                bytes += line;
                continue;
            }
        };
        hits.truncate(i);
        return Some(why);
    }
    None
}

fn store(agent: &'static Adapter, path: &Path, files: usize) -> Store {
    Store {
        agent,
        path: path.display().to_string(),
        files,
        matched_sections: 0,
    }
}

/// A path that is missing or under a file is no memory, not a failure.
fn absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn unreadable(path: &Path, e: &io::Error) -> Unreadable {
    Unreadable {
        path: path.display().to_string(),
        error: e.to_string(),
    }
}

fn entries(dir: &Path, found: &mut Found) -> Vec<PathBuf> {
    let read = fs::read_dir(dir).and_then(|d| d.map(|e| e.map(|e| e.path())).collect());
    match read {
        Ok(paths) => paths,
        Err(e) => {
            if !absent(&e) {
                found.unreadable.push(unreadable(dir, &e));
            }
            Vec::new()
        }
    }
}

/// The visible `*.md` files directly in `dir` that `kind` names. Backups such
/// as `x.md.bak` and lock files are not memory, and a link is not followed, as
/// links inside a session root are not, since it can lead outside the store.
fn markdown(
    dir: &Path,
    agent: &'static Adapter,
    files: &mut Vec<File>,
    found: &mut Found,
    kind: impl Fn(&str) -> Option<Kind>,
) {
    for path in entries(dir, found) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Some(kind) = (!name.starts_with('.') && name.ends_with(".md"))
            .then(|| kind(name))
            .flatten()
        else {
            continue;
        };
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => files.push(File {
                agent,
                kind,
                modified: meta.modified().ok(),
                path,
            }),
            Ok(_) => {}
            Err(e) if absent(&e) => {}
            Err(e) => found.unreadable.push(unreadable(&path, &e)),
        }
    }
}

struct Section<'a> {
    first_line: usize,
    last_line: usize,
    heading: Option<&'a str>,
    text: &'a str,
}

/// A Markdown file split before each heading outside a code fence, so that a
/// match holds all its terms within one topic. Text before the first heading,
/// such as front matter, is a section of its own.
fn sections(text: &str) -> Vec<Section<'_>> {
    let mut sections = Vec::new();
    let (mut start, mut first_line, mut heading) = (0, 1, None);
    let mut fence: Option<&str> = None;
    let mut offset = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|m| line.trim_start().starts_with(m));
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some(open), Some(m)) if open == m => fence = None,
            _ => {}
        }
        if fence.is_none() && is_heading(line) {
            if offset > start {
                sections.push(Section {
                    first_line,
                    last_line: i,
                    heading,
                    text: &text[start..offset],
                });
            }
            (start, first_line, heading) = (offset, i + 1, Some(line.trim_end()));
        }
        offset += line.len();
    }
    sections.push(Section {
        first_line,
        last_line: text.split_inclusive('\n').count(),
        heading,
        text: &text[start..],
    });
    sections
}

fn is_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes) && line[hashes..].starts_with([' ', '\t', '\n', '\r'])
}

/// The section as a hit when its redacted text holds the terms, ignoring
/// case. Matching the redacted text means a search cannot confirm a value that
/// redaction withholds.
fn matched(file: &File, section: &Section<'_>, terms: &Terms) -> Option<Hit> {
    // Redaction only removes text, so a section whose original text lacks a
    // term is not redacted at all.
    let raw = section.text.to_lowercase();
    if terms.holding(|t| holds(&raw, t)).is_empty() {
        return None;
    }
    let text = redact(section.text);
    let lower = text.to_lowercase();
    let holding = terms.holding(|t| holds(&lower, t));
    if holding.is_empty() {
        return None;
    }
    let (text, cut) = excerpt(text, &holding);
    Some(Hit {
        agent: file.agent,
        kind: file.kind,
        path: file.path.display().to_string(),
        first_line: section.first_line,
        last_line: section.last_line,
        heading: section.heading.map(redact),
        modified_at: file.modified.and_then(|t| {
            jiff::Timestamp::try_from(t)
                .ok()
                .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        }),
        text,
        cut,
    })
}

/// Whether lowercase `text` holds `term` as `search` matches it: a term that
/// starts or ends with an ASCII letter or digit only where no other one
/// adjoins it there, as a whole word, and other text, such as Chinese, as it
/// is.
fn holds(text: &str, term: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let (first, last) = (term.chars().next(), term.chars().next_back());
    text.match_indices(term).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + term.len()..].chars().next();
        !(word(first) && word(before)) && !(word(last) && word(after))
    })
}

/// At most [`EXCERPT_BYTES`] of a section, from the first line holding the
/// most of the terms by which it matches.
fn excerpt(text: String, terms: &[&str]) -> (String, Vec<Cut>) {
    if text.len() <= EXCERPT_BYTES {
        return (text, Vec::new());
    }
    let mut best = (0, 0);
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let lower = line.to_lowercase();
        let held = terms.iter().filter(|t| holds(&lower, t)).count();
        if held > best.0 {
            best = (held, offset);
        }
        offset += line.len();
    }
    let start = text.floor_char_boundary(best.1.min(text.len() - EXCERPT_BYTES));
    let end = text.floor_char_boundary(start + EXCERPT_BYTES);
    let cut = Cut {
        field: "/text".into(),
        bytes: text.len(),
        offset: start,
        kept: end - start,
    };
    (text[start..end].to_owned(), vec![cut])
}
