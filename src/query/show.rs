use super::{
    named_one,
    page::{CURSOR_MISMATCH, Coverage, Cut, RECORDS, SELECTOR, What, is_false, milliseconds},
    ranges::{Log, Shared, display_range},
    session::{ARCHIVED, ASSISTANT_MESSAGES, Head, USER_MESSAGES, start},
    split_reference,
};
use crate::{
    adapters::{self, Transcript},
    model::{Item, State, name},
    normalize::output_text,
    output::{
        Print, Room, counted, directory, first_chars, number, one_line, push_block, quoted, time,
    },
    redaction::{Label, redact},
    store::MAX_RECORD,
};
use anyhow::{Context, Result};
use clap::ValueEnum;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// How much of a text a view shows at least, unless `--full` asks for all of it.
const CUT_CHARS: usize = 500;

/// How much of the message or call beside a record says what it is.
const LINK_CHARS: usize = 160;

/// Whose side of a conversation to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Speaker {
    User,
    Assistant,
}

/// What `show` was asked.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    pub roots: Vec<crate::discovery::Root>,
    pub targets: Vec<String>,
    /// Where the conversation of the first target starts.
    pub from: Option<i64>,
    /// How many records to add on each side of a named one.
    pub around: usize,
    pub role: Option<Speaker>,
    pub full: bool,
    pub raw: bool,
    /// Where the record that the first target names goes on.
    pub place: Option<Place>,
}

/// Where the next page of a named record starts: a line, which is the
/// record's own or that of a neighbor, a text of the record there, and an
/// offset in that. The digest is the record's, so that parts of two versions
/// are never joined. Rule: docs/formats.md `show_cursor`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub line: i64,
    pub ordinal: i64,
    pub offset: usize,
    pub digest: String,
}

/// The targets, and where the first of them goes on, for the next page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Next {
    pub targets: Vec<String>,
    pub from: Option<i64>,
    pub place: Option<Place>,
}

/// One page of what the targets name.
#[derive(Debug, Default)]
pub struct Reading {
    pub blocks: Vec<Block>,
    /// What is here, in words.
    pub here: String,
    pub next: Option<Next>,
    /// Targets that could not be opened, of all on this page.
    pub failed: usize,
    /// The record of a view that is longer than a page, so that a part of it is
    /// left out.
    pub cut: Option<String>,
    pub coverage: Coverage,
}

/// What a target names in a transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Session,
    Range(i64, i64),
    Record(i64),
}

/// A part of the page.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Block {
    Session(Box<Opened>),
    Named(Box<Named>),
    Event(Box<Event>),
    Calls(Calls),
    Raw(Box<Raw>),
    Omitted(Omitted),
    Failed { target: String, error: String },
}

/// The session a conversation or a range is of.
#[derive(Debug, Serialize)]
pub struct Opened {
    #[serde(flatten)]
    pub head: Head,
    #[serde(skip)]
    id_opens_more: bool,
    pub model: Option<String>,
    /// The number of its last record.
    pub last_line: i64,
    /// The lines that a range asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<(i64, i64)>,
}

/// The record that a reference names.
#[derive(Debug, Serialize)]
pub struct Named {
    pub agent: String,
    pub session_id: String,
    pub session_kind: String,
    pub path: String,
    #[serde(skip_serializing_if = "is_false")]
    pub archived: bool,
    pub cwd: Option<String>,
    pub line_no: i64,
    pub ts: Option<String>,
    #[serde(rename = "ref")]
    pub reference: String,
    /// The last message of the user before it.
    pub asked: Option<Link>,
}

/// Another record, and how it begins.
#[derive(Debug, Serialize)]
pub struct Link {
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
}

/// A message, call, or result.
#[derive(Debug, Serialize)]
pub struct Event {
    pub line_no: i64,
    pub ts: Option<String>,
    #[serde(flatten)]
    pub what: What,
    pub text: String,
    /// The index holds only the beginning of this text, and the rest was not
    /// read from the log.
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// The call that a result answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<Link>,
    /// The results of a call.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<String>,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<Cut>,
    /// The length of the whole text in characters, where a view cut it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characters: Option<usize>,
    /// The text that a view cut.
    #[serde(skip)]
    uncut: Option<String>,
    /// It is what the target names, and not one of several in a view.
    #[serde(skip)]
    whole: bool,
    /// The day the view's header gives.
    #[serde(skip)]
    day: Option<String>,
    #[serde(skip)]
    ordinal: i64,
}

/// The tool calls between two messages.
#[derive(Debug, Serialize)]
pub struct Calls {
    pub first_line: i64,
    pub last_line: i64,
    #[serde(rename = "ref")]
    pub reference: String,
    /// How many calls of each tool, the most used first.
    pub calls: Vec<(String, usize)>,
    pub failed: usize,
}

/// A record in the agent's own JSON shape, redacted, or a part of its text, or
/// why it cannot be read.
#[derive(Debug, Serialize)]
pub struct Raw {
    pub line_no: i64,
    pub ts: Option<String>,
    pub role: String,
    #[serde(flatten)]
    pub body: Body,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<Cut>,
    #[serde(skip)]
    whole: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Record(Json),
    Part(String),
    Unavailable(String),
}

/// Texts of one record that a page of a view has no room for.
#[derive(Debug, Serialize)]
pub struct Omitted {
    pub events: usize,
    #[serde(rename = "ref")]
    pub reference: String,
}

impl Print for Block {
    fn kind(&self) -> &'static str {
        match self {
            Self::Session(_) => "session",
            Self::Named(_) => "target",
            Self::Event(_) => "event",
            Self::Calls(_) => "calls",
            Self::Raw(_) => "record",
            Self::Omitted(_) => "omitted",
            Self::Failed { .. } => "error",
        }
    }

    fn text(&self, out: &mut String) {
        match self {
            Self::Session(opened) => opened.text(out),
            Self::Named(named) => named.text(out),
            Self::Event(event) => event.text(out),
            Self::Calls(calls) => calls.text(out),
            Self::Raw(raw) => raw.text(out),
            Self::Omitted(omitted) => {
                *out += &format!(
                    "    {} more of this record: {}\n",
                    counted(omitted.events, "text", "texts"),
                    omitted.reference
                );
            }
            Self::Failed { target, error } => {
                *out += &format!("{}: ERROR: {}\n", one_line(target), one_line(error));
            }
        }
    }
}

impl Opened {
    fn text(&self, out: &mut String) {
        let head = &self.head;
        if self.id_opens_more {
            *out += &format!("session {} · {}\n", quoted(&head.session_id), head.line());
        } else {
            *out += &format!("{} · {}\n", head.reference, head.line());
        }
        let model = self.model.as_deref().unwrap_or("no model recorded");
        let archived = if head.archived {
            " (archived: this file is gone, and only show and grep read it)"
        } else {
            ""
        };
        *out += &format!(
            "path {}{archived} · {}\n",
            one_line(&head.path),
            one_line(model)
        );
        *out += &format!(
            "its last line is :{}; if line :N below is cut, show {}:N prints it whole\n",
            self.last_line, head.reference
        );
    }
}

impl Named {
    fn text(&self, out: &mut String) {
        let ts = self.ts.as_deref();
        *out += &format!(
            "{} · {} · {} · {} · {}\n",
            self.reference,
            self.agent,
            self.session_kind,
            ts.map_or_else(|| "no time recorded".into(), |ts| time(ts, None)),
            (self.cwd.as_deref()).map_or_else(|| "no directory recorded".into(), directory)
        );
        if let Some(asked) = &self.asked {
            *out += &format!("  asked at {}: {}\n", asked.reference, asked.text);
        }
    }
}

impl Event {
    /// Shows the first `limit` characters of a text that the view cut.
    fn cut_to(&mut self, limit: usize) {
        let Some(uncut) = &self.uncut else {
            return;
        };
        let (kept, all) = first_chars(uncut, limit);
        self.text = kept.to_owned();
        self.cut = Vec::from_iter((!all).then(|| Cut {
            field: "/text".into(),
            bytes: uncut.len(),
            offset: 0,
            kept: kept.len(),
        }));
    }

    fn text(&self, out: &mut String) {
        let mut heading = if self.whole {
            format!("  {}", self.what)
        } else {
            format!(":{} {}", self.line_no, self.what)
        };
        if let (false, Some(ts)) = (self.whole, &self.ts) {
            heading += &format!(" · {}", time(ts, self.day.as_deref()));
        }
        let over = if self.truncated { "over " } else { "" };
        match (&self.cut[..], self.characters) {
            ([_, ..], Some(all)) => {
                let shown = self.text.chars().count();
                heading += &format!(" · {} of {over}{} characters", number(shown), number(all));
            }
            ([cut, ..], None) => {
                heading += &format!(
                    " · bytes {} to {} of {over}{}",
                    number(cut.offset + 1),
                    number(cut.offset + cut.kept),
                    number(cut.bytes)
                );
            }
            ([], _) if self.truncated => {
                heading += &format!(" · the first {} bytes", number(self.text.len()));
            }
            ([], _) if self.whole => {
                heading += &format!(" · {}", counted(self.text.len(), "byte", "bytes"));
            }
            ([], _) => {}
        }
        *out += &heading;
        out.push('\n');
        if let Some(call) = &self.call {
            *out += &format!("  answers {}: {}\n", call.reference, call.text);
        }
        if !self.results.is_empty() {
            *out += &format!("  answered at {}\n", self.results.join(", "));
        }
        let more = self.truncated || self.cut.first().is_some_and(goes_on);
        push_block(
            out,
            "    ",
            &format!("{}{}", self.text, if more { "…" } else { "" }),
        );
    }
}

/// Whether the text has more behind the part that is shown. The mark that says
/// so also keeps the spaces before it, as the end of a text is trimmed.
fn goes_on(cut: &Cut) -> bool {
    cut.offset + cut.kept < cut.bytes
}

impl Calls {
    /// The tools named on the line; the others are counted together.
    const NAMED: usize = 6;

    fn text(&self, out: &mut String) {
        let all: usize = self.calls.iter().map(|(_, n)| n).sum();
        let mut tools: Vec<String> = (self.calls.iter().take(Self::NAMED))
            .map(|(tool, n)| format!("{} {n}", start(tool, 40)))
            .collect();
        let others: usize = self.calls.iter().skip(Self::NAMED).map(|(_, n)| n).sum();
        if others > 0 {
            tools.push(format!("other tools {others}"));
        }
        let lines = if self.first_line == self.last_line {
            format!(":{}", self.first_line)
        } else {
            format!(":{}-{}", self.first_line, self.last_line)
        };
        *out += &format!(
            "{lines} {} ({})",
            counted(all, "tool call", "tool calls"),
            tools.join(", ")
        );
        if self.failed > 0 {
            *out += &format!(", {} failed", self.failed);
        }
        out.push('\n');
    }
}

impl Raw {
    fn text(&self, out: &mut String) {
        *out += &if self.whole {
            format!("  {} record", self.role)
        } else {
            format!(":{} {} record", self.line_no, self.role)
        };
        if let Some(cut) = self.cut.first() {
            *out += &format!(
                " · bytes {} to {} of {}",
                number(cut.offset + 1),
                number(cut.offset + cut.kept),
                number(cut.bytes)
            );
        }
        out.push('\n');
        let more = self.cut.first().is_some_and(goes_on);
        push_block(
            out,
            "    ",
            &match &self.body {
                Body::Record(record) => record.to_string(),
                Body::Part(part) if more => format!("{part}…"),
                Body::Part(part) => part.clone(),
                Body::Unavailable(reason) => format!("unavailable: {reason}"),
            },
        );
    }
}

/// A transcript that a target opens.
struct Source {
    id: i64,
    agent: String,
    path: String,
    session_id: String,
    /// What names it in a reference.
    selector: String,
    first_line: i64,
    last_line: i64,
}

impl Source {
    fn read(db: &Connection, id: i64) -> Result<Self> {
        Ok(db
            .prepare_cached(&format!(
                "SELECT s.agent,s.path,s.session_id,{SELECTOR},coalesce((SELECT min(line_no) FROM records WHERE transcript_id=s.id),0),coalesce((SELECT max(line_no) FROM records WHERE transcript_id=s.id),0) FROM transcripts s WHERE s.id=?"
            ))?
            .query_row([id], |r| {
                Ok(Self {
                    id,
                    agent: r.get(0)?,
                    path: r.get(1)?,
                    session_id: r.get(2)?,
                    selector: r.get(3)?,
                    first_line: r.get(4)?,
                    last_line: r.get(5)?,
                })
            })?)
    }

    fn at(&self, line: i64) -> String {
        format!("{}:{line}", self.selector)
    }

    fn lines(&self, first: i64, last: i64) -> String {
        if first == last {
            self.at(first)
        } else {
            format!("{}:{first}-{last}", self.selector)
        }
    }
}

/// The transcripts and the scope of a target.
fn resolve(db: &Connection, target: &str) -> Result<(Vec<Source>, Scope)> {
    let (selector, lines) = split_reference(target);
    let Some((first, last)) = lines else {
        let ids = super::session_transcripts(db, target)?;
        let sources = ids.into_iter().map(|id| Source::read(db, id));
        return Ok((sources.collect::<Result<_>>()?, Scope::Session));
    };
    let source = Source::read(db, named_one(db, selector)?)?;
    let scope = if first == last {
        Scope::Record(first)
    } else {
        anyhow::ensure!(
            first < last,
            "the range {first}-{last} ends before it starts; give the lower line first"
        );
        Scope::Range(first, last)
    };
    Ok((vec![source], scope))
}

/// Reads records from their logs, each checked against the index.
struct Logs<'db> {
    db: &'db Connection,
    roots: &'db [crate::discovery::Root],
    shared: Shared,
    open: Option<super::ranges::CachedSource>,
}

impl Logs<'_> {
    fn bytes(&mut self, source: &Source, line: i64) -> Result<Vec<u8>> {
        let (dev, inode, digest, offset, length, pack, start) = self
            .db
            .prepare_cached(
                "SELECT f.dev,f.inode,r.digest,r.byte_off,r.byte_len,m.pack_id,m.byte_off FROM records r
                 JOIN transcripts s ON s.id=r.transcript_id JOIN files f ON f.id=s.file_id
                 LEFT JOIN pack_members m ON m.path=s.path AND m.pack_id=f.pack_id
                 WHERE r.transcript_id=? AND r.line_no=?",
            )?
            .query_row([source.id, line], |r| {
                <(u64, u64, [u8; 8], Option<u64>, u64, Option<i64>, Option<u64>)>::try_from(r)
            })?;
        anyhow::ensure!(
            length <= MAX_RECORD as u64,
            "the record has {length} bytes, more than the {MAX_RECORD} that are read of one"
        );
        let Some(offset) = offset else {
            return (self.shared).read(&source.agent, &source.path, line, length, digest);
        };
        if let Some(packed) = pack.zip(start) {
            return self.shared.read_packed(packed, offset, length, digest);
        }
        let mut bytes = Vec::new();
        let mut log = Log {
            roots: self.roots,
            path: &source.path,
            expected: (dev, inode),
            source: &mut self.open,
        };
        log.check()?;
        log.read(offset, length, digest, &mut bytes)?;
        Ok(bytes)
    }
}

/// A page being filled. Rule: docs/formats.md `display_page`.
struct Page<'db> {
    db: &'db Connection,
    logs: Logs<'db>,
    ask: &'db Ask,
    room: Room,
    used: usize,
    reading: Reading,
    /// What the target's first unit takes along.
    head: Option<Block>,
}

impl Page<'_> {
    fn len(&self, blocks: &[Block]) -> usize {
        blocks.iter().map(|block| self.room.len(block)).sum()
    }

    fn push(&mut self, block: Block) {
        self.used += self.room.len(&block);
        self.reading.blocks.push(block);
    }

    fn left(&self) -> usize {
        self.room.bytes.saturating_sub(self.used)
    }

    /// Adds the header of a target that has nothing under it. It stays in
    /// `head` when the page has no room for it.
    fn add_head(&mut self) {
        if self.head.is_some() {
            self.add(Vec::new());
        }
    }

    /// Adds what a view shows of one record, or says that the page is full. On
    /// a page that holds nothing yet but the name of a record it is cut to what
    /// fits, so that every page goes forward.
    fn add(&mut self, mut unit: Vec<Block>) -> bool {
        if let Some(head) = self.head.take() {
            unit.insert(0, head);
        }
        if self.len(&unit) <= self.left() {
            unit.into_iter().for_each(|block| self.push(block));
            return true;
        }
        if !matches!(self.reading.blocks[..], [] | [Block::Named(_)]) {
            if matches!(unit[0], Block::Session(_) | Block::Named(_)) {
                self.head = Some(unit.remove(0));
            }
            return false;
        }
        // What says how much was left out of the record.
        const OMITTED: usize = 512;
        let mut left_out: Option<Omitted> = None;
        for mut block in unit {
            let reference = match &block {
                Block::Event(event) => event.reference.clone(),
                Block::Raw(raw) => raw.reference.clone(),
                _ => {
                    self.push(block);
                    continue;
                }
            };
            self.reading.cut.get_or_insert_with(|| reference.clone());
            if let Some(left_out) = &mut left_out {
                left_out.events += 1;
                continue;
            }
            let room = self.left().saturating_sub(OMITTED);
            if self.room.len(&block) <= room || shrink(&mut block, self.room, room) {
                self.push(block);
            } else {
                left_out = Some(Omitted {
                    events: 1,
                    reference,
                });
            }
        }
        if let Some(omitted) = left_out {
            self.push(Block::Omitted(omitted));
        }
        true
    }

    /// Gives the room left on a page that holds all it was asked for to the
    /// texts that a view cut: whole if they fit, and otherwise the same length
    /// for each. Rule: docs/formats.md `show_page_room`.
    fn lengthen(&mut self) {
        let (room, mut spare) = (self.room, self.left());
        let mut texts: Vec<(&mut Block, u64)> = Vec::new();
        let mut longest = 0;
        for block in &mut self.reading.blocks {
            let len = room.len(block);
            let Block::Event(event) = &*block else {
                continue;
            };
            if event.uncut.is_some() {
                spare += len;
                longest = longest.max(event.characters.unwrap_or_default());
                let shown = event.text.len() as u64;
                texts.push((block, shown));
            }
        }
        let mut cut_to = |limit: usize| {
            let mut left = Some(spare);
            for (block, _) in &mut texts {
                if let Block::Event(event) = &mut **block {
                    event.cut_to(limit);
                }
                left = left.and_then(|left| left.checked_sub(room.len(*block)));
                if left.is_none() {
                    return false;
                }
            }
            true
        };
        // A printed character takes a byte or more, so a longer text does not fit.
        if longest > room.bytes || !cut_to(longest) {
            let limit = highest(CUT_CHARS, longest.min(room.bytes), &mut cut_to);
            cut_to(limit);
        }
        for (block, before) in texts {
            if let Block::Event(event) = block {
                self.reading.coverage.bytes += event.text.len() as u64 - before;
            }
        }
    }
}

/// The highest number below `over` that fits, where `low`, which is less, does.
fn highest(mut low: usize, mut over: usize, mut fits: impl FnMut(usize) -> bool) -> usize {
    while low + 1 < over {
        let middle = usize::midpoint(low, over);
        if fits(middle) {
            low = middle;
        } else {
            over = middle;
        }
    }
    low
}

/// Cuts the text of `block` to the longest that fits `bytes` printed ones, and
/// says whether any does.
fn shrink(block: &mut Block, room: Room, bytes: usize) -> bool {
    let (whole, before) = match block {
        Block::Event(event) => (event.text.clone(), event.cut.first().cloned()),
        Block::Raw(raw) => match &raw.body {
            Body::Record(record) => (record.to_string(), None),
            Body::Part(part) => (part.clone(), raw.cut.first().cloned()),
            Body::Unavailable(_) => return true,
        },
        _ => return true,
    };
    let mut cut_to = |limit: usize| {
        let kept = whole.floor_char_boundary(limit);
        let part = whole[..kept].to_owned();
        let cut = Cut {
            field: String::new(),
            bytes: before.as_ref().map_or(whole.len(), |cut| cut.bytes),
            offset: before.as_ref().map_or(0, |cut| cut.offset),
            kept,
        };
        match block {
            Block::Event(event) => {
                event.text = part;
                event.cut = vec![Cut {
                    field: "/text".into(),
                    ..cut
                }];
            }
            Block::Raw(raw) => {
                raw.body = Body::Part(part);
                raw.cut = vec![Cut {
                    field: "/part".into(),
                    ..cut
                }];
            }
            _ => {}
        }
        (kept, room.len(&*block))
    };
    // Four bytes hold any character, so a cut text always has one. With less room
    // there is nothing to search.
    let over = whole.len().min(bytes) + 1;
    let fits = highest(3, over.max(4), |limit| cut_to(limit).1 <= bytes);
    fits > 3 && cut_to(fits).0 > 0
}

/// What the targets name, in their order, on one page. A target that cannot be
/// opened has its error in its place. Rule: docs/formats.md `show_views`.
pub fn show(db: &Connection, ask: &Ask, room: Room) -> Result<Reading> {
    let mut page = Page {
        db,
        logs: Logs {
            db,
            roots: &ask.roots,
            shared: Shared::new(db, std::time::Instant::now() + crate::BUDGET)?,
            open: None,
        },
        ask,
        room,
        used: 0,
        reading: Reading::default(),
        head: None,
    };
    let mut here = Vec::new();
    for (n, target) in ask.targets.iter().enumerate() {
        let read = resolve(db, target).and_then(|(sources, scope)| {
            ask.check(n, target, scope)?;
            page.target(n, target, &sources, scope)
        });
        let later = &ask.targets[n + 1..];
        match read {
            Ok((words, next)) => {
                here.extend(words);
                if let Some(mut next) = next {
                    next.targets.extend_from_slice(later);
                    page.reading.next = Some(next);
                    break;
                }
            }
            Err(e) if ask.targets.len() == 1 => return Err(e),
            Err(e) => {
                page.head = None;
                let failed = Block::Failed {
                    target: target.clone(),
                    error: redact(&format!("{e:#}")),
                };
                if !page.add(vec![failed]) {
                    page.reading.next = Some(Next {
                        targets: ask.targets[n..].to_vec(),
                        ..Next::default()
                    });
                    break;
                }
                page.reading.failed += 1;
                page.reading.coverage.source_of(&e);
            }
        }
    }
    // A page that ends early shows the course of what it holds, and one with a
    // record longer than a page is full.
    if page.reading.next.is_none() && page.reading.cut.is_none() {
        page.lengthen();
    }
    let mut reading = page.reading;
    reading.here = if ask.targets.len() == 1 {
        here.join(", ")
    } else {
        format!("{} of {} targets", here.len(), ask.targets.len())
    };
    reading.coverage.incomplete |=
        reading.failed > 0 || reading.cut.is_some() || reading.next.is_some();
    Ok(reading)
}

impl Ask {
    /// Refuses an option that the shape of the target has no use for, because
    /// the answer would not say that it was passed over.
    fn check(&self, n: usize, target: &str, scope: Scope) -> Result<()> {
        let session = scope == Scope::Session;
        anyhow::ensure!(
            self.role.is_none() || !self.raw,
            "--role applies to the conversation, and --raw prints records; leave one out"
        );
        anyhow::ensure!(
            self.role.is_none() || session,
            "--role applies to a session, and {target} names lines of one"
        );
        anyhow::ensure!(
            self.from.is_none() || n > 0 || session,
            "--from applies to a session, and {target} names lines of one"
        );
        anyhow::ensure!(
            self.around == 0 || matches!(scope, Scope::Record(_)),
            "--around applies to SESSION:LINE; for what is around {target}, name a range as SESSION:A-B"
        );
        Ok(())
    }
}

/// What a target's part of the status says, and how the target goes on.
type Shown = (Option<String>, Option<Next>);

impl Page<'_> {
    fn target(
        &mut self,
        n: usize,
        target: &str,
        sources: &[Source],
        scope: Scope,
    ) -> Result<Shown> {
        let from = self.ask.from.filter(|_| n == 0);
        let place = self.ask.place.as_ref().filter(|_| n == 0);
        anyhow::ensure!(
            place.is_none() || matches!(scope, Scope::Record(_)),
            CURSOR_MISMATCH
        );
        match scope {
            Scope::Session => self.sessions(target, sources, from),
            Scope::Range(first, last) => self.range(&sources[0], first, last),
            Scope::Record(line) => self.record(target, &sources[0], line, place),
        }
    }

    /// The transcripts of a session, in the order they began. Each numbers its
    /// own lines, so `from` belongs to the first.
    fn sessions(&mut self, target: &str, sources: &[Source], from: Option<i64>) -> Result<Shown> {
        let mut here = Vec::new();
        for (i, source) in sources.iter().enumerate() {
            let from = from.filter(|_| i == 0).unwrap_or(0);
            anyhow::ensure!(
                from <= source.last_line,
                "{} ends at line {}, before --from {from}",
                source.selector,
                source.last_line
            );
            let opened = self.opened(source, None)?;
            let total = match self.ask.role {
                None => opened.head.messages,
                Some(role) => {
                    let messages = if role == Speaker::User {
                        USER_MESSAGES
                    } else {
                        ASSISTANT_MESSAGES
                    };
                    (self.db)
                        .prepare_cached(&format!("SELECT {messages}"))?
                        .query_row([source.id], |r| r.get(0))?
                }
            };
            self.head = Some(Block::Session(Box::new(opened)));
            let (shown, last, next) = if self.ask.raw {
                self.raw_lines(source, from, i64::MAX)?
            } else {
                self.conversation(source, from)?
            };
            if self.head.is_none() {
                let unit = if self.ask.raw {
                    counted(shown, "record", "records")
                } else {
                    let whose = self.ask.role.map(|role| format!(" of the {}", name(role)));
                    format!(
                        "{} of {} messages{}",
                        number(shown),
                        number(total),
                        whose.unwrap_or_default()
                    )
                };
                here.push(format!(
                    "{unit}, lines {} to {last} of {}",
                    from.max(source.first_line),
                    source.last_line
                ));
            }
            if next.is_some() || self.head.is_some() {
                let mut targets: Vec<String> =
                    sources[i..].iter().map(|s| s.selector.clone()).collect();
                if sources.len() == 1 {
                    targets = vec![target.to_owned()];
                }
                self.head = None;
                let next = Next {
                    targets,
                    from: next,
                    place: None,
                };
                return Ok((some(&here), Some(next)));
            }
        }
        Ok((some(&here), None))
    }

    fn range(&mut self, source: &Source, first: i64, last: i64) -> Result<Shown> {
        anyhow::ensure!(
            first <= source.last_line,
            "no record between {first} and {last} in {}; its last line is {}",
            source.path,
            source.last_line
        );
        let end = last.min(source.last_line);
        self.head = Some(Block::Session(Box::new(
            self.opened(source, Some((first, last)))?,
        )));
        let (_, shown, next) = if self.ask.raw {
            self.raw_lines(source, first, end)?
        } else {
            self.events(source, first, end)?
        };
        // Without its header nothing of the range is here.
        let here = (self.head.is_none())
            .then(|| format!("lines {first} to {shown} of {}", source.last_line));
        let next = next.or_else(|| self.head.take().map(|_| first));
        let next = next.map(|line| Next {
            targets: vec![source.lines(line, end)],
            ..Next::default()
        });
        Ok((here, next))
    }

    fn opened(&self, source: &Source, lines: Option<(i64, i64)>) -> Result<Opened> {
        let model = self
            .db
            .prepare_cached(
                "SELECT model FROM daily_counts WHERE transcript_id=? AND model IS NOT NULL ORDER BY day DESC,events DESC LIMIT 1",
            )?
            .query_row([source.id], |r| r.get(0))
            .optional()?;
        let head = Head::read(self.db, source.id)?;
        Ok(Opened {
            id_opens_more: head.reference != source.selector,
            head: Head {
                reference: source.selector.clone(),
                ..head
            },
            model,
            last_line: source.last_line,
            lines,
        })
    }

    /// The messages from a line on, with the calls between them counted: how
    /// many messages, the last line read, and the line the next page starts at.
    fn conversation(&mut self, source: &Source, from: i64) -> Result<(usize, i64, Option<i64>)> {
        let limit = if self.ask.full { usize::MAX } else { CUT_CHARS };
        let db = self.db;
        let mut stmt = db.prepare_cached(&events_sql("e.transcript_id=? AND e.line_no>=?"))?;
        let mut rows = stmt.query([source.id, from])?;
        let mut calls: Option<Calls> = None;
        let (mut unit, mut starts): (Vec<Block>, i64) = (Vec::new(), from);
        let (mut messages, mut in_unit, mut last) = (0, 0, from);
        loop {
            let row = rows.next()?;
            let event = row.map(event_row).transpose()?;
            let message = event.as_ref().filter(|e| self.speaks(e));
            if let Some(e) = event.as_ref()
                && message.is_none()
            {
                if self.ask.role.is_none() {
                    count_call(&mut calls, source, e);
                }
                continue;
            }
            // A message, or the end: what came before it is whole. Calls that
            // start in the record of the message before them stay with it, so
            // that every unit starts at a line of its own.
            if let Some(mut calls) = calls.take() {
                calls.calls.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
                calls.reference = source.lines(calls.first_line, calls.last_line);
                let line = calls.first_line;
                if !unit.is_empty() && line > last {
                    if !self.add(std::mem::take(&mut unit)) {
                        return Ok((messages, last_before(starts), Some(starts)));
                    }
                    messages += std::mem::take(&mut in_unit);
                }
                if unit.is_empty() {
                    starts = line;
                }
                last = calls.last_line;
                unit.push(Block::Calls(calls));
            }
            let line = message.map(|e| e.line_no);
            if !unit.is_empty() && line.is_none_or(|line| line > last) {
                if !self.add(std::mem::take(&mut unit)) {
                    return Ok((messages, last_before(starts), Some(starts)));
                }
                messages += std::mem::take(&mut in_unit);
            }
            let Some(e) = message else {
                break;
            };
            if unit.is_empty() {
                starts = e.line_no;
            }
            last = e.line_no;
            in_unit += 1;
            unit.push(Block::Event(Box::new(self.view(source, e, limit)?)));
        }
        self.add_head();
        Ok((messages, source.last_line, None))
    }

    /// Whether the conversation asked for shows this event.
    fn speaks(&self, e: &Row) -> bool {
        let role = &*e.what.role;
        match (e.what.kind.as_deref(), self.ask.role) {
            (Some("message"), Some(asked)) => role == name(asked) && !e.what.synthetic,
            (Some("message"), None) => matches!(role, "user" | "assistant") && !e.what.synthetic,
            (Some("communication"), None) => true,
            _ => false,
        }
    }

    /// Everything between two lines, each text cut: how many events, the last
    /// line shown, and the line the next page starts at.
    fn events(
        &mut self,
        source: &Source,
        first: i64,
        last: i64,
    ) -> Result<(usize, i64, Option<i64>)> {
        let limit = if self.ask.full { usize::MAX } else { CUT_CHARS };
        let db = self.db;
        let mut stmt = db.prepare_cached(&events_sql(
            "e.transcript_id=? AND e.line_no>=? AND e.line_no<=?",
        ))?;
        let mut rows = stmt.query([source.id, first, last])?;
        let mut unit: Vec<Event> = Vec::new();
        let (mut shown, mut line) = (0, first);
        loop {
            let event = rows.next()?.map(event_row).transpose()?;
            if !unit.is_empty() && event.as_ref().is_none_or(|e| e.line_no > line) {
                if self.ask.full {
                    self.restore(source, &mut unit)?;
                }
                let texts = unit.len();
                let events = unit.drain(..).map(|e| Block::Event(Box::new(e)));
                if !self.add(events.collect()) {
                    return Ok((shown, last_before(line), Some(line)));
                }
                shown += texts;
            }
            let Some(e) = event else {
                break;
            };
            line = e.line_no;
            unit.push(self.view(source, &e, limit)?);
        }
        self.add_head();
        Ok((shown, last, None))
    }

    /// The records between two lines as their log holds them.
    fn raw_lines(
        &mut self,
        source: &Source,
        first: i64,
        last: i64,
    ) -> Result<(usize, i64, Option<i64>)> {
        let mut shown = 0;
        let db = self.db;
        let mut stmt = db.prepare_cached(
            "SELECT line_no FROM records WHERE transcript_id=? AND line_no>=? AND line_no<=? ORDER BY line_no",
        )?;
        let mut rows = stmt.query([source.id, first, last])?;
        while let Some(row) = rows.next()? {
            let line = row.get(0)?;
            // A record that did not parse is passed over.
            let Some(raw) = self.raw(source, line, false)? else {
                continue;
            };
            if !self.add(vec![Block::Raw(Box::new(raw))]) {
                return Ok((shown, last_before(line), Some(line)));
            }
            shown += 1;
        }
        self.add_head();
        Ok((shown, last.min(source.last_line), None))
    }

    /// A record as its log holds it, or `None` for one that did not parse. One
    /// that the caller named must be read; another says why it cannot be.
    fn raw(&mut self, source: &Source, line: i64, named: bool) -> Result<Option<Raw>> {
        let (role, ts_ms) = self
            .db
            .prepare_cached(&format!(
                "SELECT coalesce(e.role,iif(q.id IS NULL,'unknown','assistant')),r.ts_ms FROM {RECORDS} WHERE r.transcript_id=? AND r.line_no=?"
            ))?
            .query_row([source.id, line], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let bytes = self.logs.bytes(source, line);
        self.reading.coverage.records += 1;
        self.reading.coverage.bytes += bytes.as_ref().map_or(0, |bytes| bytes.len() as u64);
        let body = match bytes.and_then(|bytes| display_range(&source.agent, &bytes)) {
            Ok(Some(record)) => Body::Record(record),
            Ok(None) => return Ok(None),
            Err(e) if named => return Err(e.context(format!("cannot show {}", source.at(line)))),
            Err(e) => {
                self.reading.coverage.unavailable(1, &e);
                Body::Unavailable(redact(&format!("{e:#}")))
            }
        };
        Ok(Some(Raw {
            line_no: line,
            ts: milliseconds(ts_ms),
            role,
            body,
            reference: source.at(line),
            cut: Vec::new(),
            whole: named,
        }))
    }

    /// An event of a view, cut to `limit` characters.
    fn view(&mut self, source: &Source, row: &Row, limit: usize) -> Result<Event> {
        let (text, truncated) = indexed(self.db, row.id)?;
        let text = readable(row, text);
        self.reading.coverage.records += 1;
        let characters = text.chars().count();
        // The day that the header above it gives, not that of an earlier target.
        let mut headers = self.head.iter().chain(self.reading.blocks.iter().rev());
        let day = headers.find_map(|block| match block {
            Block::Session(opened) => Some(opened.head.started_at.as_deref()),
            Block::Named(named) => Some(named.ts.as_deref()),
            _ => None,
        });
        let mut event = Event {
            line_no: row.line_no,
            ts: row.ts.clone(),
            what: row.what.clone(),
            characters: Some(characters),
            text: String::new(),
            truncated,
            call: None,
            results: Vec::new(),
            reference: source.at(row.line_no),
            cut: Vec::new(),
            uncut: None,
            whole: false,
            day: (day.flatten().and_then(|ts| ts.get(..10))).map(str::to_owned),
            ordinal: row.ordinal,
        };
        if characters > limit {
            event.uncut = Some(text);
            event.cut_to(limit);
        } else {
            event.text = text;
        }
        self.reading.coverage.bytes += event.text.len() as u64;
        Ok(event)
    }

    /// The record a reference names, whole, with `--around` records on each
    /// side. What does not fit goes on at a place in it.
    fn record(
        &mut self,
        target: &str,
        source: &Source,
        line: i64,
        place: Option<&Place>,
    ) -> Result<Shown> {
        let digest = held(self.db, source, line)?;
        let start = place.map_or(0, |place| place.line);
        if let Some(place) = place {
            anyhow::ensure!(
                place.digest == digest,
                "{0} changed since its last part was shown, so another part would not continue it; show {0} without --cursor",
                source.at(line)
            );
        }
        let next = |(line, ordinal, offset): (i64, i64, usize)| {
            Some(Next {
                targets: vec![target.to_owned()],
                place: Some(Place {
                    line,
                    ordinal,
                    offset,
                    digest: digest.clone(),
                }),
                ..Next::default()
            })
        };
        let (before, after) = around(self.db, source, line, self.ask)?;
        let parts = match place {
            Some(place) if place.line > line => Vec::new(),
            Some(place) if place.line == line => go_on(self.whole(source, line)?, place)?,
            _ => self.whole(source, line)?,
        };
        let named = Block::Named(Box::new(self.named(source, line)?));
        // A record that the rest of the page has no room for starts the next.
        if !self.reading.blocks.is_empty() && self.len(&parts) + self.room.len(&named) > self.left()
        {
            let again = Next {
                targets: vec![target.to_owned()],
                ..Next::default()
            };
            return Ok((None, Some(again)));
        }
        self.push(named);
        if start < line
            && let Some(before) = before
            && let (.., Some(rest)) = self.neighbors(source, before.max(start), line - 1)?
        {
            return Ok((Some("a part of what was asked".into()), next((rest, 0, 0))));
        }
        for mut block in parts {
            let left = self.left();
            if self.room.len(&block) <= left {
                self.push(block);
                continue;
            }
            // Where nothing more fits, the next page starts with this text.
            let mut at = place_of(&block);
            if shrink(&mut block, self.room, left) {
                at = end_of(&block);
                self.push(block);
            }
            return Ok((Some("a part of 1 record".into()), next((line, at.0, at.1))));
        }
        if let Some(after) = after
            && let (.., Some(rest)) = self.neighbors(source, start.max(line + 1), after)?
        {
            return Ok((Some("a part of what was asked".into()), next((rest, 0, 0))));
        }
        Ok((Some("1 record".into()), None))
    }

    fn neighbors(
        &mut self,
        source: &Source,
        first: i64,
        last: i64,
    ) -> Result<(usize, i64, Option<i64>)> {
        if self.ask.raw {
            self.raw_lines(source, first, last)
        } else {
            self.events(source, first, last)
        }
    }

    fn named(&self, source: &Source, line: i64) -> Result<Named> {
        let mut named = self
            .db
            .prepare_cached(
                &format!("SELECT s.session_kind,s.cwd,r.ts_ms,{ARCHIVED} FROM transcripts s JOIN records r ON r.transcript_id=s.id WHERE s.id=? AND r.line_no=?"),
            )?
            .query_row([source.id, line], |r| {
                Ok(Named {
                    agent: source.agent.clone(),
                    session_id: source.session_id.clone(),
                    session_kind: r.get(0)?,
                    path: source.path.clone(),
                    archived: r.get(3)?,
                    cwd: r.get::<_, Option<String>>(1)?.filter(|cwd| !cwd.is_empty()),
                    line_no: line,
                    ts: milliseconds(r.get(2)?),
                    reference: source.at(line),
                    asked: None,
                })
            })?;
        // Rule: docs/formats.md `asked_message`.
        let user = |bound: &str| {
            self.db
                .prepare_cached(&format!(
                    "SELECT id,line_no FROM event_rows WHERE transcript_id=? AND role='user' AND synthetic=0 AND line_no{bound}? ORDER BY line_no DESC LIMIT 1"
                ))?
                .query_row([source.id, line], |r| <(i64, i64)>::try_from(r))
                .optional()
        };
        if user("=")?.is_none()
            && let Some((id, at)) = user("<")?
        {
            named.asked = Some(Link {
                reference: source.at(at),
                text: start(&indexed(self.db, id)?.0, LINK_CHARS),
            });
        }
        Ok(named)
    }

    /// The texts of a record, each whole: messages and calls as indexed, and a
    /// tool's output, of which the index holds a prefix, from the log. A
    /// record without any is shown as its log holds it. Rule: docs/formats.md
    /// `record_reading`.
    fn whole(&mut self, source: &Source, line: i64) -> Result<Vec<Block>> {
        let rows: Vec<Row> = if self.ask.raw {
            Vec::new()
        } else {
            self.db
                .prepare_cached(&events_sql("e.transcript_id=? AND e.line_no=?"))?
                .query_map([source.id, line], event_row)?
                .collect::<rusqlite::Result<_>>()?
        };
        if rows.is_empty() {
            let raw = self.raw(source, line, true)?.with_context(|| {
                format!(
                    "cannot show {}: the record did not parse, so nothing of it is indexed",
                    source.at(line)
                )
            })?;
            return Ok(vec![Block::Raw(Box::new(raw))]);
        }
        let mut events = Vec::new();
        for row in rows {
            let mut event = self.view(source, &row, usize::MAX)?;
            event.whole = true;
            event.characters = None;
            (event.call, event.results) = self.linked(source, &row)?;
            events.push(event);
        }
        self.restore(source, &mut events)?;
        Ok((events.into_iter())
            .map(|event| Block::Event(Box::new(event)))
            .collect())
    }

    /// Puts the whole tool outputs of a record's log in place of the prefixes
    /// that the index holds. One that needs what the log says before its record
    /// stays a prefix, and the answer incomplete.
    fn restore(&mut self, source: &Source, events: &mut [Event]) -> Result<()> {
        let mut cut = (events.iter_mut())
            .filter(|e| e.truncated && e.what.kind.as_deref() != Some("message"))
            .peekable();
        let Some(first) = cut.peek() else {
            return Ok(());
        };
        let Some(mut outputs) = self.outputs(source, first.line_no)? else {
            return Ok(());
        };
        for event in cut {
            let Some(text) = (outputs.get_mut(event.ordinal as usize)).and_then(Option::take)
            else {
                self.reading.coverage.unavailable(1, &anyhow::anyhow!(
                    "only earlier records say that it holds an output, so the beginning of that is here; show its reference with --raw for all of it"
                ));
                continue;
            };
            let shown = &mut self.reading.coverage.bytes;
            *shown = *shown - event.text.len() as u64 + text.len() as u64;
            event.characters = event.characters.map(|_| text.chars().count());
            event.text = text;
            event.truncated = false;
        }
        Ok(())
    }

    /// The whole tool output of each event of a record, read by the adapter
    /// that indexed it. A log that cannot be read leaves the indexed prefixes,
    /// and the answer incomplete.
    fn outputs(&mut self, source: &Source, line: i64) -> Result<Option<Vec<Option<String>>>> {
        let adapter = adapters::named(&source.agent).context("unknown agent")?;
        let bytes = match self.logs.bytes(source, line) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.reading.coverage.unavailable(1, &e);
                return Ok(None);
            }
        };
        let mut transcript = Transcript::new(
            adapter,
            State {
                session_id: Label::new(&source.session_id),
                ..State::default()
            },
        );
        let (_, items) = transcript.parse(&(adapter.record)(&bytes)?);
        let outputs = items
            .into_iter()
            .filter_map(|item| match item {
                Item::Result { output, .. } | Item::Output { output, .. } => {
                    Some(Some(output_text(&output, usize::MAX).0.to_string()))
                }
                Item::Message { .. } | Item::Call { .. } | Item::Communication { .. } => Some(None),
                Item::Request { .. } | Item::RequestError { .. } | Item::Compaction { .. } => None,
            })
            .collect();
        Ok(Some(outputs))
    }

    /// The call that a result answers, or the results of a call in its own
    /// transcript.
    fn linked(&self, source: &Source, row: &Row) -> Result<(Option<Link>, Vec<String>)> {
        if let Some(call) = row.call_event_id {
            let call = self
                .db
                .prepare_cached(&events_sql("e.id=?"))?
                .query_row([call], event_row)
                .optional()?;
            let Some(call) = call else {
                return Ok((None, Vec::new()));
            };
            let text = start(&readable(&call, indexed(self.db, call.id)?.0), LINK_CHARS);
            let holder = Source::read(self.db, call.transcript)?;
            return Ok((
                Some(Link {
                    reference: holder.at(call.line_no),
                    text,
                }),
                Vec::new(),
            ));
        }
        let results = self
            .db
            .prepare_cached(
                // Without the `+`, SQLite would read the transcript in the order of its lines.
                "SELECT line_no FROM event_rows WHERE call_event_id=? AND +transcript_id=? ORDER BY line_no LIMIT 5",
            )?
            .query_map([row.id, source.id], |r| Ok(source.at(r.get(0)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((None, results))
    }
}

/// An event's columns, without its text.
struct Row {
    id: i64,
    transcript: i64,
    line_no: i64,
    ordinal: i64,
    ts: Option<String>,
    call_event_id: Option<i64>,
    what: What,
}

fn events_sql(condition: &str) -> String {
    format!(
        "SELECT e.id,e.transcript_id,e.line_no,e.ordinal,e.ts,e.call_event_id,{} FROM event_rows e WHERE {condition} ORDER BY e.line_no,e.ordinal",
        What::COLUMNS
    )
}

fn event_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        transcript: r.get(1)?,
        line_no: r.get(2)?,
        ordinal: r.get(3)?,
        ts: r.get(4)?,
        call_event_id: r.get(5)?,
        what: What::read(r, 6)?,
    })
}

/// The indexed text of an event, and whether it is only a prefix.
fn indexed(db: &Connection, event: i64) -> Result<(String, bool)> {
    Ok(db
        .prepare_cached("SELECT text,truncated FROM events_text_base WHERE event_id=?")?
        .query_row([event], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or_default())
}

/// A call's input with each argument on lines of its own instead of JSON, whose
/// escapes hide the lines of a script or an edit.
fn readable(row: &Row, text: String) -> String {
    if !matches!(
        row.what.kind.as_deref(),
        Some("tool_call" | "server_tool_call")
    ) {
        return text;
    }
    match serde_json::from_str(&text) {
        Ok(Json::String(source)) => source,
        Ok(Json::Object(fields)) => {
            let shown = fields.iter().map(|(key, value)| match value {
                Json::String(value) if value.contains('\n') => format!("{key}:\n{value}"),
                Json::String(value) => format!("{key}: {value}"),
                value => format!("{key}: {value}"),
            });
            shown.collect::<Vec<_>>().join("\n")
        }
        _ => text,
    }
}

/// Counts a call into the group that is open, which it opens; a result only
/// extends one.
fn count_call(calls: &mut Option<Calls>, source: &Source, e: &Row) {
    let call = matches!(
        e.what.kind.as_deref(),
        Some("tool_call" | "server_tool_call")
    );
    if !call {
        if let Some(calls) = calls
            && e.call_event_id.is_some()
        {
            calls.last_line = e.line_no;
        }
        return;
    }
    let group = calls.get_or_insert_with(|| Calls {
        first_line: e.line_no,
        last_line: e.line_no,
        reference: source.at(e.line_no),
        calls: Vec::new(),
        failed: 0,
    });
    group.last_line = e.line_no;
    group.failed += usize::from(e.what.ok == Some(false));
    let tool = e.what.tool.as_deref().unwrap_or("unnamed tool");
    match group.calls.iter_mut().find(|(name, _)| name == tool) {
        Some((_, n)) => *n += 1,
        None => group.calls.push((tool.to_owned(), 1)),
    }
}

/// The digest of the record at `line`, or the error for a number that no
/// record has, because an empty page would read as an empty record. Rule:
/// docs/formats.md `named_record`.
fn held(db: &Connection, source: &Source, line: i64) -> Result<String> {
    let digest = db
        .prepare_cached("SELECT hex(digest) FROM records WHERE transcript_id=? AND line_no=?")?
        .query_row([source.id, line], |r| r.get(0))
        .optional()?;
    if let Some(digest) = digest {
        return Ok(digest);
    }
    let lowest: Option<i64> = db.query_row(
        "SELECT min(line_no) FROM records WHERE transcript_id=?",
        [source.id],
        |r| r.get(0),
    )?;
    let lines = lowest.map_or("none".to_owned(), |lowest| {
        format!("{lowest} to {}", source.last_line)
    });
    anyhow::bail!(
        "no record {line} in {}; it holds {lines}; if its log has more, sessidx index takes them in",
        source.path
    )
}

/// The first and the last line that `--around` adds to a record. A view of
/// texts counts the records that have one.
fn around(
    db: &Connection,
    source: &Source,
    line: i64,
    ask: &Ask,
) -> Result<(Option<i64>, Option<i64>)> {
    if ask.around == 0 {
        return Ok((None, None));
    }
    let table = if ask.raw { "records" } else { "event_rows" };
    let farthest = |bound: &str, order: &str, pick: &str| -> Result<Option<i64>> {
        Ok(db
            .prepare_cached(&format!(
                "SELECT {pick}(line_no) FROM (SELECT DISTINCT line_no FROM {table} WHERE transcript_id=? AND line_no{bound}? ORDER BY line_no {order} LIMIT ?)"
            ))?
            .query_row(
                params![
                    source.id,
                    line,
                    i64::try_from(ask.around).unwrap_or(i64::MAX)
                ],
                |r| r.get(0),
            )?)
    };
    Ok((farthest("<", "DESC", "min")?, farthest(">", "ASC", "max")?))
}

/// The texts of a record from `place` on.
fn go_on(blocks: Vec<Block>, place: &Place) -> Result<Vec<Block>> {
    let mut rest: Vec<Block> = (blocks.into_iter())
        .filter(|block| place_of(block).0 >= place.ordinal)
        .collect();
    let offset = place.offset;
    let first = rest.first_mut().context(CURSOR_MISMATCH)?;
    if offset > 0 {
        let whole = match first {
            Block::Event(event) => event.text.clone(),
            Block::Raw(raw) => match &raw.body {
                Body::Record(record) => record.to_string(),
                _ => anyhow::bail!(CURSOR_MISMATCH),
            },
            _ => anyhow::bail!(CURSOR_MISMATCH),
        };
        anyhow::ensure!(
            offset < whole.len() && whole.is_char_boundary(offset),
            CURSOR_MISMATCH
        );
        let text = whole[offset..].to_owned();
        let cut = |field: &str| {
            vec![Cut {
                field: field.into(),
                bytes: whole.len(),
                offset,
                kept: text.len(),
            }]
        };
        match first {
            Block::Event(event) => {
                event.cut = cut("/text");
                event.text = text;
            }
            Block::Raw(raw) => {
                raw.cut = cut("/part");
                raw.body = Body::Part(text);
            }
            _ => {}
        }
    }
    Ok(rest)
}

/// Where a text of a record starts: its ordinal, and the offset it goes on at.
fn place_of(block: &Block) -> (i64, usize) {
    let offset = |cut: &[Cut]| cut.first().map_or(0, |cut| cut.offset);
    match block {
        Block::Event(event) => (event.ordinal, offset(&event.cut)),
        Block::Raw(raw) => (0, offset(&raw.cut)),
        _ => (0, 0),
    }
}

/// Where a text that was cut goes on.
fn end_of(block: &Block) -> (i64, usize) {
    let kept = match block {
        Block::Event(event) => event.cut.first(),
        Block::Raw(raw) => raw.cut.first(),
        _ => None,
    };
    let (ordinal, offset) = place_of(block);
    (ordinal, offset + kept.map_or(0, |cut| cut.kept))
}

fn last_before(line: i64) -> i64 {
    (line - 1).max(0)
}

fn some(here: &[String]) -> Option<String> {
    (!here.is_empty()).then(|| here.join(", then "))
}
