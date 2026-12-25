//! What the reading commands print: text for a model to read, or JSON Lines for
//! a loop, both rendered from one result. Rule: docs/formats.md `text_output`.

use crate::redaction::redact;
use serde::Serialize;
use serde_json::Value;

/// A page in printed bytes, with its status lines. Rule: docs/formats.md
/// `display_page`.
pub const PAGE_BYTES: usize = 24 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

/// One part of a result, in both formats.
pub trait Print: Serialize {
    /// Its `type` in JSON.
    fn kind(&self) -> &'static str;
    /// Appends its lines. Those that hold stored text are indented.
    fn text(&self, out: &mut String);
}

impl Format {
    pub fn render(self, item: &impl Print) -> String {
        match self {
            Self::Text => {
                let mut out = String::new();
                item.text(&mut out);
                out
            }
            Self::Json => {
                let mut record = serde_json::to_value(item).expect("output records serialize");
                if let Value::Object(fields) = &mut record {
                    fields.insert("type".into(), item.kind().into());
                }
                record.to_string() + "\n"
            }
        }
    }
}

/// What a page has left for its data, in the format it is printed in.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub format: Format,
    pub bytes: usize,
}

impl Room {
    /// The page without `reserved` bytes for what stands around the data. A
    /// command line of kilobytes, repeated in the status, still leaves a
    /// quarter.
    pub fn new(format: Format, reserved: usize) -> Self {
        Self {
            format,
            bytes: PAGE_BYTES.saturating_sub(reserved).max(PAGE_BYTES / 4),
        }
    }

    pub fn len(self, item: &impl Print) -> usize {
        self.format.render(item).len()
    }
}

/// The line that a text output starts and ends with. Rule: docs/formats.md
/// `page_status`.
#[derive(Debug, Default)]
pub struct Status {
    pub verb: &'static str,
    /// What is here, out of what exists.
    pub here: String,
    /// The way to what the caller can still get.
    pub more: Option<String>,
    /// Why the answer may lack something, each with what to do.
    pub incomplete: Vec<String>,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sessidx {}: {}", self.verb, unbroken(&self.here))?;
        if !self.incomplete.is_empty() {
            let causes = unbroken(&self.incomplete.join(" | "));
            write!(f, " · INCOMPLETE: {causes}")?;
        }
        match &self.more {
            // Last, because a command with a cursor is long.
            Some(more) => write!(f, " · more: {}", unbroken(more)),
            None if self.incomplete.is_empty() => f.write_str(" · complete"),
            None => Ok(()),
        }
    }
}

/// The text of an error, in which redaction has passed all that Sessidx did not
/// write itself.
#[derive(Debug)]
pub struct ErrorText(String);

impl ErrorText {
    pub fn new(text: &str) -> Self {
        Self(redact(text))
    }

    /// Adds Sessidx's own words, of which redaction would withhold a name that
    /// looks like a credential, such as `cache_write_5m_tokens`.
    pub fn and(self, own: &str) -> Self {
        Self(self.0 + own)
    }
}

impl std::fmt::Display for ErrorText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ErrorText {}

/// The one line of a command that failed.
pub fn error_line(verb: Option<&str>, error: &ErrorText) -> String {
    let verb = verb.map(|v| format!(" {v}")).unwrap_or_default();
    format!("sessidx{verb}: ERROR: {}", one_line(&error.0))
}

/// `text` without control characters other than newline and tab, which could
/// move the cursor of a terminal or hide what is printed.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// `text` with a space for each line break, so that a command in it still runs.
fn unbroken(text: &str) -> String {
    clean(&text.replace(['\n', '\t'], " "))
}

/// `text` on one line, with its words one space apart.
pub fn one_line(text: &str) -> String {
    let words: Vec<String> = text.split_whitespace().map(clean).collect();
    words.join(" ")
}

/// At most `limit` characters of `text`, and whether that is all of it.
pub fn first_chars(text: &str, limit: usize) -> (&str, bool) {
    match text.char_indices().nth(limit) {
        Some((end, _)) => (&text[..end], false),
        None => (text, true),
    }
}

/// The last `limit` characters of `text`, and whether that is all of it.
pub fn last_chars(text: &str, limit: usize) -> (&str, bool) {
    match text.char_indices().rev().nth(limit) {
        Some((before, c)) => (&text[before + c.len_utf8()..], false),
        None => (text, true),
    }
}

/// Appends stored text, each line behind `indent`.
pub fn push_block(out: &mut String, indent: &str, text: &str) {
    for line in clean(text).trim_end().lines() {
        if !line.is_empty() {
            out.push_str(indent);
            out.push_str(line);
        }
        out.push('\n');
    }
}

/// A stored time to the minute, without its day when that is `day`.
pub fn time(ts: &str, day: Option<&str>) -> String {
    match (ts.get(..10), ts.get(11..16)) {
        (Some(date), Some(clock)) if day == Some(date) => format!("{clock}Z"),
        (Some(date), Some(clock)) => format!("{date} {clock}Z"),
        _ => one_line(ts),
    }
}

/// When a session started and had its last record.
pub fn span(first: Option<&str>, last: Option<&str>) -> String {
    match (first, last) {
        (Some(first), Some(last)) => {
            format!("{} to {}", time(first, None), time(last, first.get(..10)))
        }
        (Some(only), None) | (None, Some(only)) => time(only, None),
        (None, None) => "no time recorded".into(),
    }
}

/// A directory with the home directory written as `~`, as a shell reads it.
pub fn directory(path: &str) -> String {
    let home = std::env::home_dir();
    let below = home
        .as_deref()
        .and_then(|home| std::path::Path::new(path).strip_prefix(home).ok());
    one_line(&match below {
        Some(below) if below.as_os_str().is_empty() => "~".to_owned(),
        Some(below) => format!("~/{}", below.display()),
        None => path.to_owned(),
    })
}

/// A number with its thousands apart.
pub fn number(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `n` of a thing, in its singular or plural.
pub fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { many })
}

/// The command line as it was given, from which a status names the command
/// that goes on or asks for more. Its words are the caller's, not a log's, so
/// they are printed as they were given. Rule: docs/formats.md `next_command`.
#[derive(Clone, Debug, Default)]
pub struct Invocation {
    pub verb: String,
    pub operands: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

/// The options that say which index a command reads and what of.
const INDEX: [&str; 3] = ["--db", "--root", "--archive"];

/// The options without a value.
const SWITCHES: [&str; 3] = ["--json", "--full", "--raw"];

impl Invocation {
    /// Reads arguments that the command-line parser accepted.
    pub fn new(args: impl IntoIterator<Item = String>) -> Self {
        let mut args = args.into_iter();
        let mut words = Vec::new();
        let mut options = Vec::new();
        while let Some(arg) = args.next() {
            if arg == "--" {
                words.extend(args.by_ref());
            } else if !arg.starts_with("--") {
                words.push(arg);
            } else if let Some((name, value)) = arg.split_once('=') {
                options.push((name.to_owned(), Some(value.to_owned())));
            } else {
                let value = if SWITCHES.contains(&&*arg) {
                    None
                } else {
                    args.next()
                };
                options.push((arg, value));
            }
        }
        let mut words = words.into_iter();
        Self {
            verb: words.next().unwrap_or_default(),
            operands: words.collect(),
            options,
        }
    }

    pub fn without(mut self, name: &str) -> Self {
        self.options.retain(|(option, _)| option != name);
        self
    }

    pub fn with(self, name: &str, value: impl ToString) -> Self {
        let mut changed = self.without(name);
        changed
            .options
            .push((name.to_owned(), Some(value.to_string())));
        changed
    }

    pub fn operands(mut self, operands: Vec<String>) -> Self {
        self.operands = operands;
        self
    }

    /// `text`, which can say to run `sessidx index`, with the options that make
    /// that maintain the index this command reads. Their values stay out: an
    /// error is redacted, which can take a path for a credential. Rule:
    /// docs/formats.md `next_command`.
    pub fn same_index(&self, text: &str) -> String {
        let given = |name: &&str| self.options.iter().any(|(option, _)| option == name);
        let given: Vec<&str> = INDEX.into_iter().filter(given).collect();
        if given.is_empty() || !text.contains("sessidx index") {
            return text.to_owned();
        }
        format!(
            "{text}; give `sessidx index` the same {} as this command",
            given.join(", ")
        )
    }

    /// Another command over the same index, which takes `kept` of the options.
    pub fn verb(mut self, verb: &str, kept: &[&str]) -> Self {
        verb.clone_into(&mut self.verb);
        self.options
            .retain(|(option, _)| kept.contains(&&**option) || INDEX.contains(&&**option));
        self
    }
}

impl std::fmt::Display for Invocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let operands: String = (self.operands.iter())
            .map(|word| format!(" {}", quoted(word)))
            .collect();
        let options: String = (self.options.iter())
            .map(|(name, value)| match value {
                Some(value) => format!(" {name} {}", quoted(value)),
                None => format!(" {name}"),
            })
            .collect();
        write!(f, "sessidx {}", self.verb)?;
        // After `--` every word is an operand.
        if self.operands.iter().any(|word| word.starts_with('-')) {
            write!(f, "{options} --{operands}")
        } else {
            write!(f, "{operands}{options}")
        }
    }
}

/// A word as a shell reads it back, on one line: bash and zsh read escapes in
/// `$'…'`.
pub fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "_@%+=:,./-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else if word.contains(char::is_control) {
        let escaped: String = (word.chars())
            .map(|c| match c {
                '\\' | '\'' => format!("\\{c}"),
                c if c.is_control() => (c.to_string().bytes())
                    .map(|byte| format!("\\x{byte:02x}"))
                    .collect(),
                c => c.to_string(),
            })
            .collect();
        format!("$'{escaped}'")
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}
