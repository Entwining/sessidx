//! A line of the log of commands a person typed in an interactive shell.
//! Rule: docs/formats.md `typed_commands`.

use crate::redaction::Label;

pub const VERSION: i64 = 1;

pub struct TypedCommand {
    pub day: String,
    pub command: Option<Label>,
    pub subcommand: Option<Label>,
    pub exit_code: Option<i64>,
    pub dir: Option<Label>,
}

/// Fields after the fifth are passed over, so the format can gain columns at
/// its end.
pub fn parse(line: &[u8]) -> Option<TypedCommand> {
    let line = std::str::from_utf8(line.strip_suffix(b"\n")?).ok()?;
    let mut fields = line.split('\t');
    let day: jiff::civil::Date = fields.next()?.parse().ok()?;
    let command = fields.next()?;
    let subcommand = fields.next()?;
    let exit_code = match fields.next()? {
        "" => None,
        status => Some(status.parse().ok()?),
    };
    let dir = fields.next()?;
    let word = |w: &str| Label::word(w).filter(|w| !w.is_empty());
    Some(TypedCommand {
        day: day.to_string(),
        command: word(command),
        subcommand: word(subcommand),
        exit_code,
        dir: word(dir),
    })
}
