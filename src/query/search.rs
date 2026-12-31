use super::{
    Filters, IN_FLIGHT_LOOKUP,
    page::{COLUMN_COUNT, Cut, Hit, columns, hit},
    session::{self, Head, SAME_SESSION},
    terms::{Terms, phrase},
    with_deadline,
};
use crate::{
    normalize::stored_time,
    output::{Format, Print, Room, last_chars, one_line, push_block},
    redaction::spaced_cjk,
    store::{COMPACT, compaction_due},
};
use anyhow::{Context, Result};
use regex::Regex;
use rusqlite::{Connection, params, params_from_iter, types::Value};
use serde::{Serialize, Serializer};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    sync::LazyLock,
    time::{Duration, Instant},
};

static TOKENIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"tokenize='[^']*'").expect("static regex is valid"));

/// The most bytes of a search hit's text, or of a grep hit's record text,
/// that a page shows around its matches: larger shows more context and fits
/// fewer sessions or hits on a page. Rules: docs/formats.md `search_excerpt`
/// and `grep_excerpt`.
pub const EXCERPT_BYTES: usize = 512;

/// The most bytes of a hit's text that one FTS5 `highlight` call reads. Its
/// time grows with the square of a text's matches, about 3 s for 100,000, so a
/// longer text is read in pieces: larger lets a text with more matches exceed
/// the deadline, smaller highlights more rows.
const PIECE_BYTES: usize = 8 * EXCERPT_BYTES;

/// How much of a user's message is shown from its end.
const ENDING_CHARS: usize = 80;

/// How many excerpts a session can have on a page.
const EXCERPTS: usize = 3;

/// Only these ranks can show multiple excerpts in text.
/// See `search_short_ranks` in docs/formats.md.
const FULL_RANKS: usize = 4;
const SHORT_EXCERPT_BYTES: usize = 160;
const SHORT_ABOUT_BYTES: usize = 80;

/// The highlight markers around a match. A text that holds one shows its
/// prefix instead, since its matches cannot be told from it.
const OPEN: char = '\u{1}';
const CLOSE: char = '\u{2}';

/// A session that a search or a listing found.
#[derive(Debug)]
pub struct Session {
    pub head: Head,
    /// Its place among those found, from 1.
    pub rank: usize,
    pub of: usize,
    /// Its texts that match, or with `across` those of any term.
    pub matched_hits: usize,
    /// No text holds all terms; each hit names the ones it was chosen for.
    pub across: bool,
    pub hits: Vec<Hit>,
    /// Records to open in other transcripts. A record can hold just one term.
    pub other_refs: Vec<String>,
    pub transcript_id: i64,
    pub short: bool,
}

/// Its hits stand without the agent, session ID, path, and line that the
/// session or their `ref` give, which would take a page's room from their text,
/// and `cut` lists those that were shortened.
impl Serialize for Session {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Listed<'a> {
            ts: &'a Option<String>,
            #[serde(flatten)]
            what: &'a super::page::What,
            model: &'a Option<String>,
            text: &'a str,
            truncated: bool,
            #[serde(skip_serializing_if = "<[String]>::is_empty")]
            has: &'a [String],
            #[serde(skip_serializing_if = "Option::is_none")]
            ending: &'a Option<String>,
            #[serde(rename = "ref")]
            reference: &'a str,
        }
        #[derive(Serialize)]
        struct Ranked<'a> {
            #[serde(flatten)]
            head: &'a Head,
            rank: usize,
            matched_hits: usize,
            across: bool,
            hits: Vec<Listed<'a>>,
            #[serde(skip_serializing_if = "<[String]>::is_empty")]
            other_refs: &'a [String],
            #[serde(skip_serializing_if = "Vec::is_empty")]
            cut: Vec<Cut>,
        }
        fn listed(hit: &Hit) -> Listed<'_> {
            Listed {
                ts: &hit.ts,
                what: &hit.what,
                model: &hit.model,
                text: &hit.text,
                truncated: hit.truncated,
                has: &hit.has,
                ending: &hit.ending,
                reference: &hit.reference,
            }
        }
        Ranked {
            head: &self.head,
            rank: self.rank,
            matched_hits: self.matched_hits,
            across: self.across,
            hits: self.hits.iter().map(listed).collect(),
            other_refs: &self.other_refs,
            cut: (self.hits.iter().enumerate())
                .flat_map(|(j, hit)| hit.cut.iter().map(move |cut| (j, cut)))
                .map(|(j, cut)| Cut {
                    field: format!("/hits/{j}{}", cut.field),
                    ..cut.clone()
                })
                .collect(),
        }
        .serialize(serializer)
    }
}

impl Print for Session {
    fn kind(&self) -> &'static str {
        "session"
    }

    fn text(&self, out: &mut String) {
        *out += &format!("{}/{} {}", self.rank, self.of, self.head.line());
        if !self.short {
            if self.across {
                *out += " · no message holds every term";
                let shown: usize = self.hits.iter().map(|hit| hit.has.len()).sum();
                if shown < self.matched_hits {
                    *out += &format!(", {shown} of {} terms shown", self.matched_hits);
                }
            } else if self.matched_hits > self.hits.len() {
                let best = if self.head.transcripts.is_some() {
                    ""
                } else {
                    "the best "
                };
                *out += &format!(
                    " · {best}{} of {} matches",
                    self.hits.len(),
                    self.matched_hits
                );
            }
        }
        out.push('\n');
        if let Some(about) = &self.head.about {
            let end = if self.short {
                SHORT_ABOUT_BYTES
            } else {
                about.len()
            };
            let shown = &about[..about.floor_char_boundary(end)];
            let mark = if shown == about { "" } else { "…" };
            *out += &format!("  about: {shown}{mark}\n");
        }
        if self.hits.is_empty()
            || self.head.transcripts.is_some() && self.head.reference == self.head.session_id
        {
            *out += &format!("  session {}\n", self.head.reference);
        }
        let day = self.head.started_at.as_deref().and_then(|ts| ts.get(..10));
        for hit in &self.hits {
            *out += &format!("  {}\n", hit.heading(day));
            push_block(out, "    ", &hit.marked());
            if let Some(ending) = &hit.ending {
                *out += &format!("  ends: {ending}\n");
            }
        }
        for reference in &self.other_refs {
            *out += &format!("  other transcript: {reference}\n");
        }
        out.push('\n');
    }
}

pub struct SearchPage {
    pub sessions: Vec<Session>,
    pub ranked: Ranked,
    /// Why a search found nothing.
    pub nothing: Option<Nothing>,
}

/// How many sessions a search matched, and what returned fewer. Rule:
/// docs/formats.md `search_matched_sessions`.
#[derive(Debug, Serialize)]
pub struct Ranked {
    /// Sessions the terms and filters match, returned or not.
    pub matched_sessions: usize,
    /// Those of them where no text holds all terms of an alternative; null
    /// when they were not looked for. Rule: docs/formats.md `search_across`.
    pub matched_across: Option<usize>,
    /// An empty result says nothing about the rest of a tool output.
    pub tool_output_prefix_bytes: usize,
    /// How a query with `OR` was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_as: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<EndedBy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// `--limit` sessions were returned, and a higher one returns more.
    Limit,
    /// The 24 KiB page filled first; a higher `--limit` returns the same.
    PageSize,
    /// The time ran out while sessions that hold the terms only across texts
    /// were looked for.
    Deadline,
}

/// What a search that returned no session can say about why.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Nothing {
    /// What the filters hid; absent without filters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filtered_out: Option<FilteredOut>,
    /// The terms that no indexed text holds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_terms: Vec<String>,
    /// The terms that are the ID of a session, whose own texts need not hold it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub session_ids: Vec<String>,
}

/// What the filters of a search that returned no session hid. Rule:
/// docs/formats.md `search_filtered_out`.
#[derive(Debug, PartialEq, Serialize)]
pub struct FilteredOut {
    /// Sessions the terms match with no filter.
    pub sessions: usize,
    /// For each filter option given, the sessions the terms match with only
    /// that option removed.
    pub without: BTreeMap<&'static str, usize>,
}

/// A session before its page is known.
struct Found {
    key: i64,
    matched: usize,
    across: bool,
    hits: Vec<Hit>,
    /// An alternative matched outside the transcripts already shown.
    other_ref: Option<String>,
}

/// Ranks the sessions that hold the terms and returns the first `limit` of
/// them that fit a page: first those where one text holds every term of an
/// alternative, then, when these are fewer than `limit`, those that hold them
/// across texts. The query stops at `budget`.
pub fn search(
    db: &mut Connection,
    terms: &Terms,
    filters: &Filters,
    limit: usize,
    room: Room,
    budget: Duration,
) -> Result<SearchPage> {
    let start = Instant::now();
    let deadline = start + budget;
    let Some((mut found, in_one)) =
        with_deadline(db, deadline, |db| in_one_text(db, terms, filters, limit))?
    else {
        return Err(out_of_time(db, budget)?);
    };
    let mut matched_across = (!terms.across()).then_some(0);
    let mut ended_by = None;
    if in_one < limit && terms.across() {
        // What is left after this is enough to read a page of texts.
        let stop = start + budget * 3 / 4;
        let left = limit - in_one;
        match with_deadline(db, stop, |db| {
            across_texts(db, terms, filters, &mut found, left)
        })? {
            Some((sessions, total)) => {
                found.extend(sessions);
                matched_across = Some(total);
            }
            None => ended_by = Some(EndedBy::Deadline),
        }
    }
    let matched_sessions = in_one + matched_across.unwrap_or(0);
    let read = found.len();
    let Some((sessions, full)) = with_deadline(db, deadline, |db| {
        page(db, terms, found, matched_sessions, limit, room, deadline)
    })?
    else {
        return Err(out_of_time(db, budget)?);
    };
    ended_by = ended_by.or(if full {
        Some(EndedBy::PageSize)
    } else if read > limit || in_one == limit && terms.across() {
        Some(EndedBy::Limit)
    } else {
        None
    });
    // Out of time, the empty page still answers, without the hints.
    let nothing = if sessions.is_empty() {
        with_deadline(db, deadline, |db| nothing(db, terms, filters))?
    } else {
        None
    };
    Ok(SearchPage {
        sessions,
        ranked: Ranked {
            matched_sessions,
            matched_across,
            tool_output_prefix_bytes: crate::normalize::OUTPUT_PREFIX_BYTES,
            read_as: terms.reading.clone(),
            ended_by,
        },
        nothing,
    })
}

/// Filters apply after each match is read, so they do not shorten the search;
/// fewer matches, a warm page cache, or a compacted index do. Rule:
/// docs/formats.md `search_deadline`.
fn out_of_time(db: &Connection, budget: Duration) -> Result<anyhow::Error> {
    let recovery = if compaction_due(db)? {
        format!("{COMPACT}, then search again")
    } else {
        "search again, since a first read that is not cached is slower; if it exceeds the limit again, add distinctive terms".to_owned()
    };
    Ok(anyhow::anyhow!(
        "search exceeded {} seconds; {recovery}",
        budget.as_secs()
    ))
}

/// The best `limit` sessions, and one more, of those where one text holds all
/// terms of an alternative, and how many there are.
fn in_one_text(
    db: &Connection,
    terms: &Terms,
    filters: &Filters,
    limit: usize,
) -> Result<(Vec<Found>, usize)> {
    let (clause, mut args) = filters.sql(db)?;
    args.push(Value::Text(terms.expression()));
    args.push(Value::Integer(limit as i64 + 1));
    // Materialize scores before grouping because bm25 requires the original FTS cursor.
    // Look up siblings once per matching transcript.
    // Rules: docs/formats.md `search_hit_lookup` and `session_search`.
    let sql = format!(
        "WITH matches AS MATERIALIZED (
          SELECT e.transcript_id,e.id,e.ts,bm25(fts) AS score
          FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id
          JOIN fts ON fts.rowid=e.id WHERE {clause} AND fts MATCH ?
            AND NOT {IN_FLIGHT_LOOKUP}
        ), parts AS MATERIALIZED (
          SELECT p.*,{} AS session FROM (
            SELECT transcript_id,min(score) AS score,max(ts) AS ts,count(*) AS n
            FROM matches GROUP BY transcript_id
          ) p CROSS JOIN transcripts s ON s.id=p.transcript_id
        ), all_heads AS MATERIALIZED (
          SELECT session,min(score) AS score,max(ts) AS ts,sum(n) AS n
          FROM parts GROUP BY session
        ), heads AS MATERIALIZED (
          SELECT * FROM all_heads ORDER BY score,ts DESC,session LIMIT ?
        ), ranked AS (
          SELECT m.id,m.score,m.ts,p.session,row_number() OVER (
            PARTITION BY m.transcript_id ORDER BY m.score,m.ts DESC,m.id DESC
          ) AS n FROM matches m JOIN parts p USING(transcript_id) JOIN heads h USING(session)
        )
        SELECT {},h.n,(SELECT count(*) FROM all_heads),h.session
        FROM ranked r CROSS JOIN event_rows e ON e.id=r.id CROSS JOIN transcripts s ON s.id=e.transcript_id
        JOIN heads h ON h.session=r.session
        WHERE r.n<={EXCERPTS} ORDER BY h.score,h.ts DESC,h.session,r.n>1,r.score,r.ts DESC,r.id DESC",
        session::key(),
        columns()
    );
    let mut stmt = db.prepare(&sql)?;
    let mut total = 0;
    let mut sessions: Vec<Found> = Vec::new();
    let mut rows = stmt.query(params_from_iter(args))?;
    while let Some(r) = rows.next()? {
        total = r.get(COLUMN_COUNT + 1)?;
        let key = r.get(COLUMN_COUNT + 2)?;
        match sessions.last_mut() {
            Some(s) if s.key == key => {
                if s.hits.len() < EXCERPTS {
                    s.hits.push(hit(r)?);
                }
            }
            _ => sessions.push(Found {
                key,
                matched: r.get(COLUMN_COUNT)?,
                across: false,
                hits: vec![hit(r)?],
                other_ref: None,
            }),
        }
    }
    Ok((sessions, total))
}

/// The best text of a term in one session.
struct Best {
    score: f64,
    ts: Option<String>,
    event: i64,
}

struct Candidate<'t> {
    order: usize,
    key: i64,
    score: f64,
    ts: Option<String>,
    /// Each term with its best event, rarest term first.
    texts: Vec<(&'t str, i64)>,
}

impl Candidate<'_> {
    fn read(self, stmt: &mut rusqlite::Statement<'_>) -> Result<Found> {
        let matched = self.texts.len();
        let mut hits: Vec<Hit> = Vec::new();
        // One text can be the best of several terms.
        for (term, event) in self.texts {
            if let Some(hit) = hits.iter_mut().find(|hit| hit.event_id == event) {
                hit.has.push(term.to_owned());
            } else if hits.len() < EXCERPTS {
                let mut hit = stmt.query_row([event], hit)?;
                hit.has.push(term.to_owned());
                hits.push(hit);
            }
        }
        Ok(Found {
            key: self.key,
            matched,
            across: true,
            hits,
            other_ref: None,
        })
    }
}

/// The best `limit` sessions, and one more, that hold the terms of an
/// alternative only across their texts, and how many there are: by the sum of
/// the best score of each term, then the newest. A session in `in_one` can
/// gain a reference but no second rank. Rule: docs/formats.md `search_across`.
fn across_texts(
    db: &Connection,
    terms: &Terms,
    filters: &Filters,
    in_one: &mut [Found],
    limit: usize,
) -> Result<(Vec<Found>, usize)> {
    let (clause, args) = filters.sql(db)?;
    let covered = in_one
        .iter()
        .flat_map(|s| s.hits.iter().map(|h| h.position.0))
        .collect();
    let mut candidates: HashMap<i64, Candidate<'_>> = HashMap::new();
    // One chain suffices because alternatives with a common prefix are adjacent.
    let mut ordered = rarest_first(db, terms)?;
    ordered.retain(|(alternative, _)| alternative.len() > 1);
    ordered.sort_unstable();
    let mut held: Vec<(&str, HashMap<i64, Best>)> = Vec::new();
    for (alternative, order) in ordered {
        let shared = held
            .iter()
            .zip(&alternative)
            .take_while(|((term, _), next)| term == *next)
            .count();
        held.truncate(shared);
        for term in alternative.into_iter().skip(shared) {
            let within = held.last().map(|(_, best)| best);
            if within.is_some_and(HashMap::is_empty) {
                break;
            }
            let best = best_texts(db, term, &clause, &args, within, &covered)?;
            held.push((term, best));
        }
        let (_, all) = held.last().expect("a multi-term alternative");
        for &key in all.keys() {
            let mut score = 0.0;
            let mut latest = None;
            let mut texts = Vec::with_capacity(held.len());
            for (term, matches) in &held {
                let best = &matches[&key];
                score += best.score;
                latest = latest.max(best.ts.as_ref());
                texts.push((*term, best.event));
            }
            if candidates
                .get(&key)
                .is_none_or(|other| (score, order) < (other.score, other.order))
            {
                candidates.insert(
                    key,
                    Candidate {
                        order,
                        key,
                        score,
                        ts: latest.cloned(),
                        texts,
                    },
                );
            }
        }
    }
    let mut stmt = db.prepare(&format!(
        "SELECT {} FROM event_rows e CROSS JOIN transcripts s ON s.id=e.transcript_id WHERE e.id=?",
        columns()
    ))?;
    let mut other = Vec::new();
    for session in in_one {
        if let Some(candidate) = candidates.remove(&session.key) {
            let event = candidate.texts[0].1;
            other.push((session, stmt.query_row([event], hit)?.reference));
        }
    }
    let total = candidates.len();
    let mut ranked: Vec<_> = candidates.into_values().collect();
    ranked.sort_by(|a, b| {
        (a.score.total_cmp(&b.score))
            .then_with(|| b.ts.cmp(&a.ts))
            .then_with(|| a.key.cmp(&b.key))
    });
    ranked.truncate(limit + 1);
    let found = ranked
        .into_iter()
        .map(|candidate| candidate.read(&mut stmt))
        .collect::<Result<_>>()?;
    // A timeout discards this pass, including references to other parts.
    for (session, reference) in other {
        session.other_ref = Some(reference);
    }
    Ok((found, total))
}

/// The rarest term bounds the work on the rest. Original order breaks ties
/// when alternatives are visited out of order.
fn rarest_first<'t>(db: &Connection, terms: &'t Terms) -> Result<Vec<(Vec<&'t str>, usize)>> {
    let mut count = db.prepare_cached("SELECT count(*) FROM fts WHERE fts MATCH ?")?;
    let mut counts = HashMap::<&str, usize>::new();
    let mut ordered = Vec::new();
    for (order, terms) in terms.alternatives.iter().enumerate() {
        let mut sorted: Vec<_> = terms.iter().map(String::as_str).collect();
        if sorted.len() > 1 {
            for &term in &sorted {
                if let std::collections::hash_map::Entry::Vacant(slot) = counts.entry(term) {
                    slot.insert(count.query_row([phrase(term)], |r| r.get(0))?);
                }
            }
            sorted.sort_by_key(|term| counts[term]);
        }
        ordered.push((sorted, order));
    }
    Ok(ordered)
}

/// The best text of a term in each session, or in each of those `within`. A
/// text of another session is passed over before it is scored.
fn best_texts(
    db: &Connection,
    term: &str,
    clause: &str,
    args: &[Value],
    within: Option<&HashMap<i64, Best>>,
    covered: &HashSet<i64>,
) -> Result<HashMap<i64, Best>> {
    let (restricted, transcripts) = selected(within.map(HashMap::keys))?;
    let mut stmt = db.prepare(&format!(
        "SELECT {},e.id,e.ts,bm25(fts),e.transcript_id
         FROM fts CROSS JOIN event_rows e ON e.id=fts.rowid CROSS JOIN transcripts s ON s.id=e.transcript_id
         WHERE fts MATCH ? AND {restricted} AND {clause} AND NOT {IN_FLIGHT_LOOKUP}",
        session::key()
    ))?;
    let bound = std::iter::once(Value::Text(phrase(term)))
        .chain(transcripts)
        .chain(args.iter().cloned());
    let mut rows = stmt.query(params_from_iter(bound))?;
    let mut found: HashMap<i64, Best> = HashMap::new();
    while let Some(row) = rows.next()? {
        if covered.contains(&row.get::<_, i64>(4)?) {
            continue;
        }
        let key = row.get(0)?;
        let text = Best {
            event: row.get(1)?,
            ts: row.get(2)?,
            score: row.get(3)?,
        };
        match found.get(&key) {
            Some(best) if (best.score, &text.ts) <= (text.score, &best.ts) => {}
            _ => {
                found.insert(key, text);
            }
        }
    }
    Ok(found)
}

/// Keep every transcript of the sessions that held the rarer terms. The
/// caller still applies the filters to each event.
fn selected<'a>(
    sessions: Option<impl Iterator<Item = &'a i64>>,
) -> Result<(String, Option<Value>)> {
    Ok(match sessions {
        Some(ids) => (
            format!("e.transcript_id IN (SELECT n.id FROM json_each(?) j
                CROSS JOIN transcripts s ON s.id=j.value CROSS JOIN transcripts n ON {SAME_SESSION})"),
            Some(Value::Text(serde_json::to_string(
                &ids.collect::<Vec<_>>(),
            )?)),
        ),
        None => ("1=1".into(), None),
    })
}

/// Why no session was found: which terms no text holds, and what the filters
/// hid.
fn nothing(db: &Connection, terms: &Terms, filters: &Filters) -> Result<Nothing> {
    // The call that runs this search holds its terms too.
    let mut held = db.prepare(&format!(
        "SELECT EXISTS(SELECT 1 FROM fts CROSS JOIN event_rows e ON e.id=fts.rowid WHERE fts MATCH ? AND NOT {IN_FLIGHT_LOOKUP})"
    ))?;
    let mut named = db.prepare("SELECT EXISTS(SELECT 1 FROM transcripts WHERE session_id=?)")?;
    let (mut unknown_terms, mut session_ids) = (Vec::new(), Vec::new());
    for term in terms.each() {
        if named.query_row([term], |r| r.get(0))? {
            session_ids.push(term.to_owned());
        }
        if !held.query_row([phrase(term)], |r| r.get(0))? {
            unknown_terms.push(term.to_owned());
        }
    }
    Ok(Nothing {
        filtered_out: filtered_out(db, terms, filters)?,
        unknown_terms,
        session_ids,
    })
}

/// Counts the sessions the terms match without `filters`, and without each
/// one of them; `None` when no filter was given.
fn filtered_out(db: &Connection, terms: &Terms, filters: &Filters) -> Result<Option<FilteredOut>> {
    let conditions = filters.conditions(db)?;
    if conditions.is_empty() {
        return Ok(None);
    }
    // A bit per filter that a text fails.
    let failed = conditions
        .iter()
        .enumerate()
        .map(|(i, c)| format!("(({}) IS NOT TRUE)*{}", c.sql, 1 << i))
        .collect::<Vec<_>>()
        .join("+");
    let args: Vec<Value> = conditions.iter().flat_map(|c| c.args.clone()).collect();
    // For each session, the filters whose removal alone lets it match, as
    // bits; every session here matches without all of them.
    let mut sessions: HashMap<i64, usize> = HashMap::new();
    for (alternative, _) in rarest_first(db, terms)? {
        let mut held: Option<HashMap<i64, usize>> = None;
        for term in alternative {
            if held.as_ref().is_some_and(HashMap::is_empty) {
                break;
            }
            let (restricted, transcripts) = selected(held.as_ref().map(HashMap::keys))?;
            let mut stmt = db.prepare(&format!(
                "SELECT {},p.failed FROM (
                   SELECT DISTINCT e.transcript_id,{failed} AS failed
                   FROM fts CROSS JOIN event_rows e ON e.id=fts.rowid CROSS JOIN transcripts s ON s.id=e.transcript_id
                   WHERE fts MATCH ? AND {restricted} AND NOT {IN_FLIGHT_LOOKUP}
                 ) p CROSS JOIN transcripts s ON s.id=p.transcript_id",
                session::key()
            ))?;
            let bound = (args.iter().cloned())
                .chain([Value::Text(phrase(term))])
                .chain(transcripts);
            let mut rows = stmt.query(params_from_iter(bound))?;
            let mut lets: HashMap<i64, usize> = HashMap::new();
            while let Some(row) = rows.next()? {
                let failed: usize = row.get(1)?;
                *lets.entry(row.get(0)?).or_default() |= match failed {
                    0 => usize::MAX,
                    one if one.is_power_of_two() => one,
                    _ => 0,
                };
            }
            if let Some(held) = &held {
                lets.retain(|key, bits| {
                    held.get(key).is_some_and(|before| {
                        *bits &= before;
                        true
                    })
                });
            }
            held = Some(lets);
        }
        for (key, bits) in held.into_iter().flatten() {
            *sessions.entry(key).or_default() |= bits;
        }
    }
    let without = |i: usize| {
        sessions
            .values()
            .filter(|bits| *bits & (1 << i) != 0)
            .count()
    };
    Ok(Some(FilteredOut {
        sessions: sessions.len(),
        without: (conditions.iter().enumerate())
            .map(|(i, c)| (c.option, without(i)))
            .collect(),
    }))
}

/// The newest `limit` sessions that pass the filters, by their last record.
#[derive(Debug)]
pub struct Listing {
    pub sessions: Vec<Session>,
    /// Sessions that pass the filters, returned or not.
    pub matched_sessions: usize,
    /// Subagents' sessions that pass them too and were left out, as nothing
    /// asked for them.
    pub subagents_left_out: usize,
    pub ended_by: Option<EndedBy>,
}

/// Lists sessions instead of ranking them. Rule: docs/formats.md
/// `session_listing`.
pub fn newest(
    db: &mut Connection,
    filters: &Filters,
    limit: usize,
    room: Room,
    budget: Duration,
) -> Result<Listing> {
    let deadline = Instant::now() + budget;
    with_deadline(db, deadline, |db| {
        let (sessions, mut args) = filters.session_sql(db)?;
        let mut conditions = vec![sessions];
        // The first and the last record say whether any passes one bound.
        if let Some(since) = filters.since() {
            conditions.push("s.max_ts>=?".into());
            args.push(Value::Text(since));
        }
        if let Some(until) = filters.until() {
            conditions.push("s.min_ts<?".into());
            args.push(Value::Text(until));
        }
        if filters.role.is_some() {
            let (events, event_args) = filters.event_sql();
            conditions.push(format!(
                "EXISTS(SELECT 1 FROM event_rows e WHERE e.transcript_id=s.id AND {events})"
            ));
            args.extend(event_args);
        } else if let (Some(since), Some(until)) = (filters.since, filters.until) {
            // One that began before both and ended after both can pause between.
            conditions.push("(s.min_ts>=? OR s.max_ts<? OR EXISTS(SELECT 1 FROM records r WHERE r.transcript_id=s.id AND r.ts_ms>=? AND r.ts_ms<?))".into());
            args.extend([since, until].map(|t| Value::Text(stored_time(t))));
            args.extend([since, until].map(|t| Value::Integer(t.as_millisecond())));
        }
        // One that goes on after `--until` is as new as that time.
        let newest = "min(coalesce(s.max_ts,''),coalesce(?,'~'))";
        args.push(filters.until().map_or(Value::Null, Value::Text));
        let mut stmt = db.prepare(&format!(
            "SELECT s.id,s.session_kind='subagent',{} FROM transcripts s WHERE {} ORDER BY {newest} DESC,s.id DESC",
            session::key(),
            conditions.join(" AND ")
        ))?;
        let mut rows = stmt.query(params_from_iter(args))?;
        let asked = filters.session_kind.is_some() || filters.session.is_some();
        let (mut seen, mut subagents) = (HashSet::new(), HashSet::new());
        let mut listed = Vec::new();
        while let Some(row) = rows.next()? {
            let key: i64 = row.get(2)?;
            if !asked && row.get(1)? {
                subagents.insert(key);
            } else if seen.insert(key) && listed.len() < limit {
                listed.push(row.get::<_, i64>(0)?);
            }
        }
        let matched_sessions = seen.len();
        let mut sessions = Vec::new();
        let mut used = 0;
        for (i, transcript) in listed.into_iter().enumerate() {
            let session = Session {
                head: Head::with_topic(db, transcript)?,
                rank: i + 1,
                of: matched_sessions,
                matched_hits: 0,
                across: false,
                hits: Vec::new(),
                other_refs: Vec::new(),
                transcript_id: transcript,
                short: false,
            };
            used += room.len(&session);
            if used > room.bytes && !sessions.is_empty() {
                break;
            }
            sessions.push(session);
        }
        let ended_by = if sessions.len() == matched_sessions {
            None
        } else if sessions.len() < limit {
            Some(EndedBy::PageSize)
        } else {
            Some(EndedBy::Limit)
        };
        Ok(Listing {
            sessions,
            matched_sessions,
            subagents_left_out: subagents.difference(&seen).count(),
            ended_by,
        })
    })?
    .with_context(|| {
        format!(
            "the listing exceeded {} seconds; run it again, or narrow --since",
            budget.as_secs()
        )
    })
}

/// Reads the sessions in rank order through the first that does not fit, each
/// with its best text, and then more of their texts in the same order until one
/// does not fit, so that the work follows the page. A first session larger than
/// the page stays whole. Rules: docs/formats.md `search_page_room` and
/// `search_body_work`.
fn page(
    db: &Connection,
    terms: &Terms,
    found: Vec<Found>,
    of: usize,
    limit: usize,
    room: Room,
    deadline: Instant,
) -> Result<(Vec<Session>, bool)> {
    let mut body = db.prepare("SELECT text,truncated FROM events_text_base WHERE event_id=?")?;
    let mut highlighter = None;
    let mut read = |hits: &mut [Hit], width: usize| -> Result<()> {
        for hit in hits.iter_mut() {
            (hit.text, hit.truncated) =
                body.query_row([hit.event_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        }
        excerpt(db, &mut highlighter, terms, hits, width, deadline)
    };
    let (full_ranks, short_width) = match room.format {
        Format::Text => (FULL_RANKS, SHORT_EXCERPT_BYTES),
        Format::Json => (usize::MAX, EXCERPT_BYTES),
    };
    let mut used = 0;
    let mut sessions: Vec<Session> = Vec::new();
    let mut further = Vec::new();
    let mut full = false;
    for (i, mut found) in found.into_iter().enumerate() {
        let rest = found.hits.split_off(1);
        let transcript = found.hits[0].position.0;
        let mut session = Session {
            head: Head::with_topic(db, transcript)?,
            rank: i + 1,
            of,
            matched_hits: found.matched,
            across: found.across,
            hits: found.hits,
            other_refs: Vec::new(),
            transcript_id: transcript,
            short: i >= full_ranks,
        };
        let width = if session.short {
            short_width
        } else {
            EXCERPT_BYTES
        };
        read(&mut session.hits, width)?;
        let size = room.len(&session);
        if used + size > room.bytes && !sessions.is_empty() {
            full = true;
            break;
        }
        // The extra rank tells whether the limit or the page ended first.
        if i == limit {
            break;
        }
        used += size;
        sessions.push(session);
        further.push((size, rest, found.other_ref));
    }
    let mut more_text = true;
    for (session, (size, mut rest, other)) in sessions.iter_mut().zip(further) {
        let base = used - size;
        let mut refs = Vec::new();
        if session.short {
            if session.head.transcripts.is_none() {
                continue;
            }
            let mut seen = vec![session.transcript_id];
            for hit in rest {
                if !seen.contains(&hit.position.0) {
                    seen.push(hit.position.0);
                    refs.push(hit.reference);
                }
            }
        } else if more_text && !rest.is_empty() {
            read(&mut rest, short_width)?;
            for hit in rest {
                session.hits.push(hit);
                let size = base + room.len(session);
                if size > room.bytes {
                    session.hits.pop();
                    more_text = false;
                    break;
                }
                used = size;
            }
        }
        for reference in refs.into_iter().chain(other) {
            session.other_refs.push(reference);
            let size = base + room.len(session);
            if size > room.bytes {
                session.other_refs.pop();
                break;
            }
            used = size;
        }
    }
    Ok((sessions, full))
}

fn highlight_db(db: &Connection, deadline: Instant) -> Result<Connection> {
    // The live table's tokenizer, so the matches are the ones it indexed.
    let schema: String =
        db.query_row("SELECT sql FROM sqlite_schema WHERE name='fts'", [], |r| {
            r.get(0)
        })?;
    let tokenize = TOKENIZE
        .find(&schema)
        .context("the fts table names its tokenizer")?
        .as_str();
    let mut scratch = Connection::open_in_memory()?;
    scratch.progress_handler(1000, Some(move || Instant::now() >= deadline))?;
    scratch.execute_batch(&format!(
        "CREATE VIRTUAL TABLE excerpt USING fts5(text, {tokenize})"
    ))?;
    Ok(scratch)
}

/// FTS5 locates the same matches used for ranking. Use terms from matching
/// alternatives or, across messages, the terms assigned to this hit.
/// See `search_excerpt` in docs/formats.md.
fn excerpt(
    db: &Connection,
    highlighter: &mut Option<Connection>,
    terms: &Terms,
    hits: &mut [Hit],
    width: usize,
    deadline: Instant,
) -> Result<()> {
    let each = terms.each();
    let mut long: Vec<&mut Hit> = hits
        .iter_mut()
        .filter(|hit| hit.text.len() > width)
        .collect();
    if long.is_empty() {
        return Ok(());
    }
    // Each session can reuse the table and statements. Drop its transaction
    // to discard only its pieces before row numbers start over.
    let scratch = match highlighter {
        Some(conn) => conn,
        None => highlighter.insert(highlight_db(db, deadline)?),
    };
    let scratch = scratch.transaction()?;
    let mut insert = scratch.prepare_cached("INSERT INTO excerpt(rowid,text) VALUES (?,?)")?;
    // Each piece's hit and the range of its text it reads.
    let mut read = Vec::new();
    // Each text's spans per term, or `None` once a term's could not be
    // aligned or the text holds a marker.
    let mut spans = vec![Some(vec![Vec::new(); each.len()]); long.len()];
    for (n, hit) in long.iter().enumerate() {
        if hit.text.contains([OPEN, CLOSE]) {
            spans[n] = None;
            continue;
        }
        for range in pieces(&hit.text) {
            insert.execute(params![
                read.len() as i64,
                spaced_cjk(&hit.text[range.clone()])
            ])?;
            read.push((n, range));
        }
    }
    let mut stmt = scratch.prepare_cached(
        "SELECT rowid,highlight(excerpt,0,char(1),char(2)) FROM excerpt WHERE excerpt MATCH ? ORDER BY rowid",
    )?;
    for (p, term) in each.iter().enumerate() {
        let mut rows = stmt.query([phrase(term)])?;
        while let Some(row) = rows.next()? {
            let (n, range) = &read[usize::try_from(row.get::<_, i64>(0)?)?];
            let hit = &long[*n];
            if !hit.has.is_empty() && !hit.has.iter().any(|has| has == term) {
                continue;
            }
            match (
                &mut spans[*n],
                align(&hit.text[range.clone()], &row.get::<_, String>(1)?),
            ) {
                // A piece that starts inside a token longer than a window
                // reads the token's end as a token of its own.
                (Some(found), Some(aligned)) => found[p].extend(
                    aligned
                        .into_iter()
                        .map(|s| s.start + range.start..s.end + range.start)
                        .filter(|s| !(s.start == range.start && splits_token(&hit.text, s.start))),
                ),
                (slot, _) => *slot = None,
            }
        }
    }
    for (hit, mut spans) in long.iter_mut().zip(spans) {
        // Pieces overlap, so a match can arrive twice and after later ones.
        for found in spans.iter_mut().flatten() {
            found.sort_unstable_by_key(|s| s.start);
            found.dedup();
        }
        if let Some(spans) = &mut spans
            && hit.has.is_empty()
        {
            let found = |term: &str| {
                (each.iter().zip(&*spans)).any(|(t, spans)| *t == term && !spans.is_empty())
            };
            let holding = terms.holding(found);
            // None where a phrase is too long for the pieces to hold it.
            if !holding.is_empty() {
                for (term, spans) in each.iter().zip(spans) {
                    if !holding.contains(term) {
                        spans.clear();
                    }
                }
            }
        }
        let spans = spans.as_deref().unwrap_or_default();
        let window = window(&hit.text, spans, width, deadline)?;
        hit.cut = vec![Cut {
            field: "/text".into(),
            bytes: hit.text.len(),
            offset: window.start,
            kept: window.len(),
        }];
        // The match can stand in what a person pasted, and what they say about
        // it nearly always ends the message. Rule: docs/formats.md
        // `search_message_ending`.
        if hit.what.role == "user" && !hit.truncated {
            let rest = one_line(&hit.text[window.end..]);
            hit.ending = match last_chars(&rest, ENDING_CHARS) {
                ("", _) => None,
                (_, true) => Some(rest),
                (tail, false) => Some(format!("…{tail}")),
            };
        }
        hit.text = hit.text[window].to_owned();
    }
    Ok(())
}

/// The ranges of `text` that [`excerpt`] highlights. Each reads a window past
/// where the next starts, so a match a window can hold lies whole in one.
fn pieces(text: &str) -> Vec<Range<usize>> {
    let mut starts = vec![0];
    while let Some(&last) = starts.last()
        && last + PIECE_BYTES < text.len()
    {
        starts.push(token_boundary(text, last + PIECE_BYTES));
    }
    starts
        .iter()
        .enumerate()
        .map(|(k, &start)| {
            let next = starts.get(k + 1).copied().unwrap_or(text.len());
            start..token_boundary(text, next + EXCERPT_BYTES)
        })
        .collect()
}

/// The last position at most a window before `at` that no token spans, so
/// cutting there leaves the tokens on both sides whole; `at` itself inside a
/// token longer than that, which no window can show whole anyway.
fn token_boundary(text: &str, at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    let at = text.floor_char_boundary(at);
    std::iter::once(at)
        .chain(text[..at].char_indices().rev().map(|(i, _)| i))
        .take_while(|&cut| at - cut <= EXCERPT_BYTES)
        .find(|&cut| !splits_token(text, cut))
        .unwrap_or(at)
}

/// Whether `at` lies inside one token of FTS5's `unicode61`, which joins
/// letters, digits, and the diacritics it removes, while [`spaced_cjk`] makes
/// each CJK ideograph a token of its own by spacing it.
fn splits_token(text: &str, at: usize) -> bool {
    // `spaced_cjk` collapses whitespace, so only a letter before shows the space.
    let alone = |c: char| spaced_cjk(&format!("a{c}")).contains(' ');
    let joined = |c: char| c.is_alphanumeric() && !alone(c) || ('\u{300}'..='\u{331}').contains(&c);
    text[..at].chars().next_back().is_some_and(joined)
        && text[at..].chars().next().is_some_and(joined)
}

/// The byte ranges of `text` that `highlighted` marks. `highlighted` is
/// `spaced_cjk(text)` with markers, so it differs from `text` only in
/// whitespace and the two align character by character over the rest; `None`
/// when they do not.
fn align(text: &str, highlighted: &str) -> Option<Vec<Range<usize>>> {
    let mut rest = text
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .peekable();
    let mut spans = Vec::new();
    let (mut start, mut end) = (None, 0);
    for c in highlighted.chars() {
        match c {
            OPEN => start = Some(rest.peek()?.0),
            CLOSE => spans.push(start.take()?..end),
            c if c.is_whitespace() => {}
            c => {
                let (i, found) = rest.next()?;
                if found != c {
                    return None;
                }
                end = i + c.len_utf8();
            }
        }
    }
    Some(spans)
}

/// Given ordered spans per phrase, pick the earliest [`match_window`] covering
/// the most phrases. If no match fits, only a short excerpt starts at the
/// first known match. The 512-byte window keeps offset zero for compatibility.
fn window(
    text: &str,
    phrases: &[Vec<Range<usize>>],
    width: usize,
    deadline: Instant,
) -> rusqlite::Result<Range<usize>> {
    // Each match start with the end of the longest match there.
    let mut firsts = phrases
        .iter()
        .flatten()
        .map(|s| (s.start, s.end))
        .collect::<Vec<_>>();
    firsts.sort_unstable_by_key(|&(start, end)| (start, std::cmp::Reverse(end)));
    firsts.dedup_by_key(|first| first.0);
    let mut best = (0, 0..text.floor_char_boundary(width));
    for (i, (first, last)) in firsts.into_iter().enumerate() {
        if Instant::now() >= deadline {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                None,
            ));
        }
        let Range { start, end } = match_window(text, first..last, width);
        // A phrase's spans end in the order they start, so its first from `start` ends first.
        let covered = phrases
            .iter()
            .filter(|spans| {
                spans
                    .get(spans.partition_point(|s| s.start < start))
                    .is_some_and(|s| s.end <= end)
            })
            .count();
        if covered > best.0 || (width == SHORT_EXCERPT_BYTES && i == 0) {
            best = (covered, start..end);
        }
    }
    Ok(best.1)
}

/// Allow up to an eighth of the window before the match, less if it needs
/// room. Start at the beginning of its line when that falls within reach.
pub(super) fn match_window(text: &str, found: Range<usize>, width: usize) -> Range<usize> {
    let room = width.saturating_sub(found.len());
    let lead = text.ceil_char_boundary(found.start.saturating_sub(room.min(width / 8)));
    let start = text[lead..found.start]
        .rfind('\n')
        .map_or(lead, |i| lead + i + 1);
    // A window that would pass the end shows the end's full width instead.
    if start + width >= text.len() {
        text.ceil_char_boundary(text.len() - width)..text.len()
    } else {
        start..text.floor_char_boundary(start + width)
    }
}

#[test]
fn dense_hits_keep_each_highlight_small() {
    // FTS5 highlight work is quadratic in the number of matches per piece.
    let text = "rep ".repeat(100_000);
    let ranges = pieces(&text);
    assert!(ranges.iter().all(|r| r.len() <= 4096 + EXCERPT_BYTES));
    assert_eq!(ranges.last().unwrap().end, text.len());
}

// Rules: search_filtered_out
#[test]
fn repeated_filter_masks_share_one_session_lookup_per_transcript() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!("../schema.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/session-paths.sql"))
        .unwrap();
    db.execute_batch(
        "UPDATE event_rows SET role='user' WHERE transcript_id=2;
         WITH RECURSIVE n(i) AS (VALUES(10) UNION ALL SELECT i+1 FROM n WHERE i<509)
         INSERT INTO event_rows(transcript_id,line_no,ordinal,ts,role,kind,canonical)
         SELECT 2,i,0,'2026-10-03','assistant','message',1 FROM n;
         INSERT INTO fts(rowid,text) SELECT id,'common' FROM event_rows;",
    )
    .unwrap();
    let filters = Filters {
        role: Some(super::Role::User),
        since: Some("2026-10-02T00:00Z".parse().unwrap()),
        ..Filters::default()
    };
    let terms = Terms::parse("common").unwrap();
    // Enough steps to check every text, too few to look up its session each time.
    db.progress_handler(25_000, Some(|| true)).unwrap();
    let hidden = filtered_out(&db, &terms, &filters).unwrap().unwrap();
    assert_eq!(hidden.sessions, 2);
    assert_eq!(
        hidden.without,
        BTreeMap::from([("--role", 1), ("--since", 1)])
    );
}

// Rules: search_hit_lookup, search_across
#[test]
fn a_rare_term_bounds_the_work_of_finding_the_other_transcripts() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!("../schema.sql")).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/session-paths.sql"))
        .unwrap();
    db.execute_batch(
        "INSERT INTO fts(rowid,text) VALUES (1,'rare'),(2,'mixed common'),(3,'common'),(4,'mixed');
         WITH RECURSIVE n(i) AS (VALUES(10) UNION ALL SELECT i+1 FROM n WHERE i<50000)
         INSERT INTO transcripts(id,file_id,path,agent,session_id,session_kind)
         SELECT i,3,'/other/'||i,(SELECT agent FROM transcripts WHERE id=3),'other-'||i,'main' FROM n;
         INSERT INTO event_rows(id,transcript_id,line_no,ordinal,role,kind,canonical)
         SELECT id,id,1,0,'user','message',1 FROM transcripts WHERE id BETWEEN 10 AND 1010;
         INSERT INTO fts(rowid,text) SELECT id,'common' FROM event_rows WHERE id>=10;",
    )
    .unwrap();
    let all = Filters::default();
    let rare = Terms::parse("rare").unwrap();
    let both = Terms::parse("common rare").unwrap();
    let mixed = Terms::parse("common mixed").unwrap();
    let hidden = Filters {
        role: Some(super::Role::Assistant),
        ..all.clone()
    };
    for analyze in [false, true] {
        if analyze {
            db.execute_batch("ANALYZE").unwrap();
        }
        let (restricted, _) = selected(Some([1_i64].iter())).unwrap();
        let plan = crate::join_views::query_plan(
            &db,
            &format!(
                "SELECT {} FROM event_rows e
                 CROSS JOIN transcripts s ON s.id=e.transcript_id WHERE {restricted}",
                session::key()
            ),
        )
        .unwrap();
        assert_eq!(
            plan.iter()
                .filter(|step| step
                    .detail
                    .contains("SEARCH n USING INDEX transcripts_session"))
                .count(),
            2,
            "{plan:?}"
        );
        // Enough VM steps to walk the common postings, too few to score
        // them all or to scan the unrelated transcripts.
        db.progress_handler(30_000, Some(|| true)).unwrap();
        assert_eq!(in_one_text(&db, &rare, &all, 1).unwrap().1, 1);
        assert_eq!(across_texts(&db, &both, &all, &mut [], 1).unwrap().1, 1);
        let (mut ranked, _) = in_one_text(&db, &mixed, &all, 2).unwrap();
        assert_eq!(
            across_texts(&db, &mixed, &all, &mut ranked, 1).unwrap().1,
            0
        );
        assert!(ranked[0].other_ref.is_some());
        assert_eq!(
            filtered_out(&db, &both, &hidden).unwrap().unwrap().sessions,
            1
        );
        db.progress_handler(0, None::<fn() -> bool>).unwrap();
    }
}
