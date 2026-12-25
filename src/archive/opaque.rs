//! The values a pack leaves out of a transcript: reasoning that only its
//! vendor can read, and Pi's second copy of it. Rule: docs/formats.md
//! `archive_emptied`.
#[cfg(test)]
mod tests;

use crate::adapters::{Adapter, CLAUDE, CODEX, COPILOT, PI};
use serde_json::{Value, value::RawValue};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Cursor, Read},
};

/// What a manifest calls [`RULES`]. Sealed packs keep the name they were
/// written with, so other rules need another one.
pub const NAME: &str = "reasoning-2";

pub struct Rule {
    agent: &'static Adapter,
    /// The `type` of the record.
    record: &'static str,
    /// The keys down to the item, or to a list of items.
    path: &'static [&'static str],
    /// The `type` of the item, where it has one, and the key of its string to
    /// empty.
    item: Option<&'static str>,
    key: &'static str,
}

const fn rule(
    agent: &'static Adapter,
    record: &'static str,
    path: &'static [&'static str],
    item: Option<&'static str>,
    key: &'static str,
) -> Rule {
    Rule {
        agent,
        record,
        path,
        item,
        key,
    }
}

#[rustfmt::skip]
static RULES: [Rule; 10] = [
    rule(&CLAUDE, "assistant", &["message", "content"], Some("thinking"), "signature"),
    rule(&CLAUDE, "api-request-blob", &["message", "content"], Some("thinking"), "signature"),
    rule(&CODEX, "response_item", &["payload"], Some("reasoning"), "encrypted_content"),
    rule(&CODEX, "compacted", &["payload", "replacement_history"], Some("reasoning"), "encrypted_content"),
    rule(&CODEX, "compacted", &["payload", "guardian_history"], Some("reasoning"), "encrypted_content"),
    rule(&PI, "message", &["message", "content"], Some("thinking"), "thinkingSignature"),
    rule(&COPILOT, "assistant.message", &["data"], None, "reasoningOpaque"),
    rule(&COPILOT, "assistant.message", &["data"], None, "encryptedContent"),
    rule(&COPILOT, "assistant.message", &["data", "reasoningBlocks", "blocks"], Some("thinking"), "signature"),
    rule(&COPILOT, "assistant.message", &["data", "reasoningBlocks", "blocks"], Some("reasoning"), "encrypted_content"),
];

/// The rules for the transcripts of the agent with this name.
pub fn rules(agent: &str) -> Vec<&'static Rule> {
    RULES.iter().filter(|r| r.agent.name == agent).collect()
}

/// Passes `data` on with the values of `rules` emptied, and nothing else
/// changed.
pub struct Emptying<R> {
    data: R,
    rules: Vec<&'static Rule>,
    line: Cursor<Vec<u8>>,
    /// How many values were emptied.
    pub values: u64,
}

impl<R: BufRead> Emptying<R> {
    pub fn new(data: R, rules: Vec<&'static Rule>) -> Self {
        Self {
            data,
            rules,
            line: Cursor::default(),
            values: 0,
        }
    }

    pub fn into_inner(self) -> R {
        self.data
    }
}

impl<R: BufRead> Read for Emptying<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.rules.is_empty() {
            return self.data.read(buf);
        }
        if self.line.position() == self.line.get_ref().len() as u64 {
            self.line.set_position(0);
            let line = self.line.get_mut();
            line.clear();
            self.data.read_until(b'\n', line)?;
            self.values += empty(line, &self.rules);
        }
        self.line.read(buf)
    }
}

/// Empties the values in one line and returns how many there were.
fn empty(line: &mut Vec<u8>, rules: &[&Rule]) -> u64 {
    let mut found = Vec::new();
    if let Ok(text) = str::from_utf8(line)
        // Most lines hold no key, and parsing them takes much longer.
        && rules.iter().any(|rule| text.contains(rule.key))
        && let Ok(record) = serde_json::from_str::<Fields>(text)
    {
        for rule in rules.iter().filter(|r| is(&record, r.record)) {
            find(text, rule.path, rule, &mut found);
        }
    }
    let mut cuts: Vec<_> = (found.iter())
        .filter_map(|value| line.subslice_range(value.as_bytes()))
        .collect();
    // `RawValue` lets through strings that are not Unicode text, with which a
    // line does not parse for any other reader.
    if cuts.is_empty() || serde_json::from_slice::<Value>(line).is_err() {
        return 0;
    }
    cuts.sort_by_key(|cut| cut.start);
    let mut kept = Vec::with_capacity(line.len());
    let mut from = 0;
    for cut in &cuts {
        kept.extend_from_slice(&line[from..cut.start]);
        from = cut.end;
    }
    kept.extend_from_slice(&line[from..]);
    *line = kept;
    cuts.len() as u64
}

type Fields<'a> = BTreeMap<String, &'a RawValue>;

fn is(fields: &Fields, kind: &str) -> bool {
    let stated = fields.get("type").map(|raw| raw.get());
    stated.and_then(|raw| serde_json::from_str(raw).ok()) == Some(kind)
}

/// Adds what stands between the quotes of each value of `rule` below `json`.
fn find<'a>(json: &'a str, path: &[&str], rule: &Rule, found: &mut Vec<&'a str>) {
    if let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(json) {
        for item in items {
            find(item.get(), path, rule, found);
        }
        return;
    }
    let Ok(fields) = serde_json::from_str::<Fields>(json) else {
        return;
    };
    if let [key, below @ ..] = path {
        if let Some(value) = fields.get(*key) {
            find(value.get(), below, rule, found);
        }
    } else if rule.item.is_none_or(|item| is(&fields, item))
        && let Some(value) = fields.get(rule.key)
        && let Some(value) = value.get().strip_prefix('"')
        && let Some(value) = value.strip_suffix('"')
        && !value.is_empty()
    {
        found.push(value);
    }
}

/// How many values of `rules` are empty in `stored` and not in `original`, or
/// `None` when that is not the only difference. It shares only the rules with
/// [`Emptying`], whose work it proves: the bytes may differ by strings that
/// became empty, and the parsed records by the values of the rules.
pub fn prove(
    mut original: impl BufRead,
    mut stored: impl BufRead,
    rules: &[&Rule],
) -> io::Result<Option<u64>> {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    let mut values = Some(0);
    loop {
        before.clear();
        after.clear();
        // Read to its end in any case: the caller wants its digest.
        original.read_until(b'\n', &mut before)?;
        stored.read_until(b'\n', &mut after)?;
        if before.is_empty() && after.is_empty() {
            return Ok(values);
        }
        if before != after {
            values = values.and_then(|n| Some(n + emptied(&before, &after, rules)?));
        }
    }
}

fn emptied(before: &[u8], after: &[u8], rules: &[&Rule]) -> Option<u64> {
    let mut expected: Value = serde_json::from_slice(before).ok()?;
    let record = expected["type"].clone();
    let values = (rules.iter())
        .filter(|rule| record == rule.record)
        .map(|rule| blank(&mut expected, rule.path, rule))
        .sum();
    let same = only_strings_emptied(before, after)
        && serde_json::from_slice::<Value>(after).ok()? == expected;
    same.then_some(values)
}

fn blank(value: &mut Value, path: &[&str], rule: &Rule) -> u64 {
    if let Value::Array(items) = value {
        return items.iter_mut().map(|item| blank(item, path, rule)).sum();
    }
    if let [key, below @ ..] = path {
        return (value.get_mut(*key)).map_or(0, |value| blank(value, below, rule));
    }
    if rule.item.is_none_or(|item| value["type"] == item)
        && let Some(Value::String(text)) = value.get_mut(rule.key)
        && !text.is_empty()
    {
        text.clear();
        return 1;
    }
    0
}

fn only_strings_emptied(before: &[u8], after: &[u8]) -> bool {
    let mut rest = before.iter();
    let mut last = 0;
    for &byte in after {
        let mut next = rest.next();
        if next != Some(&byte) {
            if (last, byte) != (b'"', b'"') {
                return false;
            }
            // On to the quote that ends the string.
            while let Some(b) = next
                && *b != b'"'
            {
                if *b == b'\\' {
                    rest.next();
                }
                next = rest.next();
            }
        }
        last = byte;
    }
    rest.next().is_none()
}
