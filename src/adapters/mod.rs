mod agy;
mod claude;
mod codex;
mod copilot;
mod opencode;
mod pi;
pub(crate) mod typed;

use crate::{
    model::State,
    normalize::{stored_time, string, timestamp},
    shell::Site,
};
use clap::builder::{OsStringValueParser, TypedValueParser};
use jiff::Timestamp;
use serde::{Serialize, Serializer, de::DeserializeOwned};
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs::Metadata,
    io,
    path::{Path, PathBuf},
};

pub use crate::model::Item;
pub use agy::AGY;
pub use claude::{CLAUDE, WORDING as CLAUDE_WORDING};
pub use codex::CODEX;
pub(crate) use codex::{reject, rejection};
pub use copilot::COPILOT;
pub use opencode::OPENCODE;
pub use pi::{PI, WORDING as PI_WORDING};

/// Every agent Sessidx reads, in the order that help, errors and default
/// roots list them. An agent that writes logs is one file beside this one,
/// its `mod` line and its line here; `check.yml` passes those two lines over,
/// as they change no other agent's rows.
#[rustfmt::skip]
pub const ADAPTERS: &[&Adapter] = &[
    &claude::CLAUDE,
    &codex::CODEX,
    &pi::PI,
    &agy::AGY,
    &copilot::COPILOT,
    &opencode::OPENCODE,
];

/// What the core knows about one agent.
#[derive(Debug)]
pub struct Adapter {
    /// What `--agent`, `--root` and the `agent` column call it.
    pub name: &'static str,
    /// What its maker calls it, for `doctor` and errors.
    pub product: &'static str,
    /// How far its reader is trusted: `full` or `lookup`, a word `doctor`
    /// prints and nothing reads.
    pub level: &'static str,
    /// Raised when this agent's file reads a record differently, so that only
    /// its transcripts are read again. Rule: docs/formats.md
    /// `parser_version`.
    pub version: i64,
    /// The default session directories, below the home directory.
    pub roots: &'static [&'static str],
    /// The ID of a log's session before any record states one.
    pub session: fn(&Path) -> Option<&OsStr>,
    /// How its sessions are found below a root.
    pub find: Find,
    /// How a line becomes a JSON value.
    pub record: fn(&[u8]) -> serde_json::Result<Value>,
    /// A reader of one transcript, with the memory an earlier one saved.
    pub reader: fn(Value) -> serde_json::Result<Box<dyn Reader>>,
    /// The tools that run a command, and where their input states it.
    pub shells: &'static [(&'static str, CommandField)],
    /// What a link to one of its sessions starts with.
    pub links: &'static [&'static str],
    /// The public relations and `relation.column`s it never fills; a final `*`
    /// stands for the rest of a name. Rule: docs/formats.md `not_recorded`.
    pub not_recorded: &'static [&'static str],
    /// Where the directories of sessions are stated when their logs state none.
    pub directories: Option<&'static Directories>,
}

/// A database below a root that states the directory of each session.
#[derive(Debug)]
pub struct Directories {
    pub file: &'static str,
    pub tables: crate::clone::Tables,
    /// Yields each session's ID and the text that states its directory.
    pub statement: &'static str,
    pub directory: fn(&str) -> Option<String>,
}

/// How the sessions of an agent are found below a root.
#[derive(Debug)]
pub enum Find {
    /// Every log below the root but those named here.
    Walk {
        not_session: fn(&Path) -> bool,
    },
    /// The sessions the agent itself lists. An error leaves the root unchecked.
    List(fn(&Path) -> io::Result<Listing>),
    Database(&'static Database),
}

/// One database below a root. The statements list sessions (ID, revision,
/// header) and one session's records (number, text) from a given number on.
#[derive(Debug)]
pub struct Database {
    pub file: &'static str,
    /// The first table identifies the current generation of the store.
    pub tables: crate::clone::Tables,
    pub sessions: &'static str,
    pub records: &'static str,
    pub older: (&'static str, &'static str),
}

/// What a [`Find::List`] saw of one root.
#[derive(Debug, Default)]
pub struct Listing {
    pub logs: Vec<(PathBuf, Metadata)>,
    /// What all of the newest sessions lack, when that says the agent's program
    /// writes a form its adapter does not know.
    pub sign: Option<&'static str>,
}

/// The input field that states a shell tool's command.
#[derive(Debug)]
pub enum CommandField {
    /// One command line.
    Line(&'static str),
    /// The words of one command.
    Words(&'static str),
}

impl Adapter {
    /// The command line a call of `tool` runs, when it is a shell tool.
    pub fn command(&self, tool: &str, args: &Value) -> Option<String> {
        match self.shell(tool)? {
            CommandField::Line(field) => string(args, field),
            CommandField::Words(field) => args.get(field).and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| format!("'{}'", s.replace('\'', "'\\''")))
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
        }
    }

    /// The command sites of a call: those of the command line a shell tool's
    /// input states, one unparsed site for a shell tool that ran here and
    /// states none, and otherwise what its adapter `read`.
    pub fn sites(
        &self,
        tool: &str,
        input: &Value,
        read: Option<Vec<Site>>,
        server: bool,
    ) -> Vec<Site> {
        if let Some(command) = self.command(tool, input) {
            crate::shell::sites(&command)
        } else if !server && self.shell(tool).is_some() {
            vec![Site::opaque()]
        } else {
            read.unwrap_or_default()
        }
    }

    fn shell(&self, tool: &str) -> Option<&CommandField> {
        self.shells
            .iter()
            .find(|(name, _)| *name == tool)
            .map(|(_, field)| field)
    }
}

impl PartialEq for Adapter {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Serialize for Adapter {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name)
    }
}

pub fn named(name: &str) -> Option<&'static Adapter> {
    ADAPTERS.iter().copied().find(|a| a.name == name)
}

/// The names of the agents, as help and errors list them.
pub fn names() -> String {
    ADAPTERS
        .iter()
        .map(|a| a.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// `--agent` takes a name in the table. A value that is not UTF-8 is refused
/// with the same names. Rule: docs/formats.md `agent_name`.
pub fn agent() -> impl TypedValueParser<Value = &'static Adapter> {
    OsStringValueParser::new().try_map(|given| {
        let name = given.to_string_lossy();
        named(&name).ok_or_else(|| format!("Sessidx does not read {name}. It reads {}.", names()))
    })
}

/// What one adapter remembers between the records of a transcript, and how it
/// reads the next one.
pub trait Records: Default + Serialize + DeserializeOwned + 'static {
    fn parse(&mut self, v: &Value, state: &mut State) -> Vec<Item>;
}

/// [`Records`] as the core holds it, without knowing its shape.
pub trait Reader {
    fn read(&mut self, v: &Value, state: &mut State) -> Vec<Item>;
    fn save(&self) -> serde_json::Result<Value>;
}

impl<R: Records> Reader for R {
    fn read(&mut self, v: &Value, state: &mut State) -> Vec<Item> {
        self.parse(v, state)
    }

    fn save(&self) -> serde_json::Result<Value> {
        serde_json::to_value(self)
    }
}

fn reader<R: Records>(saved: Value) -> serde_json::Result<Box<dyn Reader>> {
    Ok(Box::new(if saved.is_null() {
        R::default()
    } else {
        R::deserialize(saved)?
    }))
}

/// One transcript being read: what every agent has established of it, and
/// what its adapter remembers.
pub struct Transcript {
    pub adapter: &'static Adapter,
    pub state: State,
    memory: Box<dyn Reader>,
}

impl Transcript {
    pub fn new(adapter: &'static Adapter, state: State) -> Self {
        Self {
            adapter,
            state,
            memory: (adapter.reader)(Value::Null).expect("a new reader restores nothing"),
        }
    }

    /// Continues from what [`Self::save`] wrote.
    pub fn resume(adapter: &'static Adapter, saved: &str) -> serde_json::Result<Self> {
        let (state, memory): (State, Value) = serde_json::from_str(saved)?;
        Ok(Self {
            adapter,
            state,
            memory: (adapter.reader)(memory)?,
        })
    }

    pub fn save(&self) -> serde_json::Result<String> {
        serde_json::to_string(&(&self.state, self.memory.save()?))
    }

    /// The time of the next record, and what it says.
    pub fn parse(&mut self, v: &Value) -> (Option<Timestamp>, Vec<Item>) {
        let time = timestamp(v);
        if let Some(time) = time {
            let state = &mut self.state;
            state.first_ts.get_or_insert_with(|| stored_time(time));
            let (min, max) = state.times.unwrap_or((time, time));
            state.times = Some((min.min(time), max.max(time)));
        }
        (time, self.memory.read(v, &mut self.state))
    }
}
