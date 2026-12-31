use crate::{
    join_views,
    model::name,
    output::ErrorText,
    query::{Filters, fts_query, session_binding, with_deadline},
    sql_timeout,
    store::{COMPACT, DAILY_COUNTS, PROGRAM_COUNTS, Rollup, compaction_due},
};
use anyhow::Result;
use clap::ValueEnum;
use jiff::{
    ToSpan as _,
    civil::{Date, Time},
    tz::Offset,
};
use rusqlite::{
    Connection,
    fallible_iterator::FallibleIterator,
    functions::FunctionFlags,
    types::{Value, ValueRef},
};
use serde_json::{Value as Json, json};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Metric {
    Commands,
    Failures,
    Denials,
    Usage,
    Compactions,
}

impl Metric {
    /// Model requests and compactions belong to no speaker and run no
    /// program.
    fn of_events(self) -> bool {
        !matches!(self, Self::Usage | Self::Compactions)
    }

    /// What a count takes from the public relations, for `end.not_recorded`.
    pub fn reads(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Commands => &[("commands", "program")],
            Self::Failures => &[("events", "ok")],
            Self::Denials => &[("denials", "reason_id")],
            Self::Usage => &[
                ("requests", "uncached_input_tokens"),
                ("requests", "cache_read_tokens"),
                ("requests", "cache_write_tokens"),
                ("requests", "cache_write_5m_tokens"),
                ("requests", "cache_write_1h_tokens"),
                ("requests", "output_tokens"),
                ("requests", "reasoning_tokens"),
            ],
            Self::Compactions => &[
                ("compactions", "trigger"),
                ("compactions", "tokens_before"),
                ("compactions", "tokens_after"),
            ],
        }
    }

    /// The grouping `--by` takes when it is not given.
    pub fn default_by(self) -> Vec<By> {
        if self.of_events() {
            vec![By::Agent, By::Model, By::Role, By::Week]
        } else {
            vec![By::Agent, By::Model, By::Week]
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum By {
    Agent,
    Model,
    Role,
    Week,
    #[value(name = "session_kind")]
    SessionKind,
}

/// Refuses options that do not apply to a metric, before any refresh.
pub fn check(metric: Metric, by: &[By], program: Option<&str>, filters: &Filters) -> Result<()> {
    if let Some(repeated) = by
        .iter()
        .enumerate()
        .find_map(|(i, key)| by[..i].contains(key).then_some(*key))
    {
        anyhow::bail!("--by repeats {}; name each grouping once", name(repeated));
    }
    if !metric.of_events() {
        let option = if by.contains(&By::Role) {
            Some("--by role")
        } else if filters.role.is_some() {
            Some("--role")
        } else if program.is_some() {
            Some("--program")
        } else {
            None
        };
        if let Some(option) = option {
            anyhow::bail!(
                "{option} applies to count commands, failures, and denials, not {}",
                name(metric)
            );
        }
    }
    Ok(())
}

/// One row per group. The counts of a metric partition its population, and
/// what lies outside the population is named apart from it. Rule:
/// docs/formats.md `count_partitions`.
///
/// Counts come from `daily_counts`, and with a program from
/// `daily_program_counts` too, for the whole UTC days inside the window, and
/// from the events themselves for the part of a day at either edge. Rule:
/// docs/formats.md `daily_counts`.
pub fn count(
    db: &Connection,
    metric: Metric,
    by: &[By],
    program: Option<&str>,
    filters: &Filters,
) -> Result<Vec<Json>> {
    check(metric, by, program, filters)?;
    let Some((kind, fields)) = kind_and_fields(metric, program.is_some()) else {
        return count_records(db, metric, by, filters);
    };
    let (whole_days, edges) = days_and_edges(filters);
    // The program's rollup follows every event's, and its columns are
    // prefixed `program_`.
    let rollups: Vec<(&Rollup, Option<&str>)> = std::iter::once((&DAILY_COUNTS, None))
        .chain(program.map(|p| (&PROGRAM_COUNTS, Some(p))))
        .collect();
    let mut parts = Vec::new();
    let mut args = Vec::new();
    for (i, &(rollup, program)) in rollups.iter().enumerate() {
        // Each part has every rollup's counters, zero for the others'.
        let columns = rollups
            .iter()
            .enumerate()
            .flat_map(|(j, (other, _))| {
                other.counters.iter().map(move |c| {
                    let prefix = if j == 0 { "" } else { "program_" };
                    let value = if i == j { c } else { "0" };
                    format!("{value} AS {prefix}{c}")
                })
            })
            .collect::<Vec<_>>()
            .join(",");
        if let Some((from, to)) = whole_days {
            let mut days = vec!["kind=?".to_owned()];
            args.push(Value::Text(kind.into()));
            if program.is_none() {
                days.push("canonical=1".into());
            }
            if let Some(program) = program {
                days.push("program=?".into());
                args.push(Value::Text(program.into()));
            }
            for (op, day) in [(">=", from), ("<", to)] {
                if let Some(day) = day {
                    days.push(format!("day{op}?"));
                    args.push(Value::Text(day.to_string()));
                }
            }
            parts.push(format!(
                "SELECT transcript_id,day,role,model,{columns} FROM {} WHERE {}",
                rollup.table,
                days.join(" AND ")
            ));
        }
        for (since, until) in &edges {
            let mut selection = vec!["e.kind=?".to_owned(), "e.canonical=1".to_owned()];
            args.push(Value::Text(kind.into()));
            if let Some(program) = program {
                selection.push("c.program=?".into());
                args.push(Value::Text(program.into()));
            }
            for (op, value) in [(">=", since), ("<", until)] {
                if let Some(value) = value {
                    selection.push(format!("e.ts{op}?"));
                    args.push(Value::Text(value.clone()));
                }
            }
            parts.push(format!(
                "SELECT transcript_id,day,role,model,{columns} FROM ({})",
                rollup.grouped(&selection.join(" AND "))
            ));
        }
    }
    let (sessions, session_args) = filters.session_sql(db)?;
    args.extend(session_args);
    let mut conditions = vec![sessions];
    if let Some(role) = filters.role {
        conditions.push("x.role=?".into());
        args.push(Value::Text(name(role)));
    }
    if let Metric::Commands = metric {
        // A group exists where a shell call does, as in a join with
        // `commands`, and every row of a program is one.
        conditions.push(if program.is_some() {
            "(x.shell_calls>0 OR x.program_events>0)".into()
        } else {
            "x.shell_calls>0".into()
        });
    }
    let from = format!(
        "({}) x JOIN transcripts s ON s.id=x.transcript_id WHERE {}",
        parts.join(" UNION ALL "),
        conditions.join(" AND ")
    );
    grouped(db, metric, by, program, &fields, &from, args)
}

/// The kind of event a metric counts and the fields it reports, with or without
/// `--program`, or None for the metrics `count_records` sums.
fn kind_and_fields(
    metric: Metric,
    program: bool,
) -> Option<(&'static str, Vec<(&'static str, &'static str)>)> {
    // Columns named `program_*` are the program's rows; the others, every
    // event's.
    let (kind, mut fields) = match (metric, program) {
        (Metric::Commands, _) => (
            "tool_call",
            vec![
                ("sites", "sum(x.sites)"),
                ("sites_without_program", "sum(x.sites_without_program)"),
                ("unparsed_calls", "sum(x.unparsed_calls)"),
            ],
        ),
        (Metric::Failures, false) => (
            "tool_call",
            vec![
                ("calls", "sum(x.events)"),
                ("failed", "sum(x.failed)"),
                ("succeeded", "sum(x.succeeded)"),
                ("outcome_unknown", "sum(x.events-x.failed-x.succeeded)"),
            ],
        ),
        (Metric::Failures, true) => (
            "tool_call",
            vec![
                ("calls", "sum(x.program_events)"),
                ("failed", "sum(x.program_failed)"),
                ("succeeded", "sum(x.program_succeeded)"),
                (
                    "outcome_unknown",
                    "sum(x.program_events-x.program_failed-x.program_succeeded)",
                ),
            ],
        ),
        (Metric::Denials, false) => (
            "tool_result",
            vec![
                ("results", "sum(x.events)"),
                ("denied", "sum(x.denied)"),
                ("denied_reason_unknown", "sum(x.denied_reason_unknown)"),
            ],
        ),
        (Metric::Denials, true) => (
            "tool_result",
            vec![
                ("results", "sum(x.program_events)"),
                ("denied", "sum(x.program_denied)"),
                (
                    "denied_reason_unknown",
                    "sum(x.program_denied_reason_unknown)",
                ),
            ],
        ),
        (Metric::Usage | Metric::Compactions, _) => return None,
    };
    // Events whose program is unknown, less those that also name the program.
    let unresolved = "sum(x.unresolved_program-x.program_unresolved_program)";
    if program {
        fields.push(match metric {
            Metric::Commands => ("matching_sites", "sum(x.program_matching_sites)"),
            Metric::Failures => ("calls_with_unresolved_program", unresolved),
            Metric::Denials => ("results_with_unresolved_program", unresolved),
            Metric::Usage | Metric::Compactions => unreachable!("check refuses --program"),
        });
    }
    Some((kind, fields))
}

/// A range from its first value up to, but not including, its second; a
/// missing end leaves that side open.
type Bounds<T> = (Option<T>, Option<T>);

/// The whole UTC days inside the window, which `daily_counts` answers, and the
/// parts of a day at either edge as timestamp ranges, which the events answer.
/// Rule: docs/formats.md `daily_counts_window`.
fn days_and_edges(filters: &Filters) -> (Option<Bounds<Date>>, Vec<Bounds<String>>) {
    // Whole days run from the first midnight at or after --since to the last
    // at or before --until; a bound already at midnight leaves an empty edge.
    let whole_from = filters.since.map(|t| {
        let since = Offset::UTC.to_datetime(t);
        if since.time() == Time::midnight() {
            since.date()
        } else {
            since.date().saturating_add(1.day())
        }
    });
    let whole_to = filters.until.map(|t| Offset::UTC.to_datetime(t).date());
    let stamp = |day: Date| format!("{day}T00:00:00.000Z");
    let mut whole_days = None;
    let mut edges = Vec::new();
    if let (Some(from), Some(to)) = (whole_from, whole_to)
        && from >= to
    {
        edges.push((filters.since(), filters.until()));
    } else {
        whole_days = Some((whole_from, whole_to));
        if let (Some(since), Some(from)) = (filters.since(), whole_from) {
            edges.push((Some(since), Some(stamp(from))));
        }
        if let (Some(until), Some(to)) = (filters.until(), whole_to) {
            edges.push((Some(stamp(to)), Some(until)));
        }
    }
    (whole_days, edges)
}

/// `count usage` and `count compactions`, summed over the public views. A
/// request counts once, under its own model; its tokens count per pass, under
/// the pass's model. Rule: docs/formats.md `count_usage`.
fn count_records(
    db: &Connection,
    metric: Metric,
    by: &[By],
    filters: &Filters,
) -> Result<Vec<Json>> {
    let (window, window_args) = filters.event_sql();
    let tokens = [
        "uncached_input_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "cache_write_5m_tokens",
        "cache_write_1h_tokens",
        "output_tokens",
        "reasoning_tokens",
    ];
    let (source, fields, mut args): (String, Vec<(String, String)>, Vec<Value>) = match metric {
        Metric::Usage => {
            // A request counts on the pass row that is the request itself, or
            // on a row of its own when its record lists passes, so that the
            // sort reads one row per pass rather than one more per request.
            let nulls = tokens.map(|t| format!("NULL AS {t}")).join(",");
            let source = format!(
                "SELECT transcript_id,substr(ts,1,10) AS day,model,kind IS NULL AS requests,1 AS passes,{} FROM request_passes e WHERE {window}
                 UNION ALL SELECT transcript_id,substr(ts,1,10),model,1,0,{nulls} FROM requests e WHERE {window}
                  AND EXISTS(SELECT 1 FROM pass_rows p WHERE p.request_id=e.request_id)",
                tokens.join(",")
            );
            let mut fields = vec![
                ("requests".to_owned(), "sum(x.requests)".to_owned()),
                ("passes".to_owned(), "sum(x.passes)".to_owned()),
            ];
            fields.extend(tokens.map(|t| (t.to_owned(), format!("sum(x.{t})"))));
            // Uncached input and output are recorded by every pass.
            fields.extend(
                tokens
                    .iter()
                    .filter(|t| !matches!(**t, "uncached_input_tokens" | "output_tokens"))
                    .map(|t| (format!("{t}_recorded"), format!("count(x.{t})"))),
            );
            let args = window_args.iter().chain(&window_args).cloned().collect();
            (source, fields, args)
        }
        Metric::Compactions => (
            format!(
                "SELECT transcript_id,substr(ts,1,10) AS day,model,trigger,tokens_before,tokens_after FROM compactions e WHERE {window}"
            ),
            [
                ("compactions", "count(*)"),
                ("auto", "sum(x.trigger='auto')"),
                ("manual", "sum(x.trigger='manual')"),
                ("trigger_unknown", "sum(x.trigger='unknown')"),
                ("tokens_before", "sum(x.tokens_before)"),
                ("tokens_before_recorded", "count(x.tokens_before)"),
                ("tokens_after", "sum(x.tokens_after)"),
                ("tokens_after_recorded", "count(x.tokens_after)"),
            ]
            .map(|(field, sql)| (field.to_owned(), sql.to_owned()))
            .into(),
            window_args,
        ),
        Metric::Commands | Metric::Failures | Metric::Denials => {
            unreachable!("counted from the rollups")
        }
    };
    let (sessions, session_args) = filters.session_sql(db)?;
    args.extend(session_args);
    // The records drive the join: joined freely, SQLite indexed the whole
    // union to probe it per session. Rule: docs/formats.md `usage_count_work`.
    let from =
        format!("({source}) x CROSS JOIN transcripts s ON s.id=x.transcript_id WHERE {sessions}");
    grouped(db, metric, by, None, &fields, &from, args)
}

/// One record per group of the rows `x` and their transcripts `s` that `from`
/// selects, with each field summed over the group.
fn grouped<F: AsRef<str>, S: AsRef<str>>(
    db: &Connection,
    metric: Metric,
    by: &[By],
    program: Option<&str>,
    fields: &[(F, S)],
    from: &str,
    args: Vec<Value>,
) -> Result<Vec<Json>> {
    let keys: Vec<String> = by.iter().map(|&key| name(key)).collect();
    let expressions: Vec<&str> = by
        .iter()
        .map(|key| match key {
            By::Agent => "s.agent",
            By::Model => "coalesce(x.model,'unknown')",
            By::Role => "x.role",
            By::Week => "coalesce(strftime('%G-W%V',x.day),'unknown')",
            By::SessionKind => "s.session_kind",
        })
        .collect();
    let group = if expressions.is_empty() {
        String::new()
    } else {
        format!(
            " GROUP BY {} ORDER BY {}",
            expressions.join(","),
            expressions.join(",")
        )
    };
    let columns = expressions
        .iter()
        .map(|e| (*e).to_owned())
        .chain(
            fields
                .iter()
                .map(|(_, sql)| format!("coalesce({},0)", sql.as_ref())),
        )
        .collect::<Vec<_>>()
        .join(",");
    let values = db
        .prepare(&format!("SELECT {columns} FROM {from}{group}"))?
        .query_map(rusqlite::params_from_iter(args), |r| {
            let mut obj = serde_json::Map::new();
            for (i, key) in keys.iter().enumerate() {
                obj.insert(key.clone(), json!(r.get::<_, String>(i)?));
            }
            obj.insert("metric".into(), json!(name(metric)));
            if let Some(program) = program {
                obj.insert("program".into(), json!(program));
            }
            for (i, (field, _)) in fields.iter().enumerate() {
                obj.insert(
                    field.as_ref().into(),
                    json!(r.get::<_, i64>(keys.len() + i)?),
                );
            }
            Ok(Json::Object(obj))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(values)
}

/// Each count is named after the population it counts, so that a reader can
/// compare it with the population it belongs to. Event counts come from
/// `daily_counts`.
pub fn doctor(db: &Connection) -> Result<Json> {
    let scalar = |sql: &str| -> Result<i64> { Ok(db.query_row(sql, [], |r| r.get(0))?) };
    Ok(json!({
        "files": scalar("SELECT count(*) FROM files")?,
        "incomplete_files": scalar("SELECT count(*) FROM files WHERE status!='ready'")?,
        "parse_errors": scalar("SELECT coalesce(sum(parse_errors),0)+(SELECT coalesce(sum(parse_errors),0) FROM transcripts) FROM files")?,
        "records": scalar("SELECT coalesce(sum(records_indexed),0) FROM files")?,
        "sessions": scalar("SELECT count(*) FROM sessions")?,
        "sessions_with_unknown_kind": scalar("SELECT count(*) FROM sessions WHERE session_kind='unknown'")?,
        "events": scalar("SELECT coalesce(sum(events),0) FROM daily_counts")?,
        "canonical_events": scalar("SELECT coalesce(sum(events),0) FROM daily_counts WHERE canonical=1")?,
        "tool_events": scalar("SELECT coalesce(sum(events),0) FROM daily_counts WHERE kind IN ('tool_call','server_tool_call','tool_result')")?,
        "tool_events_without_model": scalar("SELECT coalesce(sum(events),0) FROM daily_counts WHERE kind IN ('tool_call','server_tool_call','tool_result') AND model IS NULL")?,
        "shell_calls": scalar("SELECT coalesce(sum(shell_calls),0) FROM daily_counts")?,
        "shell_calls_unparsed": scalar("SELECT coalesce(sum(unparsed_calls),0) FROM daily_counts")?,
        "denials": scalar("SELECT coalesce(sum(denial_rows),0) FROM daily_counts")?,
        "denials_with_unknown_reason": scalar("SELECT coalesce(sum(denial_rows_reason_unknown),0) FROM daily_counts")?,
    }))
}

pub fn sql(db: &mut Connection, sql: &str, bind_session: Option<&str>) -> Result<Vec<Json>> {
    // Rule: docs/formats.md `sql_fts_query`.
    db.create_scalar_function(
        "fts_query",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            fts_query(&ctx.get::<String>(0)?)
                .map_err(|e| rusqlite::Error::UserFunctionError(e.into()))
        },
    )?;
    db.execute_batch("PRAGMA query_only=ON;")?;
    let deadline = Instant::now() + crate::BUDGET;
    let substituted = std::cell::Cell::new(false);
    let work = std::cell::Cell::new(None);
    let result = with_deadline(db, deadline, |db| {
        let mut batch = rusqlite::Batch::new(db, sql);
        let stmt = batch.next()?.ok_or_else(|| anyhow::anyhow!("empty SQL"))?;
        anyhow::ensure!(batch.next()?.is_none(), "sql accepts exactly one statement");
        anyhow::ensure!(stmt.readonly(), "sql accepts one read-only SELECT");
        let first = sql
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        anyhow::ensure!(
            first == "SELECT" || first == "WITH",
            "sql accepts one read-only SELECT"
        );
        let names = stmt
            .column_names()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        anyhow::ensure!(
            names.iter().collect::<std::collections::HashSet<_>>().len() == names.len(),
            "duplicate SQL column names; alias each column uniquely"
        );
        // Rule: docs/formats.md `bare_rows`.
        anyhow::ensure!(
            !names.iter().any(|name| name == "sessidx"),
            "a column named sessidx could be taken for a status record; alias it to another name"
        );
        let params = bind(db, &stmt, bind_session)?;
        // Rule: docs/formats.md `sql_join_views`.
        let mut stmt = if join_views::substitute(db, sql)? {
            substituted.set(true);
            db.prepare(sql)?
        } else {
            stmt
        };
        let mut result = Vec::new();
        let collected = collect(&mut stmt, params, &names, deadline, &mut result);
        work.set(Some(sql_timeout::Work::of(&stmt)));
        Ok(collected?.then_some(result))
    });
    let outcome = match result {
        Ok(Some(Some(rows))) => Ok(rows),
        Ok(_) => Err(anyhow::anyhow!(
            "{}",
            timeout(db, sql, work.get().unwrap_or_default())
        )),
        Err(e) => Err(with_sql_hint(db, e)),
    };
    if substituted.get() {
        join_views::restore(db)?;
    }
    db.execute_batch("PRAGMA query_only=OFF;")?;
    outcome
}

/// The values of `stmt`'s parameters in their order: `:session_id` and
/// `:transcript_id` of the session `--bind-session` names. Rule:
/// docs/formats.md `sql_bind_session`.
fn bind(db: &Connection, stmt: &rusqlite::Statement, selector: Option<&str>) -> Result<Vec<Value>> {
    let names: Vec<&str> = (1..=stmt.parameter_count())
        .map(|i| stmt.parameter_name(i).unwrap_or("?"))
        .collect();
    let known = |name: &&str| matches!(*name, ":session_id" | ":transcript_id");
    anyhow::ensure!(
        names.iter().all(known) && names.is_empty() == selector.is_none(),
        "use --bind-session ID with :transcript_id or :session_id in the statement, as in WHERE transcript_id = :transcript_id, or omit both. No other SQL parameters are supported"
    );
    let Some(selector) = selector else {
        return Ok(Vec::new());
    };
    let (session_id, transcript) = session_binding(db, selector)?;
    let transcript = if names.contains(&":transcript_id") {
        Some(transcript?)
    } else {
        None
    };
    Ok(names
        .into_iter()
        .map(|name| match (name, transcript) {
            (":transcript_id", Some(id)) => Value::Integer(id),
            _ => Value::Text(session_id.clone()),
        })
        .collect())
}

/// Reads `stmt`'s rows into `result` as JSON objects named by `names`, and
/// returns whether it read them all before `deadline`.
fn collect(
    stmt: &mut rusqlite::Statement,
    params: Vec<Value>,
    names: &[String],
    deadline: Instant,
    result: &mut Vec<Json>,
) -> Result<bool> {
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    while let Some(row) = rows.next()? {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        anyhow::ensure!(
            result.len() < 10_000,
            "SQL result exceeded 10000 rows; add LIMIT or narrower predicates"
        );
        let mut obj = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Null => Json::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(v) => json!(String::from_utf8_lossy(v)),
                ValueRef::Blob(_) => json!("[blob omitted]"),
            };
            obj.insert(name.clone(), value);
        }
        result.push(Json::Object(obj));
    }
    Ok(true)
}

/// The relations `sql` documents for callers (`docs/cli.md`); the other
/// tables and views are index storage.
pub const RELATIONS: [&str; 9] = [
    "sessions",
    "events",
    "commands",
    "denials",
    "requests",
    "request_passes",
    "request_errors",
    "compactions",
    "typed_commands",
];

/// Rules: docs/formats.md `sql_json_path` and `sql_missing_name`.
fn with_sql_hint(db: &Connection, error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    if message.starts_with("bad JSON path: ") {
        return ErrorText::new(&message)
            .and(". JSON paths start with `$`. In double-quoted SQL, bash and zsh expand `$[1]` to `1`. For the second command word, use `argv_json ->> 1`.")
            .into();
    }
    let unknown_name = [
        "no such column: ",
        "no such table: ",
        "cannot join using column ",
    ];
    if !unknown_name.iter().any(|start| message.starts_with(start)) {
        return error;
    }
    let listed: Vec<String> = RELATIONS
        .into_iter()
        .filter_map(|relation| {
            let columns: Vec<String> = db
                .prepare("SELECT name FROM pragma_table_info(?1)")
                .and_then(|mut stmt| stmt.query_map([relation], |r| r.get(0))?.collect())
                .ok()?;
            Some(format!("{relation}({})", columns.join(", ")))
        })
        .collect();
    let relations = format!(
        ". The relations and their columns: {}; fts(text) for MATCH. If a skill taught you this name, it is older than this binary: run `sessidx skill show sql`",
        listed.join("; ")
    );
    ErrorText::new(&message).and(&relations).into()
}

/// Upper bounds on the timeout plan text so a large query plan stays readable
/// inside a single `end.error` string.
const MAX_PLAN_STEPS: usize = 12;
const MAX_PLAN_BYTES: usize = 512;

/// The error of a query that ran out of time: the causes its plan and its
/// counters support (rule `sql_timeout_cause`), and the plan, because the
/// caller cannot run `EXPLAIN` itself and without the plan it can only guess
/// which step to narrow. The plan is bounded so a complex query cannot turn
/// the error into pages. Rule: docs/formats.md `sql_deadline`.
fn timeout(db: &Connection, sql: &str, work: sql_timeout::Work) -> String {
    let steps = join_views::query_plan(db, sql).unwrap_or_default();
    let causes = sql_timeout::causes(&steps, work);
    let mut error = if causes.is_empty() {
        "SQL exceeded two seconds, and neither its plan nor SQLite's counters single out a step; narrow it by `ts`, `transcript_id`, or `session_id`, or aggregate fewer rows".to_owned()
    } else {
        let numbered: Vec<String> = causes
            .iter()
            .enumerate()
            .map(|(i, cause)| format!("({}) {cause}", i + 1))
            .collect();
        format!(
            "SQL exceeded two seconds. Causes, strongest first: {}",
            numbered.join("; ")
        )
    };
    // Rule: docs/formats.md `index_compaction`.
    if compaction_due(db).unwrap_or(false) {
        error.push_str(&format!(
            ". Also, {COMPACT}, and try again before changing the query"
        ));
    }
    if steps.is_empty() {
        return error;
    }
    let steps: Vec<String> = steps.into_iter().map(|step| step.detail).collect();
    let truncated_steps = steps.len() > MAX_PLAN_STEPS;
    let joined = steps
        .iter()
        .take(MAX_PLAN_STEPS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    let summary = if joined.len() > MAX_PLAN_BYTES {
        let cut = joined.floor_char_boundary(MAX_PLAN_BYTES);
        format!("{}…", &joined[..cut])
    } else if truncated_steps {
        format!("{joined}; … ({} steps total)", steps.len())
    } else {
        joined
    };
    error.push_str(&format!(
        ". Plan, outermost step first, where SCAN reads a whole table or index: {summary}"
    ));
    error
}
