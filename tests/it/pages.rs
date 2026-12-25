use crate::common::{ROOM, conversation_pages, indexed_files, serial, sessidx, stream, texts};
use serde_json::{Value, json};
use sessidx::{
    adapters::CLAUDE,
    output::{Format, Room},
    query::{self, Ask, EXCERPT_BYTES, Filters, Place},
    redaction,
    store::Store,
};
use std::fs;

/// The page size docs/cli.md promises.
const PAGE: usize = 24 * 1024;

/// A record too large for a page in both its strings and its structure, a
/// short record, and two that fit a page only apart and that `[cd]{100}`
/// matches.
fn transcript() -> String {
    let answer = "词语 ".repeat(15_000) + "searchneedle";
    let output = "b".repeat(60_000) + "tailneedle";
    let items = vec![json!({"type":"text","text":"x"}); 4000];
    let lines = [
        json!({"type":"assistant","uuid":"a1","sessionId":"pages","timestamp":"2026-10-01T00:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-x","content":[{"type":"text","text":answer}]},"toolUseResult":{"stdout":output,"items":items}}),
        json!({"type":"user","uuid":"u2","sessionId":"pages","timestamp":"2026-10-01T00:00:01Z","message":{"role":"user","content":"short searchneedle"}}),
        json!({"type":"user","uuid":"u3","sessionId":"pages","timestamp":"2026-10-01T00:00:02Z","message":{"role":"user","content":format!("pairneedle {}", "c".repeat(14 * 1024))}}),
        json!({"type":"user","uuid":"u4","sessionId":"pages","timestamp":"2026-10-01T00:00:03Z","message":{"role":"user","content":"d".repeat(14 * 1024)}}),
    ];
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Asserts that everything printed fits a page and returns its size.
fn within_page(stdout: &[u8]) -> usize {
    assert!(stdout.len() <= PAGE, "{} bytes", stdout.len());
    stdout.len()
}

// Rules: display_page
#[test]
fn show_pages_continue_inside_a_record_and_move_whole_records() {
    let serial = serial();
    let text = transcript();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("pages", &text)]);
    let page = |others: &[&str], cursor: Option<&str>, exit| {
        let mut args = vec!["show", "pages:1", "--raw", "--around", "3"];
        args.extend(others);
        args.extend(cursor.iter().flat_map(|c| ["--cursor", c]));
        let out = sessidx(&serial, &store.path, &roots, &args)
            .output()
            .unwrap();
        (within_page(&out.stdout), stream(&out, exit))
    };
    let mut joined = String::new();
    let mut whole = None;
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        assert!(pages.len() < 20, "show does not advance");
        let (bytes, rows) = page(&[], cursor.as_deref(), 0);
        let end = rows.last().unwrap().clone();
        for row in rows.iter().filter(|row| row["type"] == "record") {
            let Some(part) = row["part"].as_str() else {
                assert!(row.get("cut").is_none(), "{row}");
                continue;
            };
            assert_eq!(row["line_no"], 1);
            assert!(row.get("record").is_none());
            let cut = &row["cut"][0];
            assert_eq!(cut["field"], "/part");
            assert_eq!(cut["offset"], joined.len());
            assert_eq!(cut["kept"], part.len());
            joined.push_str(part);
            assert_eq!(*whole.get_or_insert(cut["bytes"].clone()), cut["bytes"]);
            // A record that goes on fills its page.
            assert!(whole.as_ref().unwrap() == joined.len() || bytes > PAGE * 3 / 4);
        }
        pages.push(rows);
        assert_eq!(end["complete"], end["next"].is_null());
        match end["next"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(whole.unwrap(), joined.len());
    let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&joined).unwrap(), first);
    // Lines 3 and 4 fit a page only apart.
    let page_of = |line: u64| {
        pages
            .iter()
            .position(|p| {
                p.iter()
                    .any(|r| r["type"] == "record" && r["line_no"] == line)
            })
            .unwrap()
    };
    assert!(page_of(3) < page_of(4));

    let continuing: Value =
        serde_json::from_str(pages[0].last().unwrap()["next"].as_str().unwrap()).unwrap();
    let inside_a_character = joined.find('词').unwrap() + 1;
    for offset in [inside_a_character, joined.len() + 1] {
        let mut edited = continuing.clone();
        edited["from"]["offset"] = json!(offset);
        let (_, rows) = page(&[], Some(&edited.to_string()), 2);
        assert!(
            rows[0]["error"]
                .as_str()
                .unwrap()
                .contains("restart without --cursor")
        );
    }

    // The next command repeats every target, which leaves the record less room.
    let (_, more) = page(&["pages:2", "pages:3"], None, 0);
    let next = more.last().unwrap()["next_command"].as_str().unwrap();
    assert!(next.contains("pages:1 pages:2 pages:3"), "{next}");
    let kept = |rows: &[Value]| {
        let mut cuts = rows.iter().map(|row| &row["cut"][0]["kept"]);
        cuts.find_map(Value::as_u64).unwrap()
    };
    assert!(kept(&more) < kept(&pages[0]));
}

/// A page goes on inside a record only while the record is the one its earlier
/// parts are of, wherever it stands in its log now.
// Rules: show_cursor
#[test]
fn parts_of_two_versions_of_a_record_are_never_joined() {
    let line = |uuid: &str, text: &str| {
        let result = json!({"type":"tool_result","tool_use_id":"t1","content":"fine"});
        let record = json!({"type":"user","uuid":uuid,"sessionId":"pages","message":{"role":"user","content":[result, {"type":"text","text":text}]}});
        format!("{record}\n")
    };
    let long = "part ".repeat(8000);
    let log = |first: &str, second: &str| line("u1", first) + &line("u2", second);
    for raw in [false, true] {
        let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("pages", &log("one", &long))]);
        let path = roots[0].path.join("pages.jsonl");
        let page = |store: &Store, place: Option<&Place>| {
            let ask = Ask {
                targets: vec!["pages:2".into()],
                raw,
                place: place.cloned(),
                ..Ask::default()
            };
            query::show(&store.db, &ask, ROOM)
        };
        let first = page(&store, None).unwrap();
        let place = first.next.as_ref().unwrap().place.clone().unwrap();
        // The text stands before the result, as they are indexed.
        let mut joined = texts(&first).swap_remove(0);
        let mut rewrite = |log: Option<String>| {
            match log {
                Some(log) => {
                    fs::write(path.with_extension("new"), log).unwrap();
                    fs::rename(path.with_extension("new"), &path).unwrap();
                }
                None => fs::remove_file(&path).unwrap(),
            }
            store.refresh(&roots, false, None).unwrap();
            page(&store, Some(&place)).map(|rest| {
                assert_eq!(rest.next, None);
                texts(&rest).swap_remove(0)
            })
        };
        joined += &rewrite(Some(log("another length", &long))).unwrap();
        let whole = if raw {
            let record: Value = serde_json::from_str(&line("u2", &long)).unwrap();
            record.to_string()
        } else {
            long.clone()
        };
        assert_eq!(joined, whole);
        for (version, why) in [
            (
                log("one", &long.replace("part", "PART")),
                "pages:2 changed since its last part was shown, so another part would not continue it; show pages:2 without --cursor",
            ),
            (line("u1", "one"), "no record 2 in "),
        ] {
            let refused = rewrite(Some(version)).unwrap_err().to_string();
            assert!(refused.starts_with(why), "{refused}");
        }
        let deleted = rewrite(None).unwrap_err().to_string();
        assert!(deleted.contains("names no indexed transcript"), "{deleted}");
    }
}

/// The redacted JSON text grep shows a part of for a source line.
fn displayed(line: &str) -> String {
    let mut record: Value = serde_json::from_str(line).unwrap();
    redaction::redact_value(&mut record);
    record.to_string()
}

/// Asserts that a located grep hit shows `display` whole when it fits an
/// excerpt, and otherwise the excerpt around `needle` with its `cut`.
fn assert_excerpt(hit: &Value, display: &str, needle: &str) {
    assert!(hit.get("record").is_none() && hit.get("part").is_none());
    assert!(hit.get("match_located").is_none(), "{hit}");
    let text = hit["text"].as_str().unwrap();
    if display.len() <= EXCERPT_BYTES {
        assert_eq!(text, display);
        assert!(hit.get("cut").is_none(), "{hit}");
        return;
    }
    assert!(text.contains(needle), "{text}");
    let cut = &hit["cut"];
    assert_eq!(cut.as_array().unwrap().len(), 1);
    assert_eq!(cut[0]["field"], "/text");
    assert_eq!(cut[0]["bytes"], display.len());
    assert_eq!(cut[0]["kept"], text.len());
    assert!(text.len() <= EXCERPT_BYTES && text.len() > EXCERPT_BYTES - 4);
    let offset = cut[0]["offset"].as_u64().unwrap() as usize;
    assert_eq!(display.get(offset..offset + text.len()), Some(text));
}

// Rules: grep_excerpt
#[test]
fn grep_shows_a_record_larger_than_a_page_around_its_match() {
    let serial = serial();
    let text = transcript();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("pages", &text)]);
    let path = roots[0].path.join("pages.jsonl").display().to_string();
    let out = sessidx(
        &serial,
        &store.path,
        &roots,
        &["grep", "tailneedle", "--session", &path],
    )
    .output()
    .unwrap();
    within_page(&out.stdout);
    let rows = stream(&out, 0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["line_no"], 1);
    let display = displayed(text.lines().next().unwrap());
    assert!(display.len() > PAGE);
    assert_excerpt(&rows[0], &display, "tailneedle");
    assert_eq!(rows[1]["complete"], true);
    let note = "show leaves out is in show REFERENCE --raw";
    for (needle, cut) in [("tailneedle", true), ("absentneedle", false)] {
        let args = ["grep", needle, "--session", &path];
        let (page, _) = crate::common::text(&serial, &store.path, &roots, &args);
        assert_eq!(page.contains(note), cut, "{page}");
    }
}

#[test]
fn grep_shows_a_short_record_whole_and_cuts_on_character_boundaries() {
    let serial = serial();
    // Three-byte characters surround each long record's match, and the
    // window's lead, 64 bytes, starts inside one in two of them.
    let lines: Vec<String> = [
        "short utfneedle".to_owned(),
        format!("{}utfneedle{}", "词".repeat(1000), "语".repeat(1000)),
        format!("{} utfneedle{}", "词".repeat(1001), "语".repeat(1001)),
        format!("{}utfneedle{}", "词".repeat(1002), "语".repeat(1002)),
    ]
    .iter()
    .enumerate()
    .map(|(i, content)| json!({"type":"user","uuid":format!("u{i}"),"sessionId":"utf","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":content}}).to_string())
    .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("utf", &(lines.join("\n") + "\n"))]);
    let path = roots[0].path.join("utf.jsonl").display().to_string();
    let rows = stream(
        &sessidx(
            &serial,
            &store.path,
            &roots,
            &["grep", "utfneedle", "--session", &path],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(rows.len(), lines.len() + 1);
    for (row, line) in rows.iter().zip(&lines) {
        assert_excerpt(row, &displayed(line), "utfneedle");
    }
    assert!(rows[0].get("cut").is_none());
    // A long record's excerpt leads into its match by an eighth of a window,
    // less the part of a character that does not fit.
    for row in &rows[1..lines.len()] {
        let lead = row["text"].as_str().unwrap().find("utfneedle").unwrap();
        assert!(
            lead <= EXCERPT_BYTES / 8 && lead > EXCERPT_BYTES / 8 - 3,
            "{lead}"
        );
    }
}

#[test]
fn grep_moves_a_hit_that_does_not_fit_to_the_next_page() {
    let serial = serial();
    let text: String = (0..100)
        .map(|i| {
            let record = json!({"type":"user","uuid":format!("u{i}"),"sessionId":"pages","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":format!("pairneedle {}", "c".repeat(1000))}});
            format!("{record}\n")
        })
        .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("pages", &text)]);
    let path = roots[0].path.join("pages.jsonl").display().to_string();
    let pages = |args: &[&str], exit| {
        // Each page's rows with the byte length of each line.
        let mut pages: Vec<(Vec<Value>, Vec<usize>)> = Vec::new();
        let mut cursor = None;
        loop {
            assert!(pages.len() < 50, "paging does not advance");
            let mut args = args.to_vec();
            args.extend(
                cursor
                    .iter()
                    .flat_map(|c: &String| ["--cursor", c.as_str()]),
            );
            let out = sessidx(&serial, &store.path, &roots, &args)
                .output()
                .unwrap();
            within_page(&out.stdout);
            let rows = stream(&out, exit);
            let sizes = String::from_utf8_lossy(&out.stdout)
                .lines()
                .skip(1)
                .map(|l| l.len() + 1)
                .collect();
            cursor = rows.last().unwrap()["next"].as_str().map(str::to_owned);
            pages.push((rows, sizes));
            if cursor.is_none() {
                return pages;
            }
        }
    };
    let searched = |pages: &[(Vec<Value>, Vec<usize>)], key: &str| -> u64 {
        pages
            .iter()
            .map(|(p, _)| p.last().unwrap()["searched"][key].as_u64().unwrap())
            .sum()
    };
    let grep = pages(
        &["grep", "pairneedle", "--session", &path, "--limit", "1000"],
        0,
    );
    assert!(grep.len() > 2);
    let lines: Vec<u64> = grep
        .iter()
        .flat_map(|(p, _)| p.iter().filter_map(|r| r["line_no"].as_u64()))
        .collect();
    assert_eq!(lines, (1..=100).collect::<Vec<_>>());
    // A page ends only where little more would fit it.
    for (rows, sizes) in &grep[..grep.len() - 1] {
        let printed = sizes[..rows.len() - 1].iter().sum::<usize>();
        assert!(printed > PAGE * 3 / 4, "{printed} bytes");
    }
    // Each source range is counted on the page that returns or passes it.
    let all = pages(&["grep", "absentneedle", "--session", &path], 1);
    for key in ["records", "bytes"] {
        assert_eq!(searched(&grep, key), searched(&all, key), "{key}");
    }
    assert_eq!(searched(&all, "records"), 100);
    assert_eq!(searched(&all, "bytes"), text.len() as u64);
}

/// What does not fit is cut, and what fits to the byte is not.
// Rules: display_page
#[test]
fn a_page_that_is_exactly_full_stays_whole() {
    let record = |n: usize, filler: usize| {
        json!({"type":"user","uuid":format!("x{n:02}"),"sessionId":"exact","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":format!("fitneedle {}", "x".repeat(filler))}}).to_string() + "\n"
    };
    let mut two = serde_json::from_str::<Value>(&record(3, 0)).unwrap();
    two["type"] = json!("assistant");
    two["message"]["role"] = json!("assistant");
    two["message"]["content"] = json!([
        {"type":"text","text":"x".repeat(1000)},
        {"type":"tool_use","id":"y","name":"Bash","input":{"command":"true"}}
    ]);
    let log = record(0, 5000) + &record(1, 300) + &record(2, 300) + &format!("{two}\n");
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &[("exact", &log)]);
    for format in [Format::Text, Format::Json] {
        for (targets, raw) in [
            (&["exact:1"][..], false),
            (&["exact:1"], true),
            (&["exact:2-3"], false),
            (&["exact:2", "exact:3"], false),
        ] {
            let read = |bytes: usize| {
                let ask = Ask {
                    targets: targets.iter().map(|&target| target.into()).collect(),
                    raw,
                    ..Ask::default()
                };
                query::show(&store.db, &ask, Room { format, bytes }).unwrap()
            };
            let size = |bytes: usize| -> usize {
                let room = Room { format, bytes };
                read(bytes).blocks.iter().map(|b| room.len(b)).sum()
            };
            let full = size(PAGE);
            assert!(read(full).next.is_none(), "{targets:?}");
            assert_eq!(size(full), full);
            assert!(read(full - 1).next.is_some(), "{targets:?}");
            assert!(size(full - 1) < full);
        }
        // A text that starts the next page is whole there, too.
        let read = |bytes: usize, place: Option<query::Place>| {
            let ask = Ask {
                targets: vec!["exact:4".into()],
                place,
                ..Ask::default()
            };
            query::show(&store.db, &ask, Room { format, bytes }).unwrap()
        };
        let blocks = read(PAGE, None).blocks;
        let first = blocks[..2].iter().map(|b| format.render(b).len()).sum();
        let place = read(first, None).next.unwrap().place.unwrap();
        assert_eq!((place.ordinal, place.offset), (1, 0));
        let rest = read(PAGE, Some(place)).blocks;
        assert_eq!(json!(rest[1]), json!(blocks[2]));
        let mut grep = |bytes: usize| {
            let filters = Filters {
                session: Some("exact".into()),
                ..Filters::default()
            };
            let room = Room { format, bytes };
            let budget = std::time::Duration::from_secs(60);
            let (hits, _) =
                query::scan(&mut store.db, "fitneedle", &filters, 9, None, room, budget).unwrap();
            let size: usize = hits.iter().map(|hit| room.len(hit)).sum();
            (hits.len(), size)
        };
        let (_, full) = grep(PAGE);
        assert_eq!(grep(full), (3, full));
        assert_eq!(grep(full - 1).0, 2);
    }
}

/// The next page starts at a line, so what a conversation shows of one record
/// stands on one page.
// Rules: display_page
#[test]
fn a_page_of_a_conversation_ends_between_two_records() {
    let message = |n: usize, role: &str, content: Value| {
        json!({"type":role,"uuid":format!("k{n}"),"sessionId":"calls","timestamp":"2026-10-01T00:00:00Z","message":{"id":format!("m{n}"),"role":role,"content":content}}).to_string() + "\n"
    };
    let call = |tool: &str| json!({"type":"tool_use","id":tool,"name":tool,"input":{}});
    let answer = json!([{"type":"text","text":"I look."}, call("Bash")]);
    let calls: Vec<Value> = (0..8).map(|n| call(&format!("T{n}"))).collect();
    let log = message(1, "user", json!("a request"))
        + &message(2, "assistant", answer)
        + &message(3, "user", json!("thanks"))
        + &message(4, "assistant", json!(calls));
    let (_dir, store, _) = indexed_files(&CLAUDE, &[("calls", &log)]);
    let (here, blocks) = conversation_pages(&store, "calls");
    assert_eq!(here, "3 of 3 messages, lines 1 to 4 of 4");
    let tools = ":4 8 tool calls (T0 1, T1 1, T2 1, T3 1, T4 1, T5 1, other tools 2)\n";
    assert_eq!(blocks.last().unwrap(), tools);
}

#[test]
fn search_leaves_out_a_session_that_does_not_fit() {
    let serial = serial();
    // One long token keeps every session's BM25 score equal, so a longer
    // filler changes the page's size but not the order: newest first.
    let message = |session: &str, ts: &str, filler: usize| {
        format!(
            "{}\n",
            json!({"type":"user","uuid":format!("{session}-1"),"sessionId":session,"timestamp":ts,"message":{"role":"user","content":format!("fitneedle {}", "x".repeat(filler))}})
        )
    };
    let older: Vec<(String, String)> = (0..80)
        .map(|i| {
            let id = format!("s{i:03}");
            let ts = format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60);
            let line = message(&id, &ts, 1);
            (id, line)
        })
        .collect();
    let mut sessions: Vec<(&str, &str)> = older
        .iter()
        .map(|(id, line)| (id.as_str(), line.as_str()))
        .collect();
    sessions.push(("exact", ""));
    let (_dir, store, roots) = indexed_files(&CLAUDE, &sessions);
    let file = roots[0].path.join("exact.jsonl");
    let search = |filler: usize| {
        fs::write(&file, message("exact", "2026-10-02T00:00:00Z", filler)).unwrap();
        let out = sessidx(
            &serial,
            &store.path,
            &roots,
            &["search", "fitneedle", "--limit", "1000"],
        )
        .output()
        .unwrap();
        (within_page(&out.stdout), stream(&out, 0))
    };
    let ids = |rows: &[Value]| -> Vec<String> {
        rows.iter()
            .filter_map(|r| r["session_id"].as_str().map(str::to_owned))
            .collect()
    };
    let (_, first) = search(1);
    let end = first.last().unwrap();
    assert_eq!(ids(&first)[0], "exact");
    assert!(ids(&first).len() < 81);
    assert_eq!(end["matched_sessions"], 81);
    assert_eq!(end["ended_by"], "page_size");
    assert_eq!(end["complete"], false);
    // At a limit of exactly the sessions that fit, a higher one would return
    // the same page, so the page size still ended it.
    let fit = ids(&first).len().to_string();
    let out = sessidx(
        &serial,
        &store.path,
        &roots,
        &["search", "fitneedle", "--limit", &fit],
    )
    .output()
    .unwrap();
    assert_eq!(stream(&out, 0).last().unwrap()["ended_by"], "page_size");
}

// Rules: page_status
#[test]
fn a_lookup_cut_to_its_first_line_still_states_its_status() {
    let serial = serial();
    let text = transcript();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("pages", &text)]);
    let path = roots[0].path.join("pages.jsonl").display().to_string();
    for (args, more) in [
        (
            vec!["grep", "searchneedle", "--session", &path, "--limit", "1"],
            json!(true),
        ),
        (vec!["show", "pages:3-4", "--full"], json!(true)),
        (vec!["search", "short"], json!(false)),
    ] {
        let out = sessidx(&serial, &store.path, &roots, &args)
            .output()
            .unwrap();
        // What `| head -n 1` leaves an agent.
        let text = String::from_utf8_lossy(&out.stdout);
        let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["type"], "begin", "{args:?}");
        assert_eq!(first["complete"], more == false, "{args:?}");
        assert_eq!(first["more"], more, "{args:?}");
        assert_eq!(first["returned"], stream(&out, 0).len() - 1, "{args:?}");
    }
}
