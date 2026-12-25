use crate::common::{indexed_files, records, serial, sessidx, show, stream, texts, three_agents};
use serde_json::json;
use sessidx::{
    adapters::{CLAUDE, CODEX},
    query::{self, Continuation, Coverage, Filters, Hit},
    store::Store,
};
use std::{fs, path::Path, time::Duration};

// Rules: cursor_rebuild, search_matched_sessions
#[test]
fn cli_streams_end_coverage_and_query_bound_cursors() {
    let serial = serial();
    let (_dir, store, roots) = three_agents();
    for (args, kind, exit) in [
        (vec!["search", "sharedneedle"], "session", 0),
        (vec!["grep", "sharedneedle", "--agent", "claude"], "hit", 0),
        (vec!["show", "claude-session:1-2", "--raw"], "record", 0),
        (vec!["index"], "index", 0),
        (vec!["doctor"], "doctor", 0),
    ] {
        let rows = stream(
            &sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap(),
            exit,
        );
        let data = &rows[..rows.len() - 1];
        assert!(
            data.iter()
                .all(|v| v["type"] == kind || v["type"] == "session")
        );
        let end = rows.last().unwrap();
        assert_eq!(end["complete"], true);
        assert_eq!(end.get("stale"), Some(&json!(false)), "{args:?}");
        if kind == "record" {
            assert_eq!(rows[1]["record"]["message"]["content"], "sharedneedle");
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
    stream(
        &sessidx(&serial, &store.path, &roots, &["sql", "DELETE FROM files"])
            .output()
            .unwrap(),
        2,
    );
    let run = |args: &[&str], exit| {
        stream(
            &sessidx(&serial, &store.path, &roots, args)
                .output()
                .unwrap(),
            exit,
        )
    };
    let grep = |word: &'static str, limit| ["grep", word, "--agent", "claude", "--limit", limit];
    let first = run(&grep("sharedneedle", "1"), 0);
    assert_eq!(first.last().unwrap()["complete"], false);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    let go_on = [&grep("sharedneedle", "1000")[..], &["--cursor", &cursor]].concat();
    let expected = run(&go_on, 0);
    assert_ne!(expected[0]["ref"], first[0]["ref"]);
    run(
        &[&grep("changedneedle", "1")[..], &["--cursor", &cursor]].concat(),
        2,
    );
    let record = json!({"type":"user","uuid":"added","sessionId":"claude-session","timestamp":"2030-01-01T00:00:00Z","message":{"role":"user","content":"sharedneedle"}});
    let mut data = fs::read_to_string(&roots[0].path).unwrap();
    data.push_str(&format!("{record}\n"));
    fs::write(&roots[0].path, data).unwrap();
    let appended = run(&go_on, 0);
    assert_eq!(
        appended[..appended.len() - 1],
        expected[..expected.len() - 1]
    );
    fs::write(&roots[0].path, "{\"type\":\"user\",\"uuid\":\"replacement\",\"sessionId\":\"claude-session\",\"message\":{\"role\":\"user\",\"content\":\"sharedneedle\"}}\n").unwrap();
    let invalid = run(&go_on, 2);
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
    let index = stream(
        &sessidx(&serial, &store.path, &roots, &["index", "--full"])
            .output()
            .unwrap(),
        0,
    );
    let records = index[0]["records"].as_u64().unwrap();
    assert!(records > 1);
    let searched =
        json!({"unit": "source_records", "records": records, "bytes": 0, "returned": records});
    assert_eq!(index[1]["searched"], searched);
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

// Rules: cursor_fields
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
        &[
            ("a", &line("a")),
            ("b", &line("b")),
            ("c", &line("c")),
            ("d", &line("d")),
        ],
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
    // grep reads transcripts in ID order, here a, b, c, then d.
    let grep = ["grep", "pageneedle", "--agent", "claude", "--limit"];
    let first = run(&[&grep[..], &["2"]].concat(), 0);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    // Without b, the page starts in another transcript than the cursor names.
    for gone in ["a.jsonl", "b.jsonl"] {
        fs::remove_file(root.join(gone)).unwrap();
        let rest = run(&[&grep[..], &["3", "--cursor", &cursor]].concat(), 0);
        assert_eq!(rest.len(), 3, "{gone}");
        assert!(rest[0]["ref"].as_str().unwrap().starts_with("c:"));
        assert!(rest[1]["ref"].as_str().unwrap().starts_with("d:"));
        assert_eq!(rest[2]["complete"], true);
    }
    let first = run(&[&grep[..], &["1"]].concat(), 0);
    let cursor = first.last().unwrap()["next"].as_str().unwrap().to_owned();
    fs::remove_file(root.join("d.jsonl")).unwrap();
    assert!(refused(&run(
        &[&grep[..], &["1", "--cursor", &cursor]].concat(),
        2
    )));
}

/// One page of a lookup in the session `session`, two records long.
type Page = fn(&mut Store, Option<&Continuation>) -> anyhow::Result<(Vec<Hit>, Coverage)>;

const PAGES: [(&str, Page); 2] = [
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
    query::scan(
        &mut store.db,
        "needle",
        &filters,
        2,
        from,
        crate::common::ROOM,
        budget,
    )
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
            let (_, rest) = hit.text.split_once("needle ")?;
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
// Rules: cursor_bound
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
// Rules: session_selector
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
        PAGES[..1]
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
    let (_dir, store, _) = build();
    let conversation = texts(&show(&store.db, "session").unwrap());
    let said = ["a", "b", "c", "d", "e"].map(|word| format!("needle {word}"));
    assert_eq!(conversation, said);
    // Each file's records are read from that file.
    let (raw, coverage) = records(&store.db, "session", 0).unwrap();
    assert_eq!((raw.len(), coverage.unavailable_ranges), (7, 0));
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
