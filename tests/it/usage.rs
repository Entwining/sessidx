use crate::common::indexed_files;
use rusqlite::types::Value;
use sessidx::adapters::{CLAUDE, CODEX, PI};
use sessidx::discovery::RootKind;
use sessidx::{
    counting::{self, By, Metric},
    discovery::Root,
    query::Filters,
    store::Store,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// The rows of a query as text, one cell after another.
fn rows(store: &Store, sql: &str) -> Vec<String> {
    let mut stmt = store.db.prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| {
        Ok((0..n)
            .map(|i| match r.get::<_, Value>(i).unwrap() {
                Value::Null => "-".to_owned(),
                Value::Integer(v) => v.to_string(),
                Value::Text(v) => v,
                v => format!("{v:?}"),
            })
            .collect::<Vec<_>>()
            .join(" "))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn claude() -> (tempfile::TempDir, Store, Vec<sessidx::discovery::Root>) {
    indexed_files(
        &CLAUDE,
        &[(
            "usage-claude",
            include_str!("../fixtures/usage-claude.jsonl"),
        )],
    )
}

// Rules: claude_request_usage, claude_usage_passes, request_route
#[test]
fn claude_requests_take_their_final_record_and_list_passes() {
    let (_dir, store, _) = claude();
    // The finished record of `msg_a`, not its first nor the larger value of
    // each counter, and the last of `msg_e`, which no record finishes; the
    // synthetic placeholder is no request. A message ID's prefix is its
    // route, the Vertex one's included.
    assert_eq!(
        rows(
            &store,
            "SELECT line_no,model,uncached_input_tokens,cache_read_tokens,cache_write_tokens,cache_write_5m_tokens,cache_write_1h_tokens,output_tokens,reasoning_tokens,route,route_source FROM requests ORDER BY line_no"
        ),
        [
            "3 claude-model 3 100 50 30 10 40 12 msg message.id",
            "4 claude-model 5 10 0 - - 7 - msg message.id",
            "5 gateway/other-model 2 - - - - 3 - gen message.id",
            "10 claude-model 1 - - - - 6 - msg message.id",
            "11 claude-model 2 - - - - 4 - msg message.id",
            "13 claude-model 1 - - - - 8 - msg_vrtx message.id",
        ]
    );
    assert_eq!(
        rows(&store, "SELECT count(*) FROM request_rows"),
        ["8"],
        "every record of a message keeps its request row"
    );
    // A pass without a model is the executor's, and its tokens are its own,
    // not the request's; a single pass, or a pass list with a pass that does
    // not parse, is the request.
    assert_eq!(
        rows(
            &store,
            "SELECT r.line_no,p.pass,p.kind,p.model,p.uncached_input_tokens,p.cache_read_tokens,p.cache_write_tokens,p.cache_write_5m_tokens,p.cache_write_1h_tokens,p.output_tokens,p.reasoning_tokens,p.route FROM request_passes p JOIN requests r ON r.request_id=p.request_id ORDER BY 1,2"
        ),
        [
            "3 0 - claude-model 3 100 50 30 10 40 12 msg",
            "4 0 message claude-model 4 10 6 4 2 5 - msg",
            "4 1 advisor_message advisor-model 30 0 0 - - 9 - msg",
            "4 2 message claude-model 1 0 0 - - 2 - msg",
            "5 0 - gateway/other-model 2 - - - - 3 - gen",
            "10 0 - claude-model 1 - - - - 6 - msg",
            "11 0 - claude-model 2 - - - - 4 - msg",
            "13 0 - claude-model 1 - - - - 8 - msg_vrtx",
        ]
    );
}

// Rules: usage_columns, codex_usage_record, codex_token_count_request
#[test]
fn codex_requests_come_from_records_or_moved_totals() {
    let (_dir, store, _) = indexed_files(
        &CODEX,
        &[("usage-codex", include_str!("../fixtures/usage-codex.jsonl"))],
    );
    // Moved running totals before the first record, then one request per
    // record; a repeated total, an empty one, and a total after the first
    // record are not requests. A compaction's embedded record is one more
    // record of its response, `resp-2`'s later one and `resp-3`'s only one.
    // Each is sent to the provider the rollout's header names.
    assert_eq!(
        rows(
            &store,
            "SELECT line_no,model,uncached_input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,reasoning_tokens,route,route_source FROM requests ORDER BY line_no"
        ),
        [
            "4 gpt-model 60 20 - 20 5 synthetic-provider session_meta.model_provider",
            "6 gpt-model 10 30 - 10 0 synthetic-provider session_meta.model_provider",
            "7 gpt-model 90 100 10 30 10 synthetic-provider session_meta.model_provider",
            "10 gpt-model 50 250 0 5 0 synthetic-provider session_meta.model_provider",
            "12 gpt-model 30 40 - 6 2 synthetic-provider session_meta.model_provider",
        ]
    );
    // A rollout that continues a compacted thread starts with the record its
    // compaction embeds, and its next moved total is still a request; a
    // header copied later names another rollout's provider.
    let (_dir, store, _) = indexed_files(
        &CODEX,
        &[(
            "usage-continued",
            concat!(
                r#"{"type":"session_meta","timestamp":"2026-10-06T00:00:00Z","payload":{"id":"codex-continued","source":"cli","model_provider":"synthetic-provider"}}"#,
                "\n",
                r#"{"type":"compacted","timestamp":"2026-10-06T00:00:01Z","payload":{"message":"synthetic summary","replacement_history":[],"compaction_response_id":"resp-c","latest_token_usage_record":{"response_id":"resp-c","usage":{"input_tokens":40,"cached_input_tokens":10,"output_tokens":4}}}}"#,
                "\n",
                r#"{"type":"session_meta","timestamp":"2026-10-06T00:00:02Z","payload":{"id":"codex-parent","source":"cli","model_provider":"other-provider"}}"#,
                "\n",
                r#"{"type":"event_msg","timestamp":"2026-10-06T00:00:03Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":60},"last_token_usage":{"input_tokens":50,"cached_input_tokens":0,"output_tokens":10}}}}"#,
                "\n",
                r#"{"type":"token_usage_record","timestamp":"2026-10-06T00:00:04Z","payload":{"response_id":"resp-d","usage":{"input_tokens":70,"cached_input_tokens":60,"output_tokens":3}}}"#,
                "\n",
            ),
        )],
    );
    assert_eq!(
        rows(
            &store,
            "SELECT line_no,uncached_input_tokens,cache_read_tokens,output_tokens,route FROM requests ORDER BY line_no"
        ),
        [
            "2 30 10 4 synthetic-provider",
            "4 50 0 10 synthetic-provider",
            "5 10 60 3 synthetic-provider",
        ]
    );
}

// Rules: pi_request_usage
#[test]
fn pi_entries_are_requests_and_cache_warm_is_not() {
    let (_dir, store, _) = indexed_files(
        &PI,
        &[("usage-pi", include_str!("../fixtures/usage-pi.jsonl"))],
    );
    // Errored and aborted attempts record zeros; reasoning above output is
    // kept as stated. A route is the entry's own provider, not the model
    // change's.
    assert_eq!(
        rows(
            &store,
            "SELECT line_no,model,uncached_input_tokens,cache_read_tokens,cache_write_tokens,cache_write_5m_tokens,cache_write_1h_tokens,output_tokens,reasoning_tokens,route,route_source FROM requests ORDER BY line_no"
        ),
        [
            "3 pi-model 10 100 20 - 20 4 3 synthetic-provider message.provider",
            "4 pi-model 0 0 0 - - 0 - synthetic-provider message.provider",
            "5 pi-model 1 0 0 - - 3 9 - -",
            "8 pi-model 0 0 0 - - 0 - synthetic-provider message.provider",
        ]
    );
}

// Rules: codex_compaction_request, compaction_records
#[test]
fn compactions_count_once_with_their_trigger_and_sizes() {
    let claude = include_str!("../fixtures/usage-claude.jsonl");
    // A resumed transcript copies the boundaries it continues from; another
    // system record is no compaction.
    let copied: String = claude
        .lines()
        .filter(|l| l.contains("compact_boundary"))
        .map(|l| {
            l.replace(
                "\"sessionId\":\"usage-claude\"",
                "\"sessionId\":\"usage-resumed\"",
            ) + "\n"
        })
        .collect();
    let (_dir, store, _) = indexed_files(
        &CLAUDE,
        &[("usage-claude", claude), ("usage-resumed", &copied)],
    );
    assert_eq!(
        rows(
            &store,
            "SELECT trigger,tokens_before,tokens_after,model FROM compactions ORDER BY line_no"
        ),
        [
            "auto 150000 20000 gateway/other-model",
            "manual 90000 - gateway/other-model"
        ]
    );
    let codex = include_str!("../fixtures/usage-codex.jsonl");
    let window = codex.lines().find(|l| l.contains("window-1")).unwrap();
    let (_dir, store, _) = indexed_files(
        &CODEX,
        &[
            ("usage-codex", codex),
            (
                "usage-fork",
                &format!(
                    "{}\n{window}\n{}\n",
                    r#"{"type":"session_meta","timestamp":"2026-10-06T00:00:00Z","payload":{"id":"codex-fork","source":"cli"}}"#,
                    r#"{"type":"compacted","timestamp":"2026-10-06T00:00:01Z","payload":{"message":"synthetic summary","replacement_history":[],"window_id":"window-2","compaction_response_id":"resp-1"}}"#
                ),
            ),
        ],
    );
    // The window ID dedupes the copy; a compaction item is not another one.
    // A compaction names the request that wrote it, recorded on its own line
    // or in another rollout.
    assert_eq!(
        rows(
            &store,
            "SELECT c.path LIKE '%fork%',c.line_no,c.trigger,c.tokens_before,r.path LIKE '%fork%',r.line_no FROM compactions c LEFT JOIN requests r ON r.request_id=c.request_id ORDER BY c.path,c.line_no"
        ),
        [
            "0 10 unknown - 0 10",
            "0 12 unknown - 0 12",
            "1 3 unknown - 0 7"
        ]
    );
    let (_dir, store, _) = indexed_files(
        &PI,
        &[("usage-pi", include_str!("../fixtures/usage-pi.jsonl"))],
    );
    assert_eq!(
        rows(
            &store,
            "SELECT trigger,tokens_before,tokens_after FROM compactions"
        ),
        ["unknown 120000 -"]
    );
}

// Rules: count_usage
#[test]
fn usage_counts_equal_the_public_views() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("index.db")).unwrap();
    let roots: Vec<Root> = [
        (
            &CLAUDE,
            "usage-claude",
            include_str!("../fixtures/usage-claude.jsonl"),
        ),
        (
            &CODEX,
            "usage-codex",
            include_str!("../fixtures/usage-codex.jsonl"),
        ),
        (&PI, "usage-pi", include_str!("../fixtures/usage-pi.jsonl")),
    ]
    .into_iter()
    .map(|(agent, name, content)| {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(format!("{name}.jsonl")), content).unwrap();
        Root {
            source: RootKind::Agent(agent),
            path,
        }
    })
    .collect();
    store.refresh(&roots, false, None).unwrap();
    let count = |metric: Metric, filters: &Filters| -> Vec<serde_json::Value> {
        counting::count(&store.db, metric, &metric.default_by(), None, filters)
            .unwrap()
            .into_iter()
            .map(|mut row| {
                row.as_object_mut().unwrap().remove("metric");
                row
            })
            .collect()
    };
    let grouped = |fields: &str, records: &str| -> Vec<serde_json::Value> {
        rows(
            &store,
            &format!(
                "SELECT json_object('agent',agent,'model',m,'week',w,{fields})
                 FROM (SELECT *,coalesce(model,'unknown') AS m,coalesce(strftime('%G-W%V',substr(ts,1,10)),'unknown') AS w FROM ({records}))
                 GROUP BY agent,m,w ORDER BY agent,m,w"
            ),
        )
        .iter()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect()
    };
    for (filters, window) in [
        (Filters::default(), "1=1"),
        (
            Filters {
                since: Some("2026-10-05T00:00:03Z".parse().unwrap()),
                until: Some("2026-10-06T00:00:03Z".parse().unwrap()),
                ..Filters::default()
            },
            "ts>='2026-10-05T00:00:03.000Z' AND ts<'2026-10-06T00:00:03.000Z'",
        ),
    ] {
        // Requests under their model, and tokens under each pass's, grouped as
        // the counts are by default.
        assert_eq!(
            count(Metric::Usage, &filters),
            grouped(
                "'requests',sum(requests),'passes',sum(passes),
                 'uncached_input_tokens',coalesce(sum(uncached_input_tokens),0),'cache_read_tokens',coalesce(sum(cache_read_tokens),0),'cache_write_tokens',coalesce(sum(cache_write_tokens),0),
                 'cache_write_5m_tokens',coalesce(sum(cache_write_5m_tokens),0),'cache_write_1h_tokens',coalesce(sum(cache_write_1h_tokens),0),
                 'output_tokens',coalesce(sum(output_tokens),0),'reasoning_tokens',coalesce(sum(reasoning_tokens),0),
                 'cache_read_tokens_recorded',count(cache_read_tokens),'cache_write_tokens_recorded',count(cache_write_tokens),
                 'cache_write_5m_tokens_recorded',count(cache_write_5m_tokens),'cache_write_1h_tokens_recorded',count(cache_write_1h_tokens),
                 'reasoning_tokens_recorded',count(reasoning_tokens)",
                &format!(
                    "SELECT agent,model,ts,1 AS requests,0 AS passes,NULL AS uncached_input_tokens,NULL AS cache_read_tokens,NULL AS cache_write_tokens,NULL AS cache_write_5m_tokens,
                      NULL AS cache_write_1h_tokens,NULL AS output_tokens,NULL AS reasoning_tokens FROM requests WHERE {window}
                     UNION ALL SELECT agent,model,ts,0,1,uncached_input_tokens,cache_read_tokens,cache_write_tokens,cache_write_5m_tokens,cache_write_1h_tokens,output_tokens,reasoning_tokens FROM request_passes WHERE {window}"
                )
            ),
            "{window}"
        );
        assert_eq!(
            count(Metric::Compactions, &filters),
            grouped(
                "'compactions',count(*),'auto',sum(trigger='auto'),'manual',sum(trigger='manual'),'trigger_unknown',sum(trigger='unknown'),
                 'tokens_before',coalesce(sum(tokens_before),0),'tokens_before_recorded',count(tokens_before),
                 'tokens_after',coalesce(sum(tokens_after),0),'tokens_after_recorded',count(tokens_after)",
                &format!("SELECT * FROM compactions WHERE {window}")
            ),
            "{window}"
        );
    }
    // The CLI checks before refreshing; the library refuses on its own too.
    assert!(
        counting::count(
            &store.db,
            Metric::Usage,
            &[By::Role],
            None,
            &Filters::default()
        )
        .is_err()
    );
}

// Rules: usage_count_work
#[test]
fn usage_count_work_follows_its_records() {
    let (_dir, mut store, _) = indexed_files(
        &CLAUDE,
        &[
            (
                "usage-claude",
                include_str!("../fixtures/usage-claude.jsonl"),
            ),
            (
                "usage-other",
                concat!(
                    r#"{"type":"user","uuid":"o1","sessionId":"usage-other","timestamp":"2026-10-05T00:00:00Z","message":{"role":"user","content":"start"}}"#,
                    "\n"
                ),
            ),
        ],
    );
    // Earlier events of another session, each a request, outside the window.
    store.db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<200000) INSERT INTO event_rows(transcript_id,line_no,ordinal,ts,role,kind,ok_source,canonical) SELECT r.transcript_id,n.i+100,0,'2020-01-01T00:00:00.000Z',r.role,r.kind,r.ok_source,1 FROM n JOIN event_rows r ON r.id=(SELECT min(e.id) FROM event_rows e JOIN transcripts t ON t.id=e.transcript_id WHERE t.session_id='usage-other');
     INSERT INTO request_rows(transcript_id,line_no,ts,model,canonical,finished,uncached_input_tokens,output_tokens) SELECT transcript_id,line_no,ts,'old-model',1,1,1,1 FROM event_rows WHERE line_no>100;").unwrap();
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = steps.clone();
    store
        .db
        .progress_handler(
            100,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    let work = |metric, by: &[By], filters: &Filters| {
        steps.store(0, Ordering::Relaxed);
        let rows = counting::count(&store.db, metric, by, None, filters).unwrap();
        (rows, steps.load(Ordering::Relaxed))
    };
    let window = Filters {
        since: Some("2026-10-01T00:00:00Z".parse().unwrap()),
        ..Filters::default()
    };
    let (rows, windowed) = work(Metric::Usage, &[By::Model], &window);
    assert!(rows.iter().all(|row| row["model"] != "old-model"));
    assert!(windowed < 100, "{windowed} progress steps");
    let session = Filters {
        session: Some("usage-claude".into()),
        ..Filters::default()
    };
    let (rows, narrowed) = work(Metric::Usage, &[By::Model], &session);
    assert!(rows.iter().all(|row| row["model"] != "old-model"));
    assert!(narrowed < 100, "{narrowed} progress steps");
    // Compactions are found from their own rows, not among the events.
    let (rows, compactions) = work(Metric::Compactions, &[], &Filters::default());
    assert_eq!(rows[0]["compactions"], 2);
    assert!(compactions < 100, "{compactions} progress steps");
    // The whole history reads each request once, with its session by row ID:
    // fewer than 100 instructions per request, where indexing the requests by
    // session first takes more.
    let (_, whole) = work(Metric::Usage, &[], &Filters::default());
    assert!(whole < 200_000, "{whole} progress steps");
}

// Rules: request_errors, pi_error_text
#[test]
fn request_errors_are_the_records_that_state_a_failure() {
    let claude = include_str!("../fixtures/usage-claude.jsonl");
    // A resumed transcript copies an attempt it continues from.
    let copied = claude
        .lines()
        .find(|l| l.contains("\"retryAttempt\":1"))
        .unwrap()
        .replace(
            "\"sessionId\":\"usage-claude\"",
            "\"sessionId\":\"usage-resumed\"",
        )
        + "\n";
    let (_dir, store, _) = indexed_files(
        &CLAUDE,
        &[("usage-claude", claude), ("usage-resumed", &copied)],
    );
    // Attempts Claude Code retries and the failure it reports, under the
    // session's model, counted by first copy; a synthetic reply that reports
    // no failure is none.
    assert_eq!(
        rows(
            &store,
            "SELECT path LIKE '%resumed%',line_no,source,model,http_status,code,retry_attempt,route,route_source FROM request_errors ORDER BY path,line_no"
        ),
        [
            "0 14 api_error claude-model 429 - 1 req_vrtx error.requestId",
            "0 15 api_error claude-model - ECONNRESET 2 - -",
            "0 16 api_error_message claude-model 429 rate_limit - req requestId",
        ]
    );
    let (_dir, store, _) = indexed_files(
        &PI,
        &[("usage-pi", include_str!("../fixtures/usage-pi.jsonl"))],
    );
    // An entry that ended in an error, not one the user aborted; both
    // entries' error messages join their text.
    assert_eq!(
        rows(
            &store,
            "SELECT line_no,source,model,http_status,code,retry_attempt,route,route_source FROM request_errors"
        ),
        ["4 stop_reason pi-model - - - synthetic-provider message.provider"]
    );
    assert_eq!(
        rows(
            &store,
            "SELECT line_no,text FROM events WHERE kind='message' AND line_no IN (4,8) ORDER BY line_no"
        ),
        [
            "4 synthetic reply\nsynthetic gateway failure",
            "8 synthetic abort"
        ]
    );
}
