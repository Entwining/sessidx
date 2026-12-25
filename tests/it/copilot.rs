//! Rules of the Copilot CLI adapter that its store's `truth.json`, which
//! `stores.rs` compares, does not show.

use crate::common::{parse_one, transcript};
use serde_json::{Value, json};
use sessidx::{
    adapters::{Find, named},
    model::{Item, Outcome, Trigger},
    normalize::hash,
    query::Role,
};
use std::{fs, path::Path};

const STORE: &str = "tests/fixtures/stores/copilot";

fn truth() -> Value {
    serde_json::from_str(&fs::read_to_string(Path::new(STORE).join("truth.json")).unwrap()).unwrap()
}

fn session<'a>(truth: &'a Value, label: &str) -> &'a Value {
    let mut sessions = truth["sessions"].as_array().unwrap().iter();
    sessions.find(|s| s["label"] == label).unwrap()
}

/// The items of one record, read by itself.
fn parse(record: Value) -> Vec<Item> {
    parse_one(named("copilot").unwrap(), &record)
}

fn id(truth: &Value, label: &str) -> String {
    session(truth, label)["id"].as_str().unwrap().to_owned()
}

/// Every record of a store log, with its items.
fn records(label: &str) -> Vec<(Value, Vec<Item>)> {
    let log = Path::new(STORE)
        .join("store/.copilot/session-state")
        .join(id(&truth(), label))
        .join("events.jsonl");
    let mut reader = transcript(named("copilot").unwrap());
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            let items = reader.parse(&record).1;
            (record, items)
        })
        .collect()
}

#[test]
fn copilot_compaction_names_the_request_that_wrote_its_summary() {
    let (record, items) = records("turns")
        .into_iter()
        .find(|(r, _)| r["type"] == "session.compaction_complete")
        .unwrap();
    let digest = hash(record["id"].as_str().unwrap().as_bytes());
    let [
        Item::Request { id: request, .. },
        Item::Compaction {
            before,
            after,
            request: named_request,
            ..
        },
    ] = items.as_slice()
    else {
        panic!("{items:?}")
    };
    assert_eq!(request.as_ref(), Some(&digest));
    assert_eq!(named_request.as_ref(), Some(&digest));
    assert_eq!((*before, *after), (Some(12574), Some(12334)));
}

// Rules: copilot_compaction, copilot_error_text
#[test]
fn copilot_failed_compaction_keeps_only_what_it_states_about_its_request() {
    let mut data = json!({"success": false, "error": "400 invented failure",
        "preCompactionTokens": 13362, "trigger": "manual", "model": "gpt-4.1"});
    let record =
        |data: &Value| json!({"type": "session.compaction_complete", "id": "c", "data": data});
    let items = parse(record(&data));
    let [
        Item::Message {
            role: Role::System,
            text,
            ..
        },
    ] = items.as_slice()
    else {
        panic!("{items:?}")
    };
    assert_eq!(&**text, "400 invented failure");
    data["compactionTokensUsed"] =
        json!({"requestCount": 1, "inputTokens": 100, "outputTokens": 7});
    let items = parse(record(&data));
    assert!(
        matches!(
            items.as_slice(),
            [Item::Request { .. }, Item::Message { .. }]
        ),
        "{items:?}"
    );
    data["statusCode"] = json!(400);
    data["failureReason"] = json!("provider_rejected");
    let items = parse(record(&data));
    let [
        Item::Request { .. },
        Item::Message { .. },
        Item::RequestError {
            source,
            http_status,
            code,
            ..
        },
    ] = items.as_slice()
    else {
        panic!("{items:?}")
    };
    assert_eq!(
        (*source, *http_status, code.as_deref()),
        (
            "session.compaction_complete",
            Some(400),
            Some("provider_rejected")
        )
    );

    // A connection that failed states no status, only a count.
    {
        let items = parse(json!({"type": "session.compaction_complete", "id": "c",
            "data": {"success": false, "failureReason": "transport_connection",
                "attemptMetrics": {"failedRequestCount": 6}}}));
        let [
            Item::RequestError {
                http_status: None,
                code,
                ..
            },
        ] = items.as_slice()
        else {
            panic!("{items:?}")
        };
        assert_eq!(code.as_deref(), Some("transport_connection"));
    }

    // Neither no count nor a count of none says that a request failed.
    for metrics in [json!({}), json!({"failedRequestCount": 0})] {
        let items = parse(json!({"type": "session.compaction_complete", "id": "c",
            "data": {"success": false, "attemptMetrics": metrics}}));
        assert!(items.is_empty(), "{items:?}");
    }
}

// Rules: copilot_summary_usage
#[test]
fn copilot_summary_usage_of_several_requests_is_no_request() {
    for used in [
        json!({"requestCount": 2, "inputTokens": 100, "outputTokens": 7}),
        json!({"inputTokens": 100, "outputTokens": 7}),
    ] {
        let items = parse(json!({"type": "session.compaction_complete", "id": "c",
            "data": {"success": true, "compactionTokensUsed": used}}));
        let [Item::Compaction { request, .. }] = items.as_slice() else {
            panic!("{items:?}")
        };
        assert!(request.is_none(), "{items:?}");
    }
}

/// The program's own refusal sent no request. What it said is found either way.
// Rules: copilot_session_error
#[test]
fn copilot_session_error_is_a_system_message_and_with_a_status_a_request_error() {
    let mut data = json!({"errorType": "authentication", "errorCode": "no_account",
        "turnId": "0", "message": "Invented: no account."});
    let record = |data: &Value| json!({"type": "session.error", "id": "e", "data": data});
    let items = parse(record(&data));
    let [
        Item::Message {
            role: Role::System,
            text,
            ..
        },
    ] = items.as_slice()
    else {
        panic!("{items:?}")
    };
    assert_eq!(&**text, "Invented: no account.");
    // Outside a turn no model call is named.
    let items = parse(record(
        &json!({"errorType": "query", "message": "Invented: outside a turn."}),
    ));
    assert!(
        matches!(items.as_slice(), [Item::Message { .. }]),
        "{items:?}"
    );
    data["statusCode"] = json!(401);
    let items = parse(record(&data));
    assert!(
        matches!(
            items.as_slice(),
            [
                Item::Message { .. },
                Item::RequestError {
                    http_status: Some(401),
                    ..
                }
            ]
        ),
        "{items:?}"
    );

    // A connection that was refused or reset has a turn and no status.
    {
        let items = parse(json!({"type": "session.error", "id": "e",
            "data": {"errorType": "query", "turnId": "0", "message": "Invented: reset."}}));
        let [
            Item::Message { .. },
            Item::RequestError {
                http_status: None,
                code,
                ..
            },
        ] = items.as_slice()
        else {
            panic!("{items:?}")
        };
        assert_eq!(code.as_deref(), Some("query"));
    }
}

#[test]
fn copilot_compaction_triggers() {
    for (trigger, expected) in [
        (json!("manual"), Trigger::Manual),
        (json!("threshold"), Trigger::Auto),
        (json!("context_limit_retry"), Trigger::Auto),
        (json!("memory_pressure"), Trigger::Auto),
        (json!("model_switch"), Trigger::Auto),
        (json!("invented_trigger"), Trigger::Unknown),
        (Value::Null, Trigger::Unknown),
    ] {
        let items = parse(json!({"type": "session.compaction_complete", "id": "c",
            "data": {"success": true, "trigger": trigger}}));
        let [
            Item::Compaction {
                trigger, request, ..
            },
        ] = items.as_slice()
        else {
            panic!("{items:?}")
        };
        assert_eq!(*trigger, expected);
        assert!(request.is_none());
    }
}

fn outcome_of(data: Value) -> Outcome {
    let items = parse(json!({"type": "tool.execution_complete", "id": "r", "data": data}));
    let [Item::Result { outcome, .. }] = items.as_slice() else {
        panic!("{items:?}")
    };
    outcome.unwrap()
}

// Rules: copilot_denial
#[test]
fn copilot_denial_names_who_denied() {
    let asked = |kind: &str, source: Option<&str>| {
        let mut data = json!({"toolCallId": "call_1", "result": {"kind": kind}});
        if let Some(source) = source {
            data["decisionSource"] = source.into();
        }
        json!({"type": "permission.completed", "id": "p", "data": data})
    };
    let complete = |code: &str, message: &str| {
        json!({"type": "tool.execution_complete", "id": "r", "data": {"toolCallId": "call_1",
            "success": false, "error": {"code": code, "message": message}}})
    };
    let denied = |records: Vec<Value>| {
        let mut log = transcript(named("copilot").unwrap());
        let items: Vec<Item> = records.iter().flat_map(|r| log.parse(r).1).collect();
        let [Item::Result { denials, .. }] = items.as_slice() else {
            panic!("{items:?}");
        };
        denials.iter().map(|d| d.source).collect::<Vec<_>>()
    };
    let prompt = "denied-interactively-by-user";
    for (kind, source, channel) in [
        ("denied-by-rules", None, "permission_rule"),
        (
            "denied-by-content-exclusion-policy",
            None,
            "permission_rule",
        ),
        ("denied-by-permission-request-hook", None, "hook"),
        (prompt, Some("assisted_approval"), "classifier"),
        (prompt, Some("host_policy"), "permission_rule"),
        (prompt, Some("human_response"), "user_rejected"),
        (prompt, None, "user_rejected"),
        (
            "denied-no-approval-rule-and-could-not-request-from-user",
            Some("unattended_fallback"),
            "user_rejected",
        ),
    ] {
        let records = vec![asked(kind, source), complete("denied", "invented")];
        assert_eq!(denied(records), [channel], "{kind} {source:?}");
    }
    let rule = "Permission to run this tool was denied due to the following rules: `shell(rm)`";
    for (code, message, channels) in [
        ("rejected", "invented", vec!["native_denial"]),
        ("denied", rule, vec!["permission_rule"]),
        (
            "denied",
            "Denied by preToolUse hook: invented",
            vec!["hook"],
        ),
        ("denied", "invented", vec!["native_denial"]),
        ("failure", rule, vec![]),
    ] {
        assert_eq!(
            denied(vec![complete(code, message)]),
            channels,
            "{code} {message}"
        );
    }
    // What the store's own records state: a rule, then a hook.
    let truth = truth();
    let id = session(&truth, "denials")["id"].as_str().unwrap();
    let log = Path::new(STORE)
        .join("store/.copilot/session-state")
        .join(id)
        .join("events.jsonl");
    let records = fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect::<Vec<Value>>();
    let mut reader = transcript(named("copilot").unwrap());
    let channels: Vec<_> = records
        .iter()
        .flat_map(|r| reader.parse(r).1)
        .filter_map(|item| match item {
            Item::Result { denials, .. } => denials.first().map(|d| d.source),
            _ => None,
        })
        .collect();
    assert_eq!(channels, ["permission_rule", "hook"]);
    // An approval denies nothing.
    let records = vec![asked("approved", None), complete("failure", "invented")];
    assert!(denied(records).is_empty());
}

// Rules: copilot_running_shell
#[test]
fn copilot_shell_that_has_not_ended_is_unknown() {
    let outcome = outcome_of(json!({"toolCallId": "call_1", "success": true,
        "result": {"content": "still running", "structuredContent": {"shellId": "1"}}}));
    assert_eq!(outcome.ok, None);
}

// Rules: copilot_synthetic
#[test]
fn copilot_text_a_program_put_in_the_user_role_is_synthetic() {
    for data in [
        json!({"content": "Invented skill text.", "source": "skill-pdf"}),
        json!({"content": "Invented kickoff.", "agentAuthored": true}),
        json!({"content": "Invented nudge.", "isAutopilotContinuation": true}),
    ] {
        let items = parse(json!({"type": "user.message", "id": "u", "data": data}));
        assert!(
            matches!(
                items.as_slice(),
                [Item::Message {
                    synthetic: true,
                    ..
                }]
            ),
            "{items:?}"
        );
    }
}

// Rules: copilot_empty_message
#[test]
fn copilot_record_without_text_gives_no_message() {
    let items = parse(json!({"type": "assistant.message", "id": "a",
        "data": {"content": "", "toolRequests": []}}));
    assert!(items.is_empty(), "{items:?}");
}

/// The store's replies state no cache write and use one model.
// Rules: copilot_record_model, copilot_request_usage
#[test]
fn copilot_request_has_its_own_model_and_uncached_input() {
    let mut reader = transcript(named("copilot").unwrap());
    reader.parse(&json!({"type": "assistant.message", "id": "a",
        "data": {"content": "Hi.", "model": "model-a"}}));
    let (_, items) = reader.parse(&json!({"type": "session.usage_record", "id": "r",
        "data": {"usage": {"model": "model-b", "inputTokens": 100, "outputTokens": 9,
            "cacheReadTokens": 30, "cacheWriteTokens": 20}}}));
    assert_eq!(reader.state.model.as_deref(), Some("model-b"));
    let [Item::Request { usage: u, .. }] = items.as_slice() else {
        panic!("{items:?}")
    };
    assert_eq!(
        (u.input, u.cache_read, u.cache_write),
        (50, Some(30), Some(20))
    );
    reader.parse(
        &json!({"type": "session.compaction_complete", "id": "c", "data":
        {"success": true, "compactionTokensUsed": {"model": "model-c"}}}),
    );
    assert_eq!(reader.state.model.as_deref(), Some("model-c"));
}

/// The store holds a fork and its source: the records they share carry one ID.
#[test]
fn copilot_fork_repeats_records_with_their_ids() {
    let ids = |label: &str| -> Vec<String> {
        records(label)
            .iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(record, _)| record["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (turns, fork) = (ids("turns"), ids("fork"));
    assert_eq!(fork[..turns.len() - 1], turns[..turns.len() - 1]);
}

// Rules: copilot_session_log
#[test]
fn copilot_reads_only_the_event_log_of_a_session() {
    let adapter = named("copilot").unwrap();
    let Find::Walk { not_session } = adapter.find else {
        panic!("{:?}", adapter.find)
    };
    let log = Path::new("/h/.copilot/session-state/s/events.jsonl");
    assert!(!not_session(log));
    // Known before any record, so a damaged first line does not lose it.
    assert_eq!((adapter.session)(log), Some("s".as_ref()));
    assert!(not_session(Path::new(
        "/h/.copilot/session-state/s/files/notes.jsonl"
    )));
}
