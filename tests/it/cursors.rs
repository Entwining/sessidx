use crate::common::{body, indexed_files, serial, sessidx, stream, three_agents};
use serde_json::json;
use sessidx::{
    adapters::{CLAUDE, CODEX},
    query::{self, Continuation, Coverage, Filters, Hit},
    store::Store,
};
use std::{fs, path::Path, time::Duration};

#[test]
fn cli_streams_end_coverage_and_query_bound_cursors() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    for (args, kind, exit) in [
        (vec!["search", "sharedneedle"], "session", 0),
        (vec!["grep", "sharedneedle", "--agent", "claude"], "hit", 0),
        (vec!["show", "claude-session"], "record", 0),
        (vec!["count", "commands"], "count", 0),
        (vec!["sql", "SELECT 'row' AS type, 1 AS n"], "row", 0),
        (vec!["index"], "index", 0),
        (vec!["doctor"], "doctor", 0),
    ] {
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            exit,
        );
        assert!(rows[..rows.len() - 1].iter().all(|v| v["type"] == kind));
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], true);
        assert_eq!(end.get("stale"), Some(&json!(false)), "{args:?}");
        if kind == "record" {
            assert_eq!(rows[0]["record"]["message"]["content"], "sharedneedle");
        }
        if kind == "row" {
            assert_eq!(rows[0]["data"]["type"], "row");
        }
    }
    let rows = stream(
        &sessidx(&serial, &store.path, &roots, &["search", "absentneedle"])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["complete"], true);
    assert!(rows[0]["next"].is_null());
    assert_eq!(rows[0]["matched_sessions"], 0);
    // search has no cursor: its end counts the sessions it matched and names
    // what returned fewer. Rule: docs/formats.md `search_matched_sessions`.
    for (limit, returned, ended_by) in [("3", 3, None), ("1", 1, Some("limit"))] {
        let rows = stream(
            &sessidx(
                &serial,
                &store.path,
                &roots,
                &["search", "sharedneedle", "--limit", limit],
            )
            .output()
            .unwrap(),
            0,
        );
        let end = rows.last().unwrap();
        assert_eq!(rows.len() - 1, returned);
        assert_eq!(end["matched_sessions"], 3);
        assert_eq!(end.get("ended_by"), ended_by.map(|e| json!(e)).as_ref());
        assert_eq!(end["complete"], ended_by.is_none());
    }
    for args in [
        vec!["grep", "sharedneedle", "--agent", "claude"],
        vec!["show", "claude-session"],
    ] {
        let mut first = args.clone();
        first.extend(["--limit", "1"]);
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &first)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(rows.last().unwrap()["complete"], false);
        let cursor = rows.last().unwrap()["next"].as_str().unwrap();
        let mut second = first.clone();
        second.extend(["--cursor", cursor]);
        let page = stream(
            &sessidx(&serial, &store.path, &roots, &second)
                .output()
                .unwrap(),
            0,
        );
        assert_ne!(page[0]["ref"], rows[0]["ref"]);
        if args[0] == "grep" {
            second[1] = "changedneedle";
            stream(
                &sessidx(&serial, &store.path, &roots, &second)
                    .output()
                    .unwrap(),
                2,
            );
        }
    }
    stream(
        &sessidx(&serial, &store.path, &roots, &["grep", "absentneedle"])
            .output()
            .unwrap(),
        2,
    );
    stream(
        &sessidx(&serial, &store.path, &roots, &["sql", "DELETE FROM files"])
            .output()
            .unwrap(),
        2,
    );
    let mut final_cursor = String::new();
    for verb in ["grep", "show"] {
        let mut args = match verb {
            "show" => vec!["show", "claude-session"],
            _ => vec!["grep", "sharedneedle", "--agent", "claude"],
        };
        args.extend(["--limit", "1"]);
        let first = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            0,
        );
        let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
        *args.last_mut().unwrap() = "1000";
        args.extend(["--cursor", &cursor]);
        let expected = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            0,
        );
        let record = json!({"type":"user","uuid":format!("added-{verb}"),"sessionId":"claude-session","timestamp":"2030-01-01T00:00:00Z","message":{"role":"user","content":"sharedneedle"}});
        let mut data = fs::read_to_string(&roots[0].path).unwrap();
        data.push_str(&format!("{record}\n"));
        fs::write(&roots[0].path, data).unwrap();
        let appended = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(
            &appended[..appended.len() - 1],
            &expected[..expected.len() - 1]
        );
        final_cursor = cursor;
    }
    fs::write(&roots[0].path, "{\"type\":\"user\",\"uuid\":\"replacement\",\"sessionId\":\"claude-session\",\"message\":{\"role\":\"user\",\"content\":\"sharedneedle\"}}\n").unwrap();
    let invalid = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[
                "show",
                "claude-session",
                "--limit",
                "1",
                "--cursor",
                &final_cursor,
            ],
        )
        .output()
        .unwrap(),
        2,
    );
    assert!(
        invalid[0]["error"]
            .as_str()
            .unwrap()
            .contains("restart without --cursor")
    );
    let grep = [
        "grep",
        "sharedneedle",
        "--since",
        "2000-01-01",
        "--limit",
        "1",
    ];
    let fresh = stream(
        &sessidx(&serial, &store.path, &roots, &grep)
            .output()
            .unwrap(),
        0,
    );
    let cursor = fresh.last().unwrap()["next"].as_str().unwrap();
    stream(
        &sessidx(&serial, &store.path, &roots, &["index", "--full"])
            .output()
            .unwrap(),
        0,
    );
    let rebuilt = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &[&grep[..], &["--cursor", cursor]].concat(),
        )
        .output()
        .unwrap(),
        2,
    );
    assert!(
        rebuilt[0]["error"]
            .as_str()
            .unwrap()
            .contains("restart without --cursor")
    );
}

#[test]
fn garbage_and_edited_cursor_fields_are_rejected() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    let grep = [
        "grep",
        "sharedneedle",
        "--since",
        "2000-01-01",
        "--limit",
        "1",
    ];
    let resume = |cursor: &str, exit| {
        let out = sessidx(
            &serial,
            &store.path,
            &roots,
            &[&grep[..], &["--cursor", cursor]].concat(),
        )
        .output()
        .unwrap();
        stream(&out, exit)
    };
    let first = stream(
        &sessidx(&serial, &store.path, &roots, &grep)
            .output()
            .unwrap(),
        0,
    );
    let cursor = first.last().unwrap()["next"].as_str().unwrap();
    let garbage = resume("not-a-cursor", 2);
    assert!(
        garbage[0]["error"]
            .as_str()
            .unwrap()
            .contains("invalid cursor")
    );
    let original: serde_json::Value = serde_json::from_str(cursor).unwrap();
    resume(&original.to_string(), 0);
    let changes = original["from"]["changes"].as_i64().unwrap();
    for (object, field, value) in [
        ("", "version", json!(3)),
        ("", "position", json!(0)),
        ("/from", "at", json!([-1, 0, 0])),
        ("/from", "events", json!(-1)),
        ("/from", "changes", json!(-1)),
        ("/from", "changes", json!(changes + 1)),
    ] {
        let label = format!("{object}/{field}={value}");
        let mut edited = original.clone();
        edited.pointer_mut(object).unwrap()[field] = value;
        let rows = resume(&edited.to_string(), 2);
        assert!(
            rows[0]["error"]
                .as_str()
                .unwrap()
                .contains("without --cursor"),
            "{label}"
        );
    }
}

#[test]
fn cursors_survive_changes_to_files_they_already_read() {
    let serial = serial();
    let line = |session: &str| {
        format!(
            "{}\n",
            json!({"type":"user","uuid":format!("{session}-1"),"sessionId":session,"timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":"pageneedle"}})
        )
    };
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[("a", &line("a")), ("b", &line("b")), ("c", &line("c"))],
    );
    let root = roots[0].path.clone();
    let run = |args: &[&str], exit| {
        stream(
            &sessidx(&serial, &store.path, &roots, args)
                .output()
                .unwrap(),
            exit,
        )
    };
    let refused = |rows: &[serde_json::Value]| {
        rows[0]["error"]
            .as_str()
            .unwrap()
            .contains("restart without --cursor")
    };
    // grep reads transcripts in ID order, here a, b, then c.
    let grep = ["grep", "pageneedle", "--agent", "claude", "--limit"];
    let first = run(&[&grep[..], &["2"]].concat(), 0);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    fs::remove_file(root.join("a.jsonl")).unwrap();
    let rest = run(&[&grep[..], &["2", "--cursor", &cursor]].concat(), 0);
    assert_eq!(rest.len(), 2);
    assert!(rest[0]["ref"].as_str().unwrap().contains("/c.jsonl:"));
    assert_eq!(rest[1]["complete"], true);
    let first = run(&[&grep[..], &["1"]].concat(), 0);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    fs::remove_file(root.join("c.jsonl")).unwrap();
    assert!(refused(&run(
        &[&grep[..], &["1", "--cursor", &cursor]].concat(),
        2
    )));
}

/// One page of a lookup in the session `session`, two records long.
type Page = fn(&mut Store, Option<&Continuation>) -> anyhow::Result<(Vec<Hit>, Coverage)>;

const PAGES: [(&str, Page); 4] = [
    ("show", |store, from| {
        query::show(&store.db, "session", 0, 2, from)
    }),
    ("show --messages", |store, from| {
        query::show_messages(&store.db, "session", 0, None, 2, from)
    }),
    ("grep --session", |store, from| {
        let session = Some("session".into());
        grep(
            store,
            Filters {
                session,
                ..Filters::default()
            },
            from,
        )
    }),
    ("grep --since", |store, from| {
        let since = Some("2026-10-01T00:00:00Z".parse().unwrap());
        grep(
            store,
            Filters {
                since,
                ..Filters::default()
            },
            from,
        )
    }),
];

fn grep(
    store: &mut Store,
    filters: Filters,
    from: Option<&Continuation>,
) -> anyhow::Result<(Vec<Hit>, Coverage)> {
    let budget = Duration::from_secs(60);
    query::scan(&mut store.db, "needle", &filters, 2, from, budget)
}

/// The word after `needle` in each record that has one, on every page from
/// `from` on.
fn words(
    store: &mut Store,
    page: Page,
    mut from: Option<Continuation>,
) -> anyhow::Result<Vec<String>> {
    let mut words = Vec::new();
    for _ in 0..20 {
        let (hits, coverage) = page(store, from.as_ref())?;
        words.extend(on_page(&hits));
        from = coverage.continuation;
        if from.is_none() {
            return Ok(words);
        }
    }
    panic!("paging does not advance: {words:?}");
}

fn on_page(hits: &[Hit]) -> Vec<String> {
    hits.iter()
        .filter_map(|hit| {
            let text = body(hit);
            let (_, rest) = text.split_once("needle ")?;
            let end = rest.find(|c: char| !c.is_alphanumeric());
            Some(rest[..end.unwrap_or(rest.len())].to_owned())
        })
        .collect()
}

/// Puts a log in the place of the one at `path`, as agents rewrite theirs.
fn replace(path: &Path, log: &str) {
    let new = path.with_extension("new");
    fs::write(&new, log).unwrap();
    fs::rename(new, path).unwrap();
}

/// Later pages end where the first one would have, show a replaced record as
/// it is now, and ask for a restart only when what they had yet to read is
/// gone.
#[test]
fn a_page_goes_on_when_its_log_changed() {
    let log = |words: &str| -> String {
        words
            .split(' ')
            .map(|word| format!("{}\n", json!({"type":"user","uuid":word,"sessionId":"session","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":format!("needle {word}")}})))
            .collect()
    };
    for (change, versions, rest) in [
        ("appended to", &["a b c d e f"][..], Some("c d e")),
        ("replaced behind the page", &["a b c D E F"], Some("c D E")),
        ("replaced before the page", &["A b c d e f"], Some("c d e")),
        (
            "replaced twice",
            &["A b c d e f g", "a B C D E F G"],
            Some("C D E"),
        ),
        (
            "cut and grown again",
            &["a b", "a b C D E F"],
            Some("C D E"),
        ),
        ("cut behind the page", &["a b c d"], None),
        ("cut before the page", &["a"], None),
        ("deleted", &[""], None),
    ] {
        for (lookup, page) in PAGES {
            let (_dir, mut store, roots) =
                indexed_files(&CLAUDE, &[("session", &log("a b c d e"))]);
            let path = roots[0].path.join("session.jsonl");
            let (_, coverage) = page(&mut store, None).unwrap();
            for version in versions {
                if version.is_empty() {
                    fs::remove_file(&path).unwrap();
                } else {
                    replace(&path, &log(version));
                }
                store.refresh(&roots, false, None).unwrap();
            }
            let read = words(&mut store, page, coverage.continuation);
            match (rest, read) {
                (Some(rest), read) => {
                    assert_eq!(read.unwrap().join(" "), rest, "{lookup}, {change}");
                }
                (None, Ok(read)) => panic!("{lookup}, {change}: {read:?}"),
                (None, Err(e)) => {
                    // A selector that names nothing any more says more.
                    let expected = if change == "deleted" && lookup != "grep --since" {
                        "names no indexed transcript"
                    } else {
                        query::CURSOR_MISMATCH
                    };
                    assert!(e.to_string().contains(expected), "{lookup}, {change}: {e}");
                }
            }
        }
    }
}

/// Codex goes on with a thread in another file, and moves a file it archives.
#[test]
fn an_id_opens_every_transcript_of_a_thread_in_the_order_they_began() {
    let log = |id: &str, day: u8, words: &str| -> String {
        let time = format!("2026-10-{day:02}T00:00:00Z");
        let meta =
            json!({"type":"session_meta","timestamp":time,"payload":{"id":id,"source":"cli"}});
        words
            .split(' ')
            .map(|word| json!({"type":"response_item","timestamp":time,"payload":{"type":"message","id":format!("{id}-{word}"),"role":"user","content":[{"type":"input_text","text":format!("needle {word}")}]}}))
            .fold(format!("{meta}\n"), |log, record| format!("{log}{record}\n"))
    };
    let (first, second) = (log("session", 1, "a b c"), log("session", 2, "d e"));
    let other = log("other", 3, "x");
    let build = || {
        indexed_files(
            &CODEX,
            &[("later", &first), ("earlier", &second), ("other", &other)],
        )
    };
    let read = |change: &dyn Fn(&Path)| {
        PAGES[..3]
            .iter()
            .map(move |(_, page)| {
                let (_dir, mut store, roots) = build();
                let (hits, coverage) = page(&mut store, None).unwrap();
                change(&roots[0].path);
                store.refresh(&roots, false, None).unwrap();
                let rest = words(&mut store, *page, coverage.continuation);
                Ok([on_page(&hits), rest?].concat().join(" "))
            })
            .collect::<Vec<anyhow::Result<String>>>()
    };
    for read in read(&|_| ()) {
        assert_eq!(read.unwrap(), "a b c d e");
    }
    // What the thread gains after the first page stays out of the later ones,
    // and what happens to other sessions does not concern them.
    let elsewhere = |root: &Path| {
        fs::write(root.join("earlier.jsonl"), log("session", 2, "d e f")).unwrap();
        fs::write(root.join("third.jsonl"), log("session", 4, "g")).unwrap();
        fs::remove_file(root.join("other.jsonl")).unwrap();
    };
    for read in read(&elsewhere) {
        assert_eq!(read.unwrap(), "a b c d e");
    }
    let archive = |root: &Path| {
        fs::rename(root.join("earlier.jsonl"), root.join("moved.jsonl")).unwrap();
    };
    for read in read(&archive) {
        assert_eq!(read.unwrap_err().to_string(), query::CURSOR_MISMATCH);
    }
}
