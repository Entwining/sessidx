//! How a command states its result: the status around the data, in text or as
//! JSON records. Rule: docs/formats.md `page_status`.

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sessidx::{
    output::{Format, Invocation, Print, Room, Status, error_line, one_line},
    query::Coverage,
    redaction::redact,
    store::Refresh,
};
use std::io::{self, Write};

/// The page of a command that prints text, or JSON Lines with `--json`.
pub struct Page<'a> {
    pub format: Format,
    pub command: &'a Invocation,
    pub refresh: Option<&'a Refresh>,
}

/// What a page says of itself.
#[derive(Default)]
pub struct Summary {
    /// What is here, out of what exists.
    pub here: String,
    /// The way to the rest.
    pub more: Option<More>,
    /// What the answer may lack, beside what the refresh left out.
    pub incomplete: Vec<String>,
    /// Lines of text under the first status line.
    pub notes: Vec<String>,
    /// Lines of text after the data, for what to run next.
    pub hints: Vec<String>,
    /// Fields of both JSON status records, over those that every page has.
    pub fields: Value,
    /// Fields of the last one only.
    pub end: Value,
}

/// How a caller gets what a page leaves out.
pub enum More {
    /// The command that prints it.
    Command(String),
    /// What to change, where no command alone shows it.
    Advice(&'static str),
}

/// What the lines around the data need beside the command that they repeat:
/// counts, labels and a cursor.
const AROUND: usize = 700;

impl Page<'_> {
    /// What the page has left for its data.
    pub fn room(&self) -> Room {
        self.room_beside(0)
    }

    /// What it has left beside notes of so many bytes.
    pub fn room_beside(&self, notes: usize) -> Room {
        let command = self.command.to_string().len();
        let reserved = match self.format {
            Format::Text => {
                let causes = self.causes().concat().len();
                // The way on and the recovery can each be a command.
                2 * (AROUND + 2 * command + causes) + self.notes().concat().len()
            }
            Format::Json => 2 * AROUND + command + json!(self.refresh).to_string().len(),
        };
        Room::new(self.format, reserved + notes)
    }

    /// What the refresh left out of the answer, with what to do.
    fn causes(&self) -> Vec<String> {
        let Some(refresh) = self.refresh else {
            return Vec::new();
        };
        let mut causes = Vec::new();
        if refresh.writer_busy {
            causes.push(
                "another sessidx is writing the index, so the newest records may be missing; run this again when it is done".into(),
            );
        }
        if refresh.continuation.is_some() {
            let index = self.command.clone().operands(Vec::new());
            let index = index.verb("index", &[]);
            causes.push(format!(
                "the index is behind the logs, so the newest records may be missing; run {index}, then this again"
            ));
        }
        let sources = refresh
            .sources
            .iter()
            .filter(|s| refresh.withholds(s) && refresh.told.as_ref() != Some(&s.path));
        causes.extend(sources.map(|s| format!("{}: {}", s.source, s.reason)));
        causes
    }

    /// What is wrong with a source that the answer does not depend on.
    fn notes(&self) -> Vec<String> {
        let refresh = self.refresh.iter();
        refresh
            .flat_map(|r| r.sources.iter().filter(|s| !r.withholds(s)))
            .map(|s| format!("note: {}: {}", s.source, one_line(&s.reason)))
            .collect()
    }

    /// Writes the page.
    pub fn print(
        &self,
        items: &[impl Print],
        coverage: &Coverage,
        mut summary: Summary,
    ) -> Result<()> {
        summary.incomplete.extend(self.causes());
        if let Some(reason) = &coverage.unavailable_reason {
            summary.incomplete.push(format!(
                "{} could not be read whole from the log, the first because: {}",
                sessidx::output::counted(coverage.unavailable_ranges, "record", "records"),
                self.command.same_index(reason)
            ));
        }
        match self.format {
            Format::Text => self.text(items, summary),
            Format::Json => self.json(items, coverage, summary),
        }
    }

    fn text(&self, items: &[impl Print], summary: Summary) -> Result<()> {
        let status = Status {
            verb: verb(self.command),
            here: summary.here,
            more: summary.more.map(|more| match more {
                More::Command(command) => command,
                More::Advice(advice) => advice.into(),
            }),
            incomplete: summary.incomplete,
        };
        let mut out = format!("{status}\n");
        for note in self.notes().iter().chain(&summary.notes) {
            out += &format!("{note}\n");
        }
        out.push('\n');
        for item in items {
            item.text(&mut out);
        }
        for hint in &summary.hints {
            out += &format!("{hint}\n");
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
        out += &format!("{status}\n");
        io::stdout().lock().write_all(out.as_bytes())?;
        Ok(())
    }

    /// A page starts with `begin` and finishes with `end`, which carries all
    /// of it.
    fn json(&self, items: &[impl Print], coverage: &Coverage, summary: Summary) -> Result<()> {
        let mut status = status(self.refresh, coverage);
        status["returned"] = json!(items.len());
        status["more"] = json!(summary.more.is_some());
        merge(&mut status, &summary.fields)?;
        emit("begin", status.clone())?;
        let mut out = String::new();
        for item in items {
            out += &self.format.render(item);
        }
        io::stdout().lock().write_all(out.as_bytes())?;
        status["next"] = Value::Null;
        status["next_command"] = Value::Null;
        match summary.more {
            Some(More::Command(command)) => status["next_command"] = json!(command),
            Some(More::Advice(advice)) => status["advice"] = json!(advice),
            None => {}
        }
        if !summary.incomplete.is_empty() {
            status["incomplete"] = json!(summary.incomplete);
        }
        status["unavailable_ranges"] = json!(coverage.unavailable_ranges);
        if let Some(refresh) = self.refresh {
            status["refresh"] = json!(refresh);
        }
        merge(&mut status, &summary.end)?;
        emit("end", status)
    }
}

/// The name of a command, which a status line starts with.
fn verb(command: &Invocation) -> &'static str {
    ["search", "grep", "show", "memory"]
        .into_iter()
        .find(|verb| *verb == command.verb)
        .unwrap_or("answer")
}

/// `end.searched`.
pub fn searched(unit: &str, records: usize, bytes: u64, returned: usize) -> Value {
    json!({"unit": unit, "records": records, "bytes": bytes, "returned": returned})
}

/// The fields that say how far an answer can be trusted. `stale` is null for a
/// command that runs no refresh.
pub fn status(refresh: Option<&Refresh>, coverage: &Coverage) -> Value {
    json!({
        "complete": !coverage.incomplete && refresh.is_none_or(|r| !r.incomplete()),
        "stale": refresh.map(|r| r.stale),
    })
}

/// Writes the rows of `sql` or `count`, each a bare object, between two
/// records that `sessidx` names, and returns the exit code. Rule:
/// docs/formats.md `bare_rows`.
pub fn rows(rows: &[Value], refresh: &Refresh, coverage: &Coverage) -> Result<i32> {
    let mut record = json!({"sessidx": "begin", "rows": rows.len()});
    merge(&mut record, &status(Some(refresh), coverage))?;
    let mut out = format!("{record}\n");
    for row in rows {
        out += &format!("{row}\n");
    }
    record["sessidx"] = json!("end");
    let refresh: Map<String, Value> = match serde_json::to_value(refresh)? {
        Value::Object(fields) => (fields.into_iter())
            .filter(|(_, value)| !is_default(value))
            .collect(),
        _ => Map::new(),
    };
    if !refresh.is_empty() {
        record["refresh"] = Value::Object(refresh);
    }
    if !coverage.not_recorded.is_empty() {
        record["not_recorded"] = json!(coverage.not_recorded);
    }
    out += &format!("{record}\n");
    io::stdout().lock().write_all(out.as_bytes())?;
    Ok(i32::from(rows.is_empty()))
}

fn is_default(value: &Value) -> bool {
    matches!(value, Value::Null | Value::Bool(false)) || value.as_u64() == Some(0)
}

pub fn emit(kind: &str, value: Value) -> Result<()> {
    let mut value = value;
    value
        .as_object_mut()
        .context("output record must be an object")?
        .insert("type".into(), json!(kind));
    writeln!(io::stdout().lock(), "{value}")?;
    Ok(())
}

/// Adds the fields of `extra`, if it is an object, to the object `record`.
pub fn merge(record: &mut Value, extra: &impl Serialize) -> Result<()> {
    if let (Some(record), Value::Object(extra)) =
        (record.as_object_mut(), serde_json::to_value(extra)?)
    {
        record.extend(extra);
    }
    Ok(())
}

/// Writes the error of a command in the form of its results. Rule:
/// docs/formats.md `error_output`.
pub fn fail(command: &Invocation, json: bool, message: &str) -> io::Result<()> {
    let known = |verbs: &[&str]| verbs.contains(&&*command.verb);
    let error = redact(message);
    let mut record = json!({"complete": false, "stale": null, "error": error});
    let line = if known(&["sql", "count"]) {
        record["sessidx"] = json!("end");
        record.to_string()
    } else if json || known(&["index", "doctor", "archive", "skill"]) {
        record["type"] = json!("end");
        record["next"] = Value::Null;
        record["searched"] = json!({"unit": null, "records": 0, "bytes": 0, "returned": 0});
        record.to_string()
    } else {
        let verb = known(&["search", "grep", "show", "memory"]).then_some(&*command.verb);
        error_line(verb, message)
    };
    writeln!(io::stdout().lock(), "{line}")
}
