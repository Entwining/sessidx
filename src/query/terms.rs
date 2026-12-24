use crate::redaction::spaced_cjk;
use anyhow::Result;

/// How many alternatives groups that stand together may be written out to:
/// three groups of four are 64.
const WRITTEN_OUT: usize = 64;

/// What a lookup asks for: alternatives, of which a match holds every term of
/// one. A term is a word or a quoted phrase. Rule: docs/formats.md
/// `search_grammar`.
#[derive(Clone, Debug, PartialEq)]
pub struct Terms {
    /// Each written out, so that `A (B OR C)` is `A B` and `A C`.
    pub alternatives: Vec<Vec<String>>,
    /// How a query with `OR` was read.
    pub reading: Option<String>,
    /// What a query without parentheses can have meant instead.
    pub other: Option<OtherReading>,
}

/// `A b OR c` as `A (b OR c)`.
#[derive(Clone, Debug, PartialEq)]
pub struct OtherReading {
    pub shared: String,
    pub query: String,
}

/// What stands between two parentheses, or the whole query.
struct Group<'q> {
    /// The query from its parenthesis on.
    from: &'q str,
    alternatives: Vec<Vec<String>>,
    /// The alternatives that the words since the last `OR` stand for.
    current: Vec<Vec<String>>,
    /// The operands of each alternative as they are printed.
    read: Vec<Vec<String>>,
}

impl<'q> Group<'q> {
    fn new(from: &'q str) -> Self {
        Self {
            from,
            alternatives: Vec::new(),
            current: vec![Vec::new()],
            read: vec![Vec::new()],
        }
    }

    fn operands(&mut self) -> &mut Vec<String> {
        self.read.last_mut().expect("starts with one")
    }

    /// Punctuation alone is no token, which nothing could match.
    fn term(&mut self, term: &str) {
        if term.contains(char::is_alphanumeric) {
            for terms in &mut self.current {
                terms.push(term.to_owned());
            }
            self.operands().push(shown(term));
        }
    }

    fn or(&mut self) {
        let done = std::mem::replace(&mut self.current, vec![Vec::new()]);
        self.alternatives.extend(done);
        self.read.push(Vec::new());
    }

    /// Takes a group that was closed as one operand.
    fn group(&mut self, mut group: Self) -> Result<()> {
        group.alternatives.append(&mut group.current);
        anyhow::ensure!(
            self.current.len() * group.alternatives.len() <= WRITTEN_OUT,
            "written out, the parentheses are more than {WRITTEN_OUT} alternatives; give fewer in each, or search once for each part"
        );
        self.current = (self.current.iter())
            .flat_map(|one| (group.alternatives.iter()).map(|other| [&one[..], other].concat()))
            .collect();
        if group.read.len() > 1 {
            let read = format!("({})", group.reading());
            self.operands().push(read);
        } else {
            self.operands().append(&mut group.read[0]);
        }
        Ok(())
    }

    fn reading(&self) -> String {
        if let [operands] = &self.read[..] {
            return operands.join(" AND ");
        }
        let one = |operands: &Vec<String>| match &operands[..] {
            [operand] => operand.clone(),
            operands => format!("({})", operands.join(" AND ")),
        };
        let alternatives: Vec<String> = self.read.iter().map(one).collect();
        alternatives.join(" OR ")
    }

    /// Whether an `OR` has nothing on one side.
    fn lacks_a_side(&self) -> bool {
        self.read.len() > 1 && self.read.iter().any(Vec::is_empty)
    }

    /// The other reading of `A b OR c`, for this shape alone.
    fn other(&self) -> Option<OtherReading> {
        let (first, others) = self.read.split_first()?;
        let (last, shared) = first.split_last()?;
        if shared.is_empty()
            || !(1..WRITTEN_OUT).contains(&others.len())
            || others.iter().any(|terms| terms.len() != 1)
        {
            return None;
        }
        let any: Vec<&str> = std::iter::once(last)
            .chain(others.iter().flatten())
            .map(String::as_str)
            .collect();
        let shared = shared.join(" ");
        Some(OtherReading {
            query: format!("{shared} ({})", any.join(" OR ")),
            shared,
        })
    }
}

impl Terms {
    /// `A B OR C` is `(A AND B) OR C`, and `A (B OR C)` is `(A AND B) OR (A AND
    /// C)`. Without a bare `OR` nothing is grouped, and only spaces part words.
    pub fn parse(query: &str) -> Result<Self> {
        anyhow::ensure!(
            !query.trim().is_empty(),
            "the query is empty; give terms, or leave them out of search to list the newest sessions"
        );
        let mut whole = Group::new(query);
        let mut open: Vec<Group> = Vec::new();
        let (mut or, mut parentheses, mut lacks_a_side) = (false, false, false);
        let mut unpaired = None;
        let grouping = has_or(query);
        let mut rest = query.trim_start();
        while !rest.is_empty() {
            let after = if let Some((phrase, after)) = quoted(rest) {
                open.last_mut().unwrap_or(&mut whole).term(phrase);
                after
            } else if grouping && rest.starts_with('(') && !in_word(rest) {
                parentheses = true;
                open.push(Group::new(rest));
                &rest[1..]
            } else if rest.starts_with(')')
                && let Some(group) = open.pop()
            {
                lacks_a_side |= group.lacks_a_side();
                open.last_mut().unwrap_or(&mut whole).group(group)?;
                &rest[1..]
            } else {
                let (mut word, mut after) = word(rest);
                if let Some(at) = closing(word) {
                    // The parenthesis that closes a group ends the word before it.
                    if open.is_empty() {
                        unpaired = Some(word);
                    } else {
                        (word, after) = rest.split_at(at);
                    }
                }
                let group = open.last_mut().unwrap_or(&mut whole);
                match word {
                    "OR" => {
                        or = true;
                        group.or();
                    }
                    "AND" => {}
                    "NOT" => anyhow::bail!(
                        "NOT is not an operator, because what search does not read could hold the word; leave it out, or quote it as \"NOT\" to search for it"
                    ),
                    _ => group.term(word),
                }
                after
            };
            rest = after.trim_start();
        }
        while let Some(group) = open.pop() {
            unpaired = Some(group.from);
            open.last_mut().unwrap_or(&mut whole).group(group)?;
        }
        if or {
            if let Some(unpaired) = unpaired {
                anyhow::bail!(
                    "a parenthesis has no other half, at {unpaired}; write alternatives as `A (B OR C)`, and quote a word that holds one alone"
                );
            }
            anyhow::ensure!(
                !lacks_a_side && !whole.lacks_a_side(),
                "OR needs a term on both sides; quote it as \"OR\" to search for the word"
            );
        }
        let reading = or.then(|| whole.reading());
        let other = whole.other().filter(|_| !parentheses);
        whole.or();
        anyhow::ensure!(
            whole.alternatives.iter().any(|terms| !terms.is_empty()),
            "the query holds no letter or digit, and nothing else is indexed; sessidx grep matches punctuation"
        );
        Ok(Self {
            alternatives: whole.alternatives,
            reading,
            other,
        })
    }

    /// The FTS5 expression for texts that hold every term of an alternative.
    pub fn expression(&self) -> String {
        let alternatives: Vec<String> = (self.alternatives.iter())
            .map(|terms| terms.iter().map(|t| phrase(t)).collect::<Vec<_>>())
            .map(|phrases| phrases.join(" AND "))
            .collect();
        match &alternatives[..] {
            [one] => one.clone(),
            several => format!("({})", several.join(") OR (")),
        }
    }

    /// Every term once, in the order given.
    pub fn each(&self) -> Vec<&str> {
        self.holding(|_| true)
    }

    /// The terms for text that is lowercase too.
    pub fn lowercase(&self) -> Self {
        let lowercase = |terms: &Vec<String>| terms.iter().map(|t| t.to_lowercase()).collect();
        Self {
            alternatives: self.alternatives.iter().map(lowercase).collect(),
            ..self.clone()
        }
    }

    /// The terms by which a text matches that holds those `holds` says: those
    /// of each alternative that it holds whole. None when it does not match.
    pub fn holding(&self, holds: impl Fn(&str) -> bool) -> Vec<&str> {
        let mut held: Vec<&str> = Vec::new();
        for terms in &self.alternatives {
            if terms.iter().all(|term| holds(term)) {
                for term in terms {
                    if !held.contains(&term.as_str()) {
                        held.push(term);
                    }
                }
            }
        }
        held
    }

    /// Whether a session can hold an alternative without one text that does.
    pub fn across(&self) -> bool {
        self.alternatives.iter().any(|terms| terms.len() > 1)
    }
}

/// A term as a query spells it. One with a quotation mark cannot be quoted.
pub fn shown(term: &str) -> String {
    let operator = matches!(term, "OR" | "AND" | "NOT");
    let parts = |c: char| c.is_whitespace() || matches!(c, '(' | ')');
    if operator || (term.contains(parts) && !term.contains('"')) {
        format!("\"{term}\"")
    } else {
        term.to_owned()
    }
}

/// A term as a quoted FTS5 phrase.
pub(super) fn phrase(term: &str) -> String {
    format!("\"{}\"", spaced_cjk(term).replace('"', "\"\""))
}

/// The quoted phrase that `rest` starts with, and what follows it.
fn quoted(rest: &str) -> Option<(&str, &str)> {
    let (phrase, after) = rest.strip_prefix('"')?.split_once('"')?;
    (!phrase.is_empty()).then_some((phrase, after))
}

/// What `rest` starts with up to a space, and what follows it.
fn word(rest: &str) -> (&str, &str) {
    rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()))
}

/// Whether an `OR` stands between spaces, outside a quoted phrase.
fn has_or(query: &str) -> bool {
    let mut rest = query.trim_start();
    while !rest.is_empty() {
        let (token, after) = quoted(rest).map_or_else(|| word(rest), |(_, after)| ("", after));
        if token == "OR" {
            return true;
        }
        rest = after.trim_start();
    }
    false
}

/// Where a parenthesis closes that was opened before `text`.
fn closing(text: &str) -> Option<usize> {
    let mut open = 1;
    text.char_indices().find_map(|(at, c)| {
        match c {
            '(' => open += 1,
            ')' => open -= 1,
            _ => {}
        }
        (open == 0).then_some(at)
    })
}

/// Whether the parenthesis that `rest` starts with belongs to a word, as in
/// `(*Store).open`.
fn in_word(rest: &str) -> bool {
    let word = &word(rest).0[1..];
    closing(word).is_some_and(|at| {
        let after = &word[at + 1..];
        !after.is_empty() && !after.starts_with(['(', ')'])
    })
}

/// The FTS5 expression of a query, which `sql` offers as `fts_query`. Rule:
/// docs/formats.md `sql_fts_query`.
pub fn fts_query(query: &str) -> Result<String> {
    Ok(Terms::parse(query)?.expression())
}
