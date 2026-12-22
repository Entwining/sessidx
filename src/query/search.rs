use super::{
    Filters, IN_FLIGHT_LOOKUP,
    page::{Body, COLUMNS, Cut, Hit, PAGE_BYTES, hit, line_len},
    with_deadline,
};
use crate::{redaction::spaced_cjk, store::compaction_due};
use anyhow::{Context, Result};
use regex::Regex;
use rusqlite::{Connection, params, params_from_iter, types::Value};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
    sync::LazyLock,
    time::{Duration, Instant},
};

static SEARCH_TOKENS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""([^"]+)"|(\S+)"#).expect("static regex is valid"));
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

/// The highlight markers around a match. A text that holds one shows its
/// prefix instead, since its matches cannot be told from it.
const OPEN: char = '\u{1}';
const CLOSE: char = '\u{2}';

/// The terms of a search query, quoted phrases kept whole, which a match holds
/// all of. A bare `OR`, `AND`, or `NOT` fails, since it reads as an operator.
/// Rule: docs/formats.md `search_operator_words`.
pub fn terms(query: &str) -> Result<Vec<&str>> {
    anyhow::ensure!(!query.trim().is_empty(), "search query is empty");
    SEARCH_TOKENS
        .captures_iter(query)
        .map(|c| {
            if let Some(word) = c.get(2).map(|m| m.as_str())
                && matches!(word, "OR" | "AND" | "NOT")
            {
                anyhow::bail!(
                    "search terms are joined with AND, so {word} is not an operator; run one search per alternative, or quote the word as \"{word}\" to search for it"
                );
            }
            Ok(c.get(1)
                .or_else(|| c.get(2))
                .expect("one token alternative matched")
                .as_str())
        })
        .collect()
}

/// The quoted FTS5 phrases of a search query's [`terms`].
fn fts_phrases(query: &str) -> Result<Vec<String>> {
    Ok(terms(query)?
        .into_iter()
        .map(|term| format!("\"{}\"", spaced_cjk(term).replace('"', "\"\"")))
        .collect())
}

/// The FTS5 expression that `search` matches, which `sql` offers as
/// `fts_query`. Rule: docs/formats.md `sql_fts_query`.
pub fn fts_query(query: &str) -> Result<String> {
    Ok(fts_phrases(query)?.join(" AND "))
}

#[derive(Debug, Serialize)]
pub struct Session {
    pub agent: String,
    pub session_id: String,
    pub session_kind: String,
    pub parent_session_id: Option<String>,
    pub path: String,
    pub cwd: Option<String>,
    pub started_at: Option<String>,
    pub matched_hits: usize,
    #[serde(serialize_with = "ranked_hits")]
    pub hits: Vec<Hit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<Cut>,
    #[serde(skip)]
    pub transcript_id: i64,
}

/// Writes each hit without the agent, session ID, and path its session
/// already carries, or the line its `ref` names, which would take a page's
/// room from hit text.
fn ranked_hits<S: serde::Serializer>(hits: &[Hit], serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Ranked<'a> {
        ts: &'a Option<String>,
        role: &'a str,
        model: &'a Option<String>,
        #[serde(flatten)]
        body: &'a Body,
        #[serde(rename = "ref")]
        reference: &'a str,
    }
    serializer.collect_seq(hits.iter().map(|hit| Ranked {
        ts: &hit.ts,
        role: &hit.role,
        model: &hit.model,
        body: &hit.body,
        reference: &hit.reference,
    }))
}

pub struct SearchPage {
    pub sessions: Vec<Session>,
    pub ranked: Ranked,
    pub filtered_out: Option<FilteredOut>,
}

/// How many sessions a search matched, and what returned fewer. Rule:
/// docs/formats.md `search_matched_sessions`.
#[derive(Debug, Serialize)]
pub struct Ranked {
    /// Sessions the terms and filters match, ranked or not.
    pub matched_sessions: usize,
    /// An empty result says nothing about the rest of a tool output.
    pub tool_output_prefix_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<EndedBy>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// `--limit` sessions were returned and the next one fits the page too.
    Limit,
    /// The 24 KiB page filled first; a higher `--limit` returns the same.
    PageSize,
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

/// Ranks matching sessions and returns the first `limit` of them that fit a
/// page. The query stops at `budget`.
pub fn search(
    db: &mut Connection,
    query: &str,
    filters: &Filters,
    limit: usize,
    budget: Duration,
) -> Result<SearchPage> {
    let deadline = Instant::now() + budget;
    if let Some(mut page) =
        with_deadline(db, deadline, |db| rank(db, query, filters, limit, deadline))?
    {
        if page.sessions.is_empty() {
            // Out of time, the empty page still answers, without the hint.
            page.filtered_out =
                with_deadline(db, deadline, |db| filtered_out(db, query, filters))?.flatten();
        }
        return Ok(page);
    }
    // Filters apply after each match is read, so they do not shorten the
    // search; fewer matches, a warm page cache, or a compacted index do. Rule:
    // docs/formats.md `search_deadline`.
    let recovery = if compaction_due(db)? {
        "most of the index was written since it was last compacted, which slows reads that are not cached; run `sessidx index` to compact it, then search again"
    } else {
        "search again, since a first read that is not cached is slower; if it exceeds the limit again, add distinctive terms"
    };
    anyhow::bail!("search exceeded {} seconds; {recovery}", budget.as_secs())
}

fn rank(
    db: &Connection,
    query: &str,
    filters: &Filters,
    limit: usize,
    deadline: Instant,
) -> Result<SearchPage> {
    let (clause, mut args) = filters.sql(db)?;
    let phrases = fts_phrases(query)?;
    args.push(Value::Text(phrases.join(" AND ")));
    // One session past the limit tells whether a higher limit returns more.
    args.push(Value::Integer(limit as i64 + 1));
    // Materialize FTS scores before grouping: bm25 requires the original FTS cursor.
    // The final join starts from the ranked hits. Rule: docs/formats.md
    // `search_hit_lookup`.
    let sql = format!(
        "WITH matches AS MATERIALIZED (
          SELECT e.transcript_id,e.id,e.ts,bm25(fts) AS score
          FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id
          JOIN fts ON fts.rowid=e.id WHERE {clause} AND fts MATCH ?
            AND NOT {IN_FLIGHT_LOOKUP}
        ), all_heads AS MATERIALIZED (
          SELECT transcript_id,min(score) AS score,max(ts) AS ts,count(*) AS n
          FROM matches GROUP BY transcript_id
        ), heads AS MATERIALIZED (
          SELECT * FROM all_heads ORDER BY score,ts DESC,transcript_id LIMIT ?
        ), ranked AS (
          SELECT m.id,row_number() OVER (
            PARTITION BY m.transcript_id ORDER BY m.score,m.ts DESC,m.id DESC
          ) AS n FROM matches m JOIN heads h USING(transcript_id)
        )
        SELECT {COLUMNS},h.n,(SELECT count(*) FROM all_heads),
          s.session_kind,s.parent_session_id,s.cwd,s.started_at
        FROM ranked r CROSS JOIN event_rows e ON e.id=r.id CROSS JOIN transcripts s ON s.id=e.transcript_id
        JOIN heads h ON h.transcript_id=e.transcript_id
        WHERE r.n<=3 ORDER BY h.score,h.ts DESC,h.transcript_id,r.n"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut matched_sessions = 0;
    let mut sessions: Vec<Session> = Vec::new();
    let mut rows = stmt.query(params_from_iter(args))?;
    while let Some(r) = rows.next()? {
        matched_sessions = r.get(11)?;
        let hit = hit(r)?;
        let transcript_id = hit.position.0;
        match sessions.last_mut() {
            Some(s) if s.transcript_id == transcript_id => s.hits.push(hit),
            _ => sessions.push(Session {
                agent: hit.agent.clone(),
                session_id: hit.session_id.clone(),
                session_kind: r.get(12)?,
                parent_session_id: r.get(13)?,
                path: hit.path.clone(),
                cwd: r.get(14)?,
                started_at: r.get(15)?,
                matched_hits: r.get(10)?,
                hits: vec![hit],
                cut: Vec::new(),
                transcript_id,
            }),
        }
    }
    render_page(db, &phrases, &mut sessions, deadline)?;
    let ended_by = if sessions.len() > limit {
        sessions.truncate(limit);
        Some(EndedBy::Limit)
    } else {
        (sessions.len() < matched_sessions).then_some(EndedBy::PageSize)
    };
    Ok(SearchPage {
        sessions,
        ranked: Ranked {
            matched_sessions,
            tool_output_prefix_bytes: crate::normalize::OUTPUT_PREFIX_BYTES,
            ended_by,
        },
        filtered_out: None,
    })
}

/// Counts the sessions `query` matches without `filters`, and without each
/// one of them; `None` when no filter was given.
fn filtered_out(db: &Connection, query: &str, filters: &Filters) -> Result<Option<FilteredOut>> {
    let conditions = filters.conditions(db)?;
    if conditions.is_empty() {
        return Ok(None);
    }
    // A bit per filter that a match fails.
    let failed = conditions
        .iter()
        .enumerate()
        .map(|(i, c)| format!("(({}) IS NOT TRUE)*{}", c.sql, 1 << i))
        .collect::<Vec<_>>()
        .join("+");
    let mut args: Vec<Value> = conditions.iter().flat_map(|c| c.args.clone()).collect();
    args.push(Value::Text(fts_query(query)?));
    let mut stmt = db.prepare(&format!(
        "SELECT DISTINCT e.transcript_id,{failed}
        FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id
        JOIN fts ON fts.rowid=e.id WHERE fts MATCH ?
          AND NOT {IN_FLIGHT_LOOKUP}"
    ))?;
    let mut sessions = HashSet::new();
    let mut without = vec![0; conditions.len()];
    let mut rows = stmt.query(params_from_iter(args))?;
    while let Some(row) = rows.next()? {
        sessions.insert(row.get::<_, i64>(0)?);
        let failed: usize = row.get(1)?;
        // Every match fails some filter, so one that fails a single filter
        // puts its session in the result without that filter.
        if failed.is_power_of_two() {
            without[failed.trailing_zeros() as usize] += 1;
        }
    }
    Ok(Some(FilteredOut {
        sessions: sessions.len(),
        without: conditions.iter().map(|c| c.option).zip(without).collect(),
    }))
}

/// The sorter carries only metadata. Read bodies in rank order through the
/// first session that does not fit. As before, keep an oversized first session
/// whole. Rule: docs/formats.md `search_body_work`.
fn render_page(
    db: &Connection,
    phrases: &[String],
    sessions: &mut Vec<Session>,
    deadline: Instant,
) -> Result<()> {
    let mut body = db.prepare("SELECT text,truncated FROM event_texts WHERE event_id=?")?;
    let mut used = 0;
    let mut highlighter = None;
    for (i, session) in sessions.iter_mut().enumerate() {
        for hit in &mut session.hits {
            hit.body = body.query_row([hit.event_id], |r| {
                Ok(Body::Text {
                    text: r.get(0)?,
                    truncated: r.get(1)?,
                })
            })?;
        }
        excerpt(db, &mut highlighter, phrases, session, deadline)?;
        used += line_len(session, "session");
        if used > PAGE_BYTES {
            sessions.truncate(i.max(1));
            break;
        }
    }
    Ok(())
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

/// Replaces each hit text longer than [`EXCERPT_BYTES`] with the window
/// around its matches, listed in its session's `cut`. FTS5 finds each
/// phrase's matches, so they are the ones the ranking counted. Rule:
/// docs/formats.md `search_excerpt`.
fn excerpt(
    db: &Connection,
    highlighter: &mut Option<Connection>,
    phrases: &[String],
    session: &mut Session,
    deadline: Instant,
) -> Result<()> {
    let long: Vec<usize> = session
        .hits
        .iter()
        .enumerate()
        .filter(|(_, h)| matches!(&h.body, Body::Text { text, .. } if text.len() > EXCERPT_BYTES))
        .map(|(j, _)| j)
        .collect();
    if long.is_empty() {
        return Ok(());
    }
    fn text(hit: &Hit) -> &str {
        match &hit.body {
            Body::Text { text, .. } => text,
            _ => unreachable!("search hits carry text"),
        }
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
    // Each text's spans per phrase, or `None` once a phrase's could not be
    // aligned or the text holds a marker.
    let mut spans = vec![Some(vec![Vec::new(); phrases.len()]); long.len()];
    for (n, &j) in long.iter().enumerate() {
        let text = text(&session.hits[j]);
        if text.contains([OPEN, CLOSE]) {
            spans[n] = None;
            continue;
        }
        for range in pieces(text) {
            insert.execute(params![read.len() as i64, spaced_cjk(&text[range.clone()])])?;
            read.push((n, range));
        }
    }
    let mut stmt = scratch.prepare_cached(
        "SELECT rowid,highlight(excerpt,0,char(1),char(2)) FROM excerpt WHERE excerpt MATCH ? ORDER BY rowid",
    )?;
    for (p, phrase) in phrases.iter().enumerate() {
        let mut rows = stmt.query([phrase])?;
        while let Some(row) = rows.next()? {
            let (n, range) = &read[usize::try_from(row.get::<_, i64>(0)?)?];
            let j = long[*n];
            let whole = text(&session.hits[j]);
            match (
                &mut spans[*n],
                align(&whole[range.clone()], &row.get::<_, String>(1)?),
            ) {
                // A piece that starts inside a token longer than a window
                // reads the token's end as a token of its own.
                (Some(found), Some(aligned)) => found[p].extend(
                    aligned
                        .into_iter()
                        .map(|s| s.start + range.start..s.end + range.start)
                        .filter(|s| !(s.start == range.start && splits_token(whole, s.start))),
                ),
                (slot, _) => *slot = None,
            }
        }
    }
    for (&j, mut spans) in long.iter().zip(spans) {
        // Pieces overlap, so a match can arrive twice and after later ones.
        for found in spans.iter_mut().flatten() {
            found.sort_unstable_by_key(|s| s.start);
            found.dedup();
        }
        let Body::Text { text, .. } = &mut session.hits[j].body else {
            unreachable!("search hits carry text")
        };
        let window = window(text, spans.as_deref().unwrap_or_default(), deadline)?;
        session.cut.push(Cut {
            field: format!("/hits/{j}/text"),
            bytes: text.len(),
            offset: window.start,
            kept: window.len(),
        });
        *text = text[window].to_owned();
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

/// The range of at most [`EXCERPT_BYTES`] of `text` holding the most query
/// phrases, given each phrase's spans in order, placed as [`match_window`]
/// places it for each match. The earliest wins a tie, and the prefix is the
/// window when nothing matched. Fails as interrupted once `deadline` passes, as
/// the statements before it do.
fn window(
    text: &str,
    phrases: &[Vec<Range<usize>>],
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
    let mut best = (0, 0..text.floor_char_boundary(EXCERPT_BYTES));
    for (first, last) in firsts {
        if Instant::now() >= deadline {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                None,
            ));
        }
        let Range { start, end } = match_window(text, first..last);
        // A phrase's spans end in the order they start, so its first from `start` ends first.
        let covered = phrases
            .iter()
            .filter(|spans| {
                spans
                    .get(spans.partition_point(|s| s.start < start))
                    .is_some_and(|s| s.end <= end)
            })
            .count();
        if covered > best.0 {
            best = (covered, start..end);
        }
    }
    Ok(best.1)
}

/// The range of at most [`EXCERPT_BYTES`] of `text`, which is longer, shown for a
/// match at `found`: from the line before the match when that line starts
/// within an eighth of a window, and otherwise an eighth of a window before
/// it, or less when the match would not fit after that.
pub(super) fn match_window(text: &str, found: Range<usize>) -> Range<usize> {
    let room = EXCERPT_BYTES.saturating_sub(found.len());
    let lead = text.ceil_char_boundary(found.start.saturating_sub(room.min(EXCERPT_BYTES / 8)));
    let start = text[lead..found.start]
        .rfind('\n')
        .map_or(lead, |i| lead + i + 1);
    // A window that would pass the end shows the end's full width instead.
    if start + EXCERPT_BYTES >= text.len() {
        text.ceil_char_boundary(text.len() - EXCERPT_BYTES)..text.len()
    } else {
        start..text.floor_char_boundary(start + EXCERPT_BYTES)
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
