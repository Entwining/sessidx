use crate::{
    adapters::Adapter,
    model::{Denial, Item, Outcome, Pass, Route, Usage, name},
    normalize::{Digest, output_prefix, sha256, stored_time},
    query::Role,
    redaction::{Label, Redacted, spaced_cjk},
    shell::Site,
};
use anyhow::Result;
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A text of more bytes is stored once for all events that have it. Rule:
/// docs/formats.md `long_texts`.
const LONG_TEXT: usize = 8 * 1024;

/// Where a record stands in its decoded log, and the digest of what was read
/// of it. Rule: docs/formats.md `record_rows`.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct Place {
    pub(super) offset: Option<u64>,
    pub(super) length: u64,
    pub(super) digest: [u8; 8],
}

/// A record being written: every row it gives stands at its line and has its
/// time.
pub(super) struct Record<'t> {
    tx: &'t Transaction<'t>,
    transcript_id: i64,
    line: u64,
    ts: Option<String>,
}

/// What an item is as an event. A kind without an outcome has none.
struct Event {
    role: Role,
    kind: &'static str,
    id: Option<Digest>,
    synthetic: bool,
    /// The model its record names, where it is not the state's to give.
    model: Option<Label>,
    text: Option<Redacted>,
    truncated: bool,
    tool: Option<Label>,
    call: Option<Digest>,
    sites: Vec<Site>,
    outcome: Option<Outcome>,
    denials: Vec<Denial>,
}

impl Event {
    fn new(role: Role, kind: &'static str, id: Option<Digest>) -> Self {
        Self {
            role,
            kind,
            id,
            synthetic: false,
            model: None,
            text: None,
            truncated: false,
            tool: None,
            call: None,
            sites: Vec::new(),
            outcome: None,
            denials: Vec::new(),
        }
    }

    /// Output of a tool, of which a prefix is kept.
    fn output(id: Option<Digest>, output: &Value) -> Self {
        let (text, truncated) = output_prefix(output);
        Self {
            text,
            truncated,
            ..Self::new(Role::Tool, "tool_output", id)
        }
    }
}

impl<'t> Record<'t> {
    /// Writes the row that every record has, also one that did not parse.
    pub(super) fn insert(
        tx: &'t Transaction<'t>,
        transcript_id: i64,
        line: u64,
        time: Option<Timestamp>,
        place: Place,
    ) -> Result<Self> {
        tx.prepare_cached("INSERT INTO records(transcript_id,line_no,ts_ms,byte_off,byte_len,digest) VALUES (?,?,?,?,?,?)")?
            .execute(params![transcript_id, line, time.map(Timestamp::as_millisecond), place.offset, place.length, place.digest])?;
        Ok(Self {
            tx,
            transcript_id,
            line,
            ts: time.map(stored_time),
        })
    }

    /// Writes a row for each of the record's items, and returns the ID of its
    /// first event. `model` is the one its transcript has established. Derived
    /// columns start as if a row had no copy and no result; `settle` corrects
    /// every key these rows touch.
    pub(super) fn insert_items(
        &self,
        adapter: &Adapter,
        model: Option<&Label>,
        items: Vec<Item>,
    ) -> Result<Option<i64>> {
        let mut first = None;
        let mut ordinal = 0;
        for item in items {
            if let Some(event) = self.insert_item(ordinal, adapter, model, item)? {
                first.get_or_insert(event);
                ordinal += 1;
            }
        }
        Ok(first)
    }

    /// Writes an item, and returns its ID when it is an event.
    fn insert_item(
        &self,
        ordinal: i64,
        adapter: &Adapter,
        model: Option<&Label>,
        item: Item,
    ) -> Result<Option<i64>> {
        let event = match item {
            Item::Message {
                role,
                synthetic,
                text,
                truncated,
                id,
                model,
            } => Event {
                synthetic,
                model,
                text: Some(text),
                truncated,
                ..Event::new(role, "message", id)
            },
            Item::Call {
                tool,
                input,
                sites,
                call,
                id,
                server,
            } => Event {
                text: Some(Redacted::new(&input.to_string())),
                sites: adapter.sites(&tool, &input, sites, server),
                tool: Some(tool).filter(|t| !t.is_empty()),
                call,
                outcome: (!server).then(Outcome::default),
                ..Event::new(
                    Role::Assistant,
                    if server {
                        "server_tool_call"
                    } else {
                        "tool_call"
                    },
                    id,
                )
            },
            Item::Result {
                call,
                id,
                tool,
                output,
                outcome,
                denials,
            } => Event {
                kind: if outcome.is_none() {
                    "server_tool_result"
                } else {
                    "tool_result"
                },
                tool,
                call,
                outcome,
                denials,
                ..Event::output(id, &output)
            },
            Item::Output { output, id } => Event::output(id, &output),
            Item::Communication { text, id } => Event {
                text: Some(text),
                ..Event::new(Role::Unknown, "communication", id)
            },
            Item::Request {
                id,
                finished,
                route,
                usage,
                passes,
            } => {
                self.insert_request(id, model, finished, route, &usage, &passes)?;
                return Ok(None);
            }
            Item::RequestError {
                id,
                source,
                http_status,
                code,
                retry_attempt,
                route,
            } => {
                self.tx.prepare_cached("INSERT INTO error_rows(transcript_id,line_no,ts,model,native_id,canonical,source,http_status,code,retry_attempt,route,route_source) VALUES (?,?,?,?,?,1,?,?,?,?,?,?)")?
                        .execute(params![self.transcript_id, self.line, self.ts, model, id, source, http_status, code, retry_attempt, route.as_ref().map(|r| &r.value), route.as_ref().map(|r| r.source)])?;
                return Ok(None);
            }
            Item::Compaction {
                id,
                trigger,
                before,
                after,
                request,
            } => {
                self.tx.prepare_cached("INSERT INTO compaction_rows(transcript_id,line_no,ts,model,native_id,canonical,trigger,tokens_before,tokens_after,request_native_id) VALUES (?,?,?,?,?,1,?,?,?,?)")?
                        .execute(params![self.transcript_id, self.line, self.ts, model, id, trigger.as_str(), before, after, request])?;
                return Ok(None);
            }
        };
        self.insert_event(ordinal, model, event).map(Some)
    }

    /// Writes an event with its command sites, denials and text.
    fn insert_event(&self, ordinal: i64, model: Option<&Label>, event: Event) -> Result<i64> {
        let tx = self.tx;
        let outcome = event.outcome.as_ref();
        tx.prepare_cached("INSERT INTO event_rows(transcript_id,line_no,ordinal,ts,role,synthetic,kind,model,tool,native_id,call_id,ok,ok_source,exit_code,canonical) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,1)")?
            .execute(params![self.transcript_id, self.line, ordinal, self.ts, name(event.role), event.synthetic, event.kind, event.model.as_ref().or(model), event.tool, event.id, event.call, outcome.and_then(|o| o.ok), outcome.map(|o| o.source), outcome.and_then(|o| o.exit_code)])?;
        let id = tx.last_insert_rowid();
        for (site, command) in event.sites.into_iter().enumerate() {
            tx.prepare_cached("INSERT INTO command_rows(event_id,site,program,argv_json,parsed) VALUES (?,?,?,?,?)")?
                .execute(params![id, site, command.program, serde_json::to_string(&command.argv)?, command.parsed])?;
        }
        for denial in event.denials {
            tx.prepare_cached("INSERT INTO denial_rows(event_id,source,class,producer,reason_id) VALUES (?,?,?,?,?)")?
                .execute(params![id, denial.source, denial.class, denial.producer, denial.reason_id])?;
        }
        // Text can be missing because its first token did not fit or because
        // the adapter left it out; the row then says so, and BM25 gets no
        // empty document.
        let text = event.text.as_deref().unwrap_or_default();
        if !text.is_empty() || event.truncated {
            let long = (text.len() > LONG_TEXT)
                .then(|| self.long_text(text))
                .transpose()?;
            tx.prepare_cached(
                "INSERT INTO event_texts(event_id,long_id,truncated,text) VALUES (?,?,?,?)",
            )?
            .execute(params![
                id,
                long,
                event.truncated,
                long.is_none().then_some(text)
            ])?;
        }
        // Rule: docs/formats.md `search_injected_text`.
        if !text.is_empty() && !event.synthetic {
            tx.prepare_cached("INSERT INTO fts(rowid,text) VALUES (?,?)")?
                .execute(params![id, spaced_cjk(text)])?;
        }
        Ok(id)
    }

    /// Returns the row of `long_texts` that holds `text`, adding it if none does.
    fn long_text(&self, text: &str) -> Result<i64> {
        let digest: [u8; 8] = sha256(text.as_bytes());
        let held = self
            .tx
            .prepare_cached("SELECT id FROM long_texts WHERE digest=? AND text=?")?
            .query_row(params![digest, text], |r| r.get(0))
            .optional()?;
        if let Some(id) = held {
            return Ok(id);
        }
        self.tx
            .prepare_cached("INSERT INTO long_texts(digest,text) VALUES (?,?)")?
            .execute(params![digest, text])?;
        Ok(self.tx.last_insert_rowid())
    }

    fn insert_request(
        &self,
        id: Option<Digest>,
        model: Option<&Label>,
        finished: bool,
        route: Option<Route>,
        u: &Usage,
        passes: &[Pass],
    ) -> Result<()> {
        let tx = self.tx;
        tx.prepare_cached("INSERT INTO request_rows(transcript_id,line_no,ts,model,native_id,canonical,finished,route,route_source,uncached_input_tokens,cache_read_tokens,cache_write_tokens,cache_write_5m_tokens,cache_write_1h_tokens,output_tokens,reasoning_tokens) VALUES (?,?,?,?,?,1,?,?,?,?,?,?,?,?,?,?)")?
            .execute(params![self.transcript_id, self.line, self.ts, model, id, finished, route.as_ref().map(|r| &r.value), route.as_ref().map(|r| r.source), u.input, u.cache_read, u.cache_write, u.cache_write_5m, u.cache_write_1h, u.output, u.reasoning])?;
        let request = tx.last_insert_rowid();
        for (pass, p) in passes.iter().enumerate() {
            let u = &p.usage;
            tx.prepare_cached("INSERT INTO pass_rows(request_id,pass,kind,model,uncached_input_tokens,cache_read_tokens,cache_write_tokens,cache_write_5m_tokens,cache_write_1h_tokens,output_tokens) VALUES (?,?,?,?,?,?,?,?,?,?)")?
                .execute(params![request, pass, p.kind, p.model, u.input, u.cache_read, u.cache_write, u.cache_write_5m, u.cache_write_1h, u.output])?;
        }
        Ok(())
    }
}
