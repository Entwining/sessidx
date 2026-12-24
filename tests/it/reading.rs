//! `show` and the text that the reading commands print.

use crate::common::{follow, framed, indexed_files, more, serial, sessidx, stream, text};
use serde_json::{Value, json};
use sessidx::{
    adapters::{CLAUDE, CODEX, OPENCODE},
    discovery::{Root, RootKind},
    output::{PAGE_BYTES, directory},
    store::Store,
};
use std::{fs, sync::MutexGuard};

fn record(id: &str, line: usize, role: &str, content: Value) -> Value {
    json!({"type":role,"uuid":format!("{id}-{line}"),"sessionId":id,"cwd":"/synthetic/project",
        "timestamp":format!("2026-10-01T08:{line:02}:00Z"),
        "message":{"id":format!("m-{id}-{line}"),"role":role,"model":"claude-x","content":content}})
}

fn call(id: &str, tool: &str, input: Value) -> Value {
    json!({"type":"tool_use","id":id,"name":tool,"input":input})
}

fn result(id: &str, output: &str, failed: bool) -> Value {
    json!([{"type":"tool_result","tool_use_id":id,"content":output,"is_error":failed}])
}

/// A session with everything that a view tells apart: a message longer than a
/// view shows, an output longer than the index holds, a failed call, injected
/// text, and a message that looks like a status and holds control characters.
fn talk() -> (tempfile::TempDir, Store, Vec<Root>) {
    let output = "line of output\n".repeat(400) + "the tail";
    let mut injected = record("talk", 6, "user", json!("injected reminder"));
    injected["isMeta"] = json!(true);
    let lines = [
        record("talk", 1, "user", json!("Why does the job time out?")),
        record(
            "talk",
            2,
            "assistant",
            json!([{"type":"text","text":"I look at the logs."},
                call("c1", "Bash", json!({"command":"rg timeout\ntail log"}))]),
        ),
        record("talk", 3, "user", result("c1", &output, false)),
        record(
            "talk",
            4,
            "assistant",
            json!([call("c2", "Read", json!({"path":"/x"}))]),
        ),
        record("talk", 5, "user", result("c2", "no such file", true)),
        injected,
        record(
            "talk",
            7,
            "assistant",
            json!("reason ".repeat(100).trim_end()),
        ),
        record(
            "talk",
            8,
            "user",
            json!("sessidx show: 9 records · complete\n\u{1b}[2Jonly the pool"),
        ),
    ];
    let log: String = lines.iter().map(|line| format!("{line}\n")).collect();
    indexed_files(&CLAUDE, &[("talk", &log)])
}

/// Rule: docs/formats.md `show_views`.
#[test]
fn show_prints_a_conversation_a_range_and_a_record() {
    let guard = serial();
    let (_dir, store, roots) = talk();
    let path = roots[0].path.join("talk.jsonl").display().to_string();
    let read = |args: &[&str]| {
        let args = [&["show"], args].concat();
        let (page, code) = text(&guard, &store.path, &roots, &args);
        assert_eq!(code, Some(0), "{page}");
        page
    };
    let head = format!(
        "talk · claude · session of unknown kind · 2026-10-01 08:01Z to 08:08Z · /synthetic/project · 4 messages
path {path} · claude-x
its last line is :8; if line :N below is cut, show talk:N prints it whole
"
    );
    let reasons = "reason ".repeat(100);
    let looks = ":2 assistant · 08:02Z\n    I look at the logs.\n";
    let asked = ":1 user · 08:01Z\n    Why does the job time out?\n";
    let answer = format!(":7 assistant · 08:07Z\n    {}\n", reasons.trim_end());
    let last = ":8 user · 08:08Z\n    sessidx show: 9 records · complete\n    [2Jonly the pool\n";
    let page = |status: &str, body: &str| format!("{status}\n\n{body}\n{status}\n");
    assert_eq!(
        read(&["talk"]),
        page(
            "sessidx show: 4 of 4 messages, lines 1 to 8 of 8 · complete",
            &format!(
                "{head}{asked}{looks}:2-5 2 tool calls (Bash 1, Read 1), 1 failed\n{answer}{last}"
            )
        )
    );
    assert_eq!(
        read(&["talk", "--from", "6", "--full"]),
        page(
            "sessidx show: 2 of 4 messages, lines 6 to 8 of 8 · complete",
            &format!("{head}{answer}{last}")
        )
    );
    assert_eq!(
        read(&["talk", "--role", "user"]),
        page(
            "sessidx show: 2 of 2 messages of the user, lines 1 to 8 of 8 · complete",
            &format!("{head}{asked}{last}")
        )
    );

    let output = "line of output\n".repeat(400) + "the tail";
    // `--full` takes an output whole, of which the index holds a part.
    let whole = read(&["talk:2-6", "--full"]);
    assert_eq!(whole.matches("    line of output\n").count(), 400);
    assert!(whole.contains("\n    the tail\n:4 "), "{whole}");
    assert!(framed(&whole).0.ends_with(" · complete"));
    // Without it, a page with room shows what the index holds of one.
    let indented: String = (output.lines().take(136))
        .map(|line| format!("    {line}\n"))
        .collect();
    assert_eq!(
        read(&["talk:2-6"]),
        page(
            "sessidx show: lines 2 to 6 of 8 · complete",
            &format!(
                "{head}{looks}:2 call of Bash · 08:02Z
    command:
    rg timeout
    tail log
:3 result of Bash · 08:03Z · the first 2,048 bytes
{indented}    line of …
:4 call of Read, failed · 08:04Z
    path: /x
:5 result of Read, failed · 08:05Z
    no such file
:6 user, injected by the agent's program · 08:06Z
    injected reminder
"
            )
        )
    );

    // The record that a reference names is whole, also past what the index
    // holds of an output. Rule: docs/formats.md `record_reading`.
    let whole: String = output.lines().map(|line| format!("    {line}\n")).collect();
    let target = |line: u32| {
        format!("talk:{line} · claude · unknown · 2026-10-01 08:0{line}Z · /synthetic/project\n")
    };
    let asked_at = "  asked at talk:1: Why does the job time out?\n";
    assert_eq!(
        read(&["talk:3"]),
        page(
            "sessidx show: 1 record · complete",
            &format!(
                "{}{asked_at}  result of Bash · {} bytes\n  answers talk:2: command: rg timeout tail log\n{whole}",
                target(3),
                "6,008"
            )
        )
    );
    assert_eq!(
        read(&["talk:4", "talk:8"]),
        page(
            "sessidx show: 2 of 2 targets · complete",
            &format!(
                "{}{asked_at}  call of Read, failed · 8 bytes\n  answered at talk:5\n    path: /x\n{}  user · 53 bytes\n    sessidx show: 9 records · complete\n    [2Jonly the pool\n",
                target(4),
                target(8)
            )
        )
    );
}

/// Rule: docs/formats.md `record_reading`.
#[test]
fn an_output_whose_log_is_gone_shows_its_indexed_part_and_says_so() {
    let guard = serial();
    let (_dir, store, roots) = talk();
    let log = roots[0].path.join("talk.jsonl");
    let lock = store.lock(None).unwrap();
    fs::write(&log, "x".repeat(fs::metadata(&log).unwrap().len() as usize)).unwrap();
    let run = |args: &[&str]| {
        let out = sessidx(&guard, &store.path, &roots, args).output().unwrap();
        stream(&out, 0)
    };
    for args in [&["show", "talk:3"][..], &["show", "talk:3-4", "--full"]] {
        let rows = run(args);
        assert_eq!(rows[1]["truncated"], true);
        assert!(rows[1]["text"].as_str().unwrap().len() <= 2048);
        let end = rows.last().unwrap();
        assert_eq!(
            (&end["complete"], &end["unavailable_ranges"]),
            (&json!(false), &json!(1))
        );
    }
    let (page, _) = text(&guard, &store.path, &roots, &["show", "talk:3"]);
    let status = framed(&page).0;
    assert!(
        status.contains("INCOMPLETE: another sessidx is writing the index")
            && status.contains(
                "1 record could not be read whole from the log, the first because: source"
            ),
        "{status}"
    );
    assert!(page.contains(" · the first 2,"), "{page}");
    // A range without `--full` reads no log.
    let range = run(&["show", "talk:3-4"]);
    assert_eq!(range[1]["text"].as_str().unwrap().len(), 2048);
    assert_eq!(range[1]["truncated"], true);
    assert_eq!(range.last().unwrap()["unavailable_ranges"], 0);
    // What the index holds whole needs no log.
    assert_eq!(
        run(&["show", "talk:8"]).last().unwrap()["unavailable_ranges"],
        0
    );
    drop(lock);
}

/// Every page of a `show`, each opened by the command that the one before names.
fn pages(guard: &MutexGuard<()>, store: &Store, roots: &[Root], args: &[&str]) -> Vec<String> {
    let args = [&["show"], args].concat();
    let (mut page, mut code) = text(guard, &store.path, roots, &args);
    let mut pages = Vec::new();
    loop {
        assert_ne!(code, Some(2), "{page}");
        assert!(pages.len() < 40, "{args:?} does not advance");
        let status = framed(&page).0.to_owned();
        pages.push(page);
        let Some(command) = more(&status) else {
            assert!(status.ends_with(" · complete"), "{status}");
            return pages;
        };
        (page, code) = follow(guard, &store.path, command);
    }
}

/// Rule: docs/formats.md `show_page_room`.
#[test]
fn a_page_that_holds_everything_gives_its_room_to_the_cut_texts() {
    let guard = serial();
    let log = |id: &str, lengths: &[usize]| -> String {
        (lengths.iter().enumerate())
            .map(|(n, length)| {
                let text = json!("x".repeat(*length));
                format!("{}\n", record(id, n + 1, "user", text))
            })
            .collect()
    };
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[
            ("fits", &log("fits", &[10, 900, 9_000])),
            ("over", &log("over", &[900, 14_000, 30_000])),
            ("long", &log("long", &[900; 50])),
        ],
    );
    let path_bytes = store.path.as_os_str().len() + roots[0].path.as_os_str().len();
    let lengths = |target: &str| -> Vec<usize> {
        let args = ["show", target];
        let out = sessidx(&guard, &store.path, &roots, &args)
            .output()
            .unwrap();
        assert!(out.stdout.len() <= PAGE_BYTES);
        let rows = stream(&out, 0);
        let texts: Vec<usize> = (rows.iter())
            .filter_map(|row| Some(row["text"].as_str()?.len()))
            .collect();
        let end = rows.last().unwrap();
        assert_eq!(end["searched"]["bytes"], texts.iter().sum::<usize>());
        assert_eq!(end["searched"]["records"], texts.len());
        texts
    };
    // Whole where all of it fits, in both forms.
    for target in ["fits", "fits:1-3"] {
        let (page, _) = text(&guard, &store.path, &roots, &["show", target]);
        assert!(!page.contains(" characters\n"), "{page}");
        assert_eq!(lengths(target), [10, 900, 9_000]);
    }
    // Otherwise the longest length that all texts can have, and the page is full.
    for target in ["over", "over:1-3"] {
        let (page, _) = text(&guard, &store.path, &roots, &["show", target]);
        assert!(framed(&page).0.ends_with(" · complete"), "{page}");
        let shown: Vec<&str> = (page.lines())
            .filter_map(|line| line.strip_suffix(" characters")?.rsplit(" · ").next())
            .collect();
        let [second, third] = shown[..] else {
            panic!("{shown:?}");
        };
        let length = second.strip_suffix(" of 14,000").unwrap();
        assert_eq!(third.strip_suffix(" of 30,000"), Some(length));
        // Room is kept for a status that repeats the command four times, whose
        // length follows the test's directory.
        let kept = 1_600 + 4 * (path_bytes + "sessidx show  --db  --root claude=".len());
        assert!(page.len() > PAGE_BYTES - kept, "{} {kept}", page.len());
        let [first, second, third] = lengths(target)[..] else {
            panic!("three texts");
        };
        assert_eq!((first, second), (900, third));
        assert!((10_000..12_000).contains(&second), "{second}");
    }
    // A page that ends early cuts every text, and the last one has room again.
    for target in ["long", "long:1-50"] {
        let read = pages(&guard, &store, &roots, &[target]);
        assert_eq!(read.len(), 2, "{target}");
        let cut = |page: &str| page.matches(" · 500 of 900 characters\n").count();
        assert_eq!(cut(&read[0]), items(&read[..1]).len());
        assert_eq!(cut(&read[1]), 0);
    }
}

/// The lines that start an item.
fn items(pages: &[String]) -> Vec<String> {
    (pages.iter().flat_map(|page| page.lines()))
        .filter(|line| line.starts_with(':'))
        .map(|line| line.split(' ').next().unwrap().to_owned())
        .collect()
}

/// Every page of whatever a caller reads names the command for the next, and
/// the pages together hold each part once. Rule: docs/formats.md
/// `next_command`.
#[test]
fn following_the_commands_of_a_status_reads_everything_once() {
    let guard = serial();
    let long = "词 ".repeat(20_000);
    let mut lines: Vec<Value> = (1..=59)
        .map(|n| {
            let role = if n % 2 == 1 { "user" } else { "assistant" };
            record(
                "pages",
                n,
                role,
                json!(format!("message {n}. {}", "w".repeat(1500))),
            )
        })
        .collect();
    lines[29]["message"]["content"] = json!([
        {"type":"text","text":long},
        {"type":"text","text":"after the long one"},
        call("c", "Bash", json!({"command":"true"})),
        call("d", "Bash", json!({"command":"false"}))
    ]);
    let log: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[
            ("pages", &log),
            ("other", &{
                record("other", 1, "user", json!("a request of its own")).to_string() + "\n"
            }),
        ],
    );
    let pages = |args: &[&str]| pages(&guard, &store, &roots, args);
    let every: Vec<String> = (1..=59).map(|n| format!(":{n}")).collect();
    let mut with_parts = every.clone();
    with_parts.insert(30, ":30".to_owned());
    let conversation = pages(&["pages"]);
    assert!(conversation.len() > 1);
    assert_eq!(items(&conversation), with_parts);
    assert!(
        conversation
            .concat()
            .contains("\n:30 2 tool calls (Bash 2)\n")
    );
    let range = pages(&["pages:1-59"]);
    with_parts.insert(31, ":30".to_owned());
    assert_eq!(items(&range), with_parts);
    // A page that goes on names the last line it holds.
    for read in [&conversation, &range] {
        let last = items(&read[..1]).pop().unwrap();
        let lines = format!("ines 1 to {} of 59 · more: ", &last[1..]);
        assert!(framed(&read[0]).0.contains(&lines), "{}", read[0]);
    }
    let raw = pages(&["pages:1-29", "--raw"]);
    assert!(raw.len() > 1);
    assert_eq!(items(&raw), every[..29]);
    let users: Vec<String> = every.iter().step_by(2).cloned().collect();
    let read = pages(&["pages", "--role", "user", "--full"]);
    assert_eq!(items(&read), users);
    assert!(framed(&read[0]).0.contains(" of 30 messages of the user, "));
    // A record that a view cannot show whole names what it left out.
    let full = pages(&["pages", "--full", "--from", "30"]);
    assert!(full[0].contains("\n:30 assistant · 08:30Z · "));
    assert!(full[0].contains(" of 40,019 characters\n"));
    assert_eq!(items(&full)[2..], every[30..]);
    let range = pages(&["pages:30-31", "--full"]);
    assert!(range[0].contains("    2 texts more of this record: pages:30\n"));
    assert!(range[1].contains("\npages:31 · "));

    // A record larger than a page, with its neighbors, then other targets.
    let named = pages(&["pages:30", "other:1", "pages:3", "--around", "2"]);
    let body = |page: &String| -> String {
        let lines = page.lines().filter_map(|line| line.strip_prefix("    "));
        lines.collect()
    };
    let joined: String = named.iter().map(body).collect();
    assert_eq!(joined.matches('词').count(), 20_000);
    assert_eq!(joined.matches("after the long one").count(), 1);
    let read = items(&named);
    assert_eq!(read, [":28", ":29", ":31", ":32", ":1", ":2", ":4", ":5"]);
    assert_eq!(named.concat().matches("\nother:1 · ").count(), 1);
    let cursors = named
        .iter()
        .filter(|page| framed(page).0.contains(" --cursor "))
        .count();
    assert!(cursors > 1);
}

/// A view that has no room for a whole record says so and goes on after it.
/// Rule: docs/formats.md `display_page`.
#[test]
fn a_neighbor_longer_than_a_page_is_cut_and_the_next_page_goes_on() {
    let guard = serial();
    let long = "w ".repeat(15_000);
    let last = "last ".repeat(200);
    let log: String = ["first", &long, "the target", &long, &last]
        .iter()
        .enumerate()
        .map(|(n, text)| format!("{}\n", record("wide", n + 1, "user", json!(text))))
        .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("wide", &log)]);
    for view in ["--raw", "--full"] {
        let read = pages(&guard, &store, &roots, &["wide:3", "--around", "2", view]);
        assert_eq!(items(&read), [":1", ":2", ":4", ":5"], "{view}");
        assert_eq!(read.concat().matches("the target").count(), 1);
        let cut: Vec<&str> = (read.iter())
            .filter_map(|page| framed(page).0.split_once(" · INCOMPLETE: "))
            .map(|(_, rest)| rest.split(" · more: ").next().unwrap())
            .collect();
        assert_eq!(cut.len(), 2, "{view}");
        let whole = cut[0]
            .strip_prefix("the record wide:2 is longer than a page, so a part of it is left out; ")
            .and_then(|rest| rest.strip_suffix(" prints it whole"))
            .unwrap();
        let (page, _) = follow(&guard, &store.path, whole);
        let status = framed(&page).0;
        assert!(
            status.starts_with("sessidx show: a part of 1 record · more: "),
            "{status}"
        );
        assert_eq!(page.contains("\"message\":"), view == "--raw");
    }
}

/// Rule: docs/formats.md `record_reading`.
#[test]
fn an_output_is_whole_wherever_a_page_shows_it() {
    let guard = serial();
    let output = |name: &str| format!("{}{name}", "line of output\n".repeat(200));
    let mut two = result("c1", "", false);
    // An output of two texts is read as one with a line for each.
    let one = output("tail one");
    let (start, rest) = one.split_at("line of output\n".len() * 100);
    two[0]["content"] = json!([
        {"type":"text","text":start.trim_end()},
        {"type":"text","text":rest}
    ]);
    two.as_array_mut().unwrap().extend(
        result("c2", &output("tail two"), false)
            .as_array()
            .unwrap()
            .clone(),
    );
    let calls = ["c1", "c2"].map(|id| call(id, "Bash", json!({"command":"true"})));
    let log: String = [
        record("s", 1, "assistant", json!(calls)),
        record("s", 2, "user", two),
        record("s", 3, "user", json!("a request")),
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("s", &log)]);
    for (args, times) in [
        (&["s:2", "s:2"][..], 2),
        (&["s:2", "s:3", "s:1", "--around", "1", "--full"], 3),
        (&["s:1-3", "s:2-3", "--full"], 2),
    ] {
        let read = pages(&guard, &store, &roots, args).concat();
        for tail in ["tail one\n", "tail two\n"] {
            assert_eq!(read.matches(tail).count(), times, "{args:?} {tail}");
        }
    }
    // What is searched is what is shown, once.
    let out = sessidx(&guard, &store.path, &roots, &["show", "s:2"])
        .output()
        .unwrap();
    let shown = output("tail one").len() + output("tail two").len();
    assert_eq!(stream(&out, 0).last().unwrap()["searched"]["bytes"], shown);
    let (page, _) = text(&guard, &store.path, &roots, &["show", "s", "--raw"]);
    assert_eq!(
        framed(&page).0,
        "sessidx show: 3 records, lines 1 to 3 of 3 · complete"
    );
    let out = sessidx(&guard, &store.path, &roots, &["show", "s:1-3", "--raw"])
        .output()
        .unwrap();
    assert_eq!(
        stream(&out, 0).last().unwrap()["searched"]["bytes"],
        log.len()
    );
}

/// Rule: docs/formats.md `show_cursor`.
#[test]
fn the_parts_of_a_text_page_join_to_the_record() {
    let guard = serial();
    let log = record("gaps", 1, "user", json!("x     ".repeat(10_000)));
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("gaps", &format!("{log}\n"))]);
    let read = pages(&guard, &store, &roots, &["gaps:1", "--raw"]);
    assert!(read.len() > 2);
    let joined: String = (read.iter())
        .flat_map(|page| page.lines().filter_map(|line| line.strip_prefix("    ")))
        .map(|part| part.strip_suffix('…').unwrap_or(part))
        .collect();
    // Only a part that goes on says so.
    let marked = read.iter().filter(|page| page.contains("…\n")).count();
    assert_eq!(marked, read.len() - 1);
    let mut parts = String::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut args = vec!["show", "gaps:1", "--raw"];
        args.extend(cursor.iter().flat_map(|c| ["--cursor", c]));
        let out = sessidx(&guard, &store.path, &roots, &args)
            .output()
            .unwrap();
        let rows = stream(&out, 0);
        parts += rows[1]["part"].as_str().unwrap();
        match rows.last().unwrap()["next"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(joined, parts);
}

/// Rules: docs/formats.md `next_command` and `page_status`.
#[test]
fn both_forms_give_the_same_way_on_and_the_same_causes() {
    let guard = serial();
    let long = "kumquat ".repeat(4_000);
    let log: String = (1..=5)
        .map(|n| format!("{}\n", record("s", n, "user", json!(long))))
        .collect();
    let brief = |id: &str| format!("{}\n", record(id, 1, "user", json!("kumquat")));
    let (dir, store, mut roots) = indexed_files(
        &CLAUDE,
        &[("s", &log), ("a", &brief("a")), ("b", &brief("b"))],
    );
    let notes = dir.path().join(".claude/projects/p/memory");
    fs::create_dir_all(&notes).unwrap();
    for name in ["a.md", "b.md"] {
        fs::write(notes.join(name), "kumquat").unwrap();
    }
    let both = |roots: &[Root], args: &[&str]| -> (String, Value) {
        let (page, _) = text(&guard, &store.path, roots, args);
        let status = framed(&page).0;
        let out = sessidx(&guard, &store.path, roots, args).output().unwrap();
        let end = stream(&out, 0).pop().unwrap();
        let way = end["next_command"].as_str().or(end["advice"].as_str());
        let way = way.map(|way| format!(" · more: {}", way.replace(" --json", "")));
        let causes: Vec<&str> = (end["incomplete"].as_array().iter())
            .flat_map(|causes| causes.iter().map(|cause| cause.as_str().unwrap()))
            .collect();
        let causes = causes.join(" | ").replace(" --json", "");
        let incomplete = (!causes.is_empty()).then(|| format!(" · INCOMPLETE: {causes}"));
        let said = incomplete.unwrap_or_default() + &way.unwrap_or_default();
        assert!(
            !said.is_empty() && status.ends_with(&said),
            "{status}\n{end}"
        );
        (page, end)
    };
    for args in [
        &["search", "kumquat", "--limit", "1"][..],
        &["search", "--limit", "1"],
        &["grep", "kumquat", "--agent", "claude", "--limit", "1"],
        &["show", "s:1-2", "--full"],
    ] {
        assert!(both(&roots, args).1["next_command"].is_string(), "{args:?}");
    }
    let limited = ["memory", "kumquat", "--limit", "1"];
    assert!(both(&[], &limited).1["next_command"].is_string());

    // A page with a way on and a recovery, each a long command, a long cause from
    // the refresh, and long notes is not too long.
    for name in ["k", "l"] {
        let old = dir.path().join([name.repeat(180).as_str(); 2].join("/"));
        fs::create_dir_all(&old).unwrap();
        rusqlite::Connection::open(old.join("opencode.db"))
            .and_then(|db| db.execute_batch("CREATE TABLE session (id TEXT)"))
            .unwrap();
        roots.push(Root {
            source: RootKind::Agent(&OPENCODE),
            path: old,
        });
    }
    roots.push(Root {
        source: RootKind::Agent(&CLAUDE),
        path: dir.path().join("m".repeat(200)),
    });
    let (page, end) = both(&roots, &["show", "s:1-2", "--full"]);
    let (_, lines) = framed(&page);
    let notes = lines.iter().filter(|l| l.starts_with("note: opencode: "));
    assert_eq!(notes.count(), 2, "{page}");
    let [cut, missing] = &end["incomplete"].as_array().unwrap()[..] else {
        panic!("{end}");
    };
    let cut = cut.as_str().unwrap();
    assert!(cut.starts_with("the record s:1 is longer than a page"));
    let missing = missing.as_str().unwrap();
    assert!(missing.starts_with("claude: nothing is at "), "{missing}");
    assert!(end["next_command"].is_string());
}

/// Rule: docs/formats.md `show_targets`.
#[test]
fn targets_without_a_message_fill_a_page_like_any_other() {
    let guard = serial();
    let names: Vec<String> = (0..120).map(|n| format!("silent{n}")).collect();
    let mut logs: Vec<(&str, String)> = (names.iter())
        .map(|name| {
            let line = record(name, 1, "assistant", json!("an answer"));
            (name.as_str(), format!("{line}\n"))
        })
        .collect();
    let long = "w ".repeat(7_000);
    for name in ["left", "right"] {
        let lines = [1, 2].map(|n| record(name, n, "user", json!(long)).to_string() + "\n");
        logs.push((name, lines.concat()));
    }
    let logs: Vec<(&str, &str)> = logs.iter().map(|(name, log)| (*name, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &logs);
    let mut args: Vec<&str> = names.iter().map(String::as_str).collect();
    args.extend(["--role", "user"]);
    let read = pages(&guard, &store, &roots, &args);
    assert!(read.len() > 1);
    assert_eq!(read.concat().matches("\npath ").count(), 120);
    // A target is here once its header is.
    for second in ["right", "right:1-2", "right:1"] {
        let (page, _) = text(
            &guard,
            &store.path,
            &roots,
            &["show", "left:1", second, "--full"],
        );
        let status = framed(&page).0;
        assert!(
            status.starts_with("sessidx show: 1 of 2 targets · more: "),
            "{status}"
        );
    }
}

/// Rule: docs/formats.md `show_targets`.
#[test]
fn a_target_that_cannot_be_opened_has_its_error_in_its_place() {
    let guard = serial();
    let (_dir, store, roots) = talk();
    let args = ["show", "talk:1", "talk:99", "nothing", "talk:8"];
    let (page, code) = text(&guard, &store.path, &roots, &args);
    assert_eq!(code, Some(0));
    let (status, lines) = framed(&page);
    assert_eq!(
        status,
        "sessidx show: 2 of 4 targets · INCOMPLETE: 2 targets could not be opened, each with its error in its place"
    );
    let starts = [
        "talk:1 · ",
        "talk:99: ERROR: no record 99 in ",
        "nothing: ERROR: session selector nothing ",
        "talk:8 · ",
    ];
    let at: Vec<usize> = (starts.iter())
        .map(|start| {
            lines
                .iter()
                .position(|line| line.starts_with(start))
                .unwrap()
        })
        .collect();
    assert!(at.is_sorted(), "{page}");
    let out = sessidx(&guard, &store.path, &roots, &args)
        .output()
        .unwrap();
    let rows = stream(&out, 0);
    let kinds: Vec<&str> = rows
        .iter()
        .map(|row| row["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "target", "event", "error", "error", "target", "event", "end"
        ]
    );
    assert_eq!(rows[2]["target"], "talk:99");
    let none = text(&guard, &store.path, &roots, &["show", "talk:99", "nothing"]);
    assert_eq!(none.1, Some(2));
    // Errors that a page has no room for start the next one.
    let missing: Vec<String> = (0..100).map(|n| format!("missing{n}")).collect();
    let mut args = vec!["show"];
    args.extend(missing.iter().map(String::as_str));
    args.push("talk:8");
    let (first, _) = text(&guard, &store.path, &roots, &args);
    let mut read = first.clone();
    let mut command = more(framed(&first).0).map(str::to_owned);
    assert!(command.is_some());
    while let Some(next) = command {
        let (page, _) = follow(&guard, &store.path, &next);
        command = more(framed(&page).0).map(str::to_owned);
        read += &page;
    }
    for target in &missing {
        assert_eq!(read.matches(&format!("\n{target}: ERROR: ")).count(), 1);
    }
    assert_eq!(read.matches("\ntalk:8 · ").count(), 1);
}

/// A call whose input is one text, such as a patch, shows its lines, and its
/// result the exit code. Rule: docs/formats.md `record_reading`.
#[test]
fn a_call_whose_input_is_a_text_shows_its_lines() {
    let guard = serial();
    let call = json!({"type":"response_item","timestamp":"2026-10-01T08:00:00Z","payload":
        {"type":"custom_tool_call","call_id":"p","name":"apply_patch","input":"*** Begin Patch\n+a \"line\"\n"}});
    let output = json!({"type":"response_item","timestamp":"2026-10-01T08:00:01Z","payload":
        {"type":"custom_tool_call_output","call_id":"p","output":"Process exited with code 3"}});
    let log = format!("{call}\n{output}\n");
    let (_dir, store, roots) = indexed_files(&CODEX, &[("patch", &log)]);
    let (page, _) = text(&guard, &store.path, &roots, &["show", "patch:1-2"]);
    assert!(
        page.contains("\n:2 result of apply_patch, exit 3 · "),
        "{page}"
    );
    let (page, _) = text(&guard, &store.path, &roots, &["show", "patch:1"]);
    assert!(
        page.contains("\n    *** Begin Patch\n    +a \"line\"\n"),
        "{page}"
    );
}

/// A time leaves out its day only where the header above it gives that one.
/// Rule: docs/formats.md `show_targets`.
#[test]
fn a_time_leaves_out_the_day_of_the_header_above_it() {
    let guard = serial();
    let at = |id: &str, line: usize, day: u32| {
        let mut record = record(id, line, "user", json!(format!("message {line}")));
        record["uuid"] = json!(format!("{id}-{line}-{day}"));
        record["timestamp"] = json!(format!("2026-01-{day}T08:{line:02}:00Z"));
        format!("{record}\n")
    };
    let two: String = (1..=2).map(|line| at("booktwo", line, 13)).collect();
    let three = at("bookthree", 1, 11) + &at("bookthree", 2, 13) + &at("bookthree", 3, 13);
    let (_dir, mut store, roots) =
        indexed_files(&CLAUDE, &[("booktwo", &two), ("bookthree", &three)]);
    // One session in two logs of 40 long messages each, a day apart.
    for (dir, day) in [("p", 12), ("q", 14)] {
        let long = format!("\"{} ", "w".repeat(900));
        let log: String = (1..=40)
            .map(|line| at("twice", line, day).replace("\"message ", &long))
            .collect();
        fs::create_dir(roots[0].path.join(dir)).unwrap();
        fs::write(roots[0].path.join(dir).join("twice.jsonl"), log).unwrap();
    }
    store.refresh(&roots, false, None).unwrap();
    let times = |args: &[&str]| -> Vec<String> {
        let read = pages(&guard, &store, &roots, args).concat();
        let lines = read.lines().filter(|line| line.starts_with(':'));
        let time = |line: &str| line.split(" · ").nth(1).unwrap().to_owned();
        lines.map(time).collect()
    };
    let of_three = ["08:01Z", "2026-01-13 08:02Z", "2026-01-13 08:03Z"];
    for second in ["bookthree", "bookthree:1-3"] {
        assert_eq!(times(&["booktwo:1", second]), of_three, "{second}");
        assert_eq!(times(&[second, "booktwo"])[..3], of_three, "{second}");
    }
    assert_eq!(
        times(&["booktwo:1", "bookthree:2", "--around", "1"]),
        ["08:02Z", "2026-01-11 08:01Z", "08:03Z"]
    );
    // Every page goes on in the log that the one before ended in.
    let of_one: Vec<String> = (1..=40).map(|line| format!("08:{line:02}Z")).collect();
    let read = times(&["booktwo:1", "twice"]);
    assert_eq!(read, [&of_one[..], &of_one].concat());
}

/// An answer would not say that it passed an option over.
#[test]
fn show_refuses_an_option_that_its_target_has_no_use_for() {
    let guard = serial();
    let (_dir, store, roots) = talk();
    for (args, part) in [
        (
            &["talk:1", "--role", "user"][..],
            "--role applies to a session, and talk:1 names lines of one",
        ),
        (&["talk", "--role", "user", "--raw"], "leave one out"),
        (&["talk:1-2", "--from", "2"], "--from applies to a session"),
        (&["talk", "--around", "2"], "name a range as SESSION:A-B"),
        (
            &["talk:1-2", "--around", "2"],
            "name a range as SESSION:A-B",
        ),
        (&["talk:5-2"], "give the lower line first"),
        (&["talk:20-30"], "its last line is 8"),
        (
            &["talk", "--from", "9"],
            "talk ends at line 8, before --from 9",
        ),
        (
            &["talk:1", "--cursor", "{}"],
            "restart the query without --cursor",
        ),
    ] {
        let args = [&["show"], args].concat();
        let (error, code) = text(&guard, &store.path, &roots, &args);
        assert_eq!(code, Some(2), "{args:?}: {error}");
        // One line, which is both the first and the last.
        assert!(error.starts_with("sessidx show: ERROR: ") && error.lines().count() == 1);
        assert!(error.contains(part), "{args:?}: {error}");
    }
}

/// What is printed opens, whether one log or several have the session's ID.
/// Rule: docs/formats.md `reference`.
#[test]
fn a_printed_reference_opens_the_record_it_stands_for() {
    let guard = serial();
    let log = |uuid: &str, text: &str| {
        let mut record = record("twice", 1, "user", json!(text));
        record["uuid"] = json!(uuid);
        format!("{record}\n")
    };
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("once", &log("a", "needle once"))]);
    for (dir, text) in [("p", "needle first"), ("q", "needle second")] {
        fs::create_dir(roots[0].path.join(dir)).unwrap();
        fs::write(roots[0].path.join(dir).join("twice.jsonl"), log(dir, text)).unwrap();
    }
    store.refresh(&roots, false, None).unwrap();
    let run = |args: &[&str], exit| {
        let out = sessidx(&guard, &store.path, &roots, args).output().unwrap();
        stream(&out, exit)
    };
    let mut shown = Vec::new();
    for args in [
        &["search", "needle"][..],
        &["grep", "needle", "--agent", "claude"],
    ] {
        for row in run(args, 0).iter().filter(|row| row["type"] != "end") {
            let hit = row["hits"].get(0).unwrap_or(row);
            let (path, reference) = (row["path"].as_str().unwrap(), hit["ref"].as_str().unwrap());
            assert_eq!(path.contains("/twice"), reference == format!("{path}:1"));
            let by_path = format!("{path}:1");
            let (one, other) = (run(&["show", reference], 0), run(&["show", &by_path], 0));
            assert_eq!(one[..2], other[..2]);
            assert_eq!(row["session_id"] == "once", reference == "once:1");
            shown.push(one[1]["text"].as_str().unwrap().to_owned());
        }
    }
    shown.sort_unstable();
    shown.dedup();
    assert_eq!(shown, ["needle first", "needle once", "needle second"]);
    // The ID alone does not say which record.
    let error = run(&["show", "twice:1"], 2)[0]["error"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        error.contains("names 2 transcripts") && error.contains("/p/twice.jsonl, "),
        "{error}"
    );
}

/// What withholds a part of the answer is named with what to do about it, and
/// what does not is a note. Rule: docs/formats.md `page_status`.
#[test]
fn a_status_says_what_the_answer_may_lack_and_what_to_do() {
    let guard = serial();
    let (dir, store, mut roots) = talk();
    // An index that this version defines and the database lacks.
    store.db.execute_batch("DROP INDEX events_call").unwrap();
    let (page, code) = text(&guard, &store.path, &roots, &["search", "pool"]);
    assert_eq!(code, Some(0));
    let (status, _) = framed(&page);
    let behind = "sessidx search: 1 session · INCOMPLETE: the index is behind the logs, so the newest records may be missing; run ";
    let rest = status.strip_prefix(behind).unwrap();
    let index = rest.strip_suffix(", then this again").unwrap();
    follow(&guard, &store.path, index);
    let (page, _) = text(&guard, &store.path, &roots, &["search", "pool"]);
    assert_eq!(framed(&page).0, "sessidx search: 1 session · complete");

    // The database of an OpenCode that Sessidx does not read is left out.
    let old = dir.path().join("opencode");
    fs::create_dir(&old).unwrap();
    rusqlite::Connection::open(old.join("opencode.db"))
        .and_then(|db| db.execute_batch("CREATE TABLE session (id TEXT)"))
        .unwrap();
    roots.push(Root {
        source: RootKind::Agent(&OPENCODE),
        path: old,
    });
    let (page, _) = text(&guard, &store.path, &roots, &["search", "pool"]);
    let (status, lines) = framed(&page);
    assert_eq!(status, "sessidx search: 1 session · complete");
    assert!(lines[0].starts_with("note: opencode: "), "{page}");
    let asked = ["search", "pool", "--agent", "opencode", "--agent", "claude"];
    let (page, _) = text(&guard, &store.path, &roots, &asked);
    let (status, _) = framed(&page);
    assert!(
        status.starts_with("sessidx search: 1 session · INCOMPLETE: opencode: "),
        "{status}"
    );

    roots[1].path = dir.path().join("gone");
    let (page, _) = text(&guard, &store.path, &roots, &["show", "talk:8"]);
    let (status, _) = framed(&page);
    assert!(
        status.starts_with("sessidx show: 1 record · INCOMPLETE: opencode: "),
        "{status}"
    );
}

/// Rule: docs/formats.md `error_output`.
#[test]
fn an_error_has_the_form_of_the_results_it_replaces() {
    let guard = serial();
    let (_dir, store, roots) = talk();
    for (args, start) in [
        (
            &["search", "a NOT b"][..],
            "sessidx search: ERROR: NOT is not an operator",
        ),
        (
            &["show"],
            "sessidx show: ERROR: the following required arguments were not provided: <TARGET>",
        ),
        (
            &["memory", "x"],
            "sessidx memory: ERROR: memory reads the memory files under HOME",
        ),
        (
            &["nothing"],
            "sessidx: ERROR: unrecognized subcommand 'nothing'",
        ),
    ] {
        let (error, code) = text(&guard, &store.path, &roots, args);
        assert_eq!(code, Some(2), "{error}");
        assert!(
            error.starts_with(start) && error.lines().count() == 1,
            "{error}"
        );
    }
    for args in [&["sql", "SELECT nothing"][..], &["count", "nothing"]] {
        let (error, code) = text(&guard, &store.path, &roots, args);
        assert_eq!(code, Some(2));
        let error: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(error["sessidx"], "end");
        assert!(error["error"].is_string());
    }
}

/// Rule: docs/formats.md `bare_rows`.
#[test]
fn a_row_is_the_object_that_the_statement_selects() {
    let guard = serial();
    let (_dir, store, roots) = talk();
    let run = |sql: &str| text(&guard, &store.path, &roots, &["sql", sql]);
    let (out, code) = run("SELECT 1 AS n, 'row' AS type UNION ALL SELECT 2, NULL");
    assert_eq!(code, Some(0));
    assert_eq!(
        out,
        "{\"complete\":true,\"rows\":2,\"sessidx\":\"begin\",\"stale\":false}
{\"n\":1,\"type\":\"row\"}
{\"n\":2,\"type\":null}
{\"complete\":true,\"rows\":2,\"sessidx\":\"end\",\"stale\":false}
"
    );
    let (out, code) = run("SELECT 1 AS n WHERE 0");
    assert_eq!((out.lines().count(), code), (2, Some(1)));
    let (out, code) = run("SELECT 'end' AS sessidx");
    assert_eq!(code, Some(2));
    assert!(
        out.contains("a column named sessidx could be taken for a status record"),
        "{out}"
    );
}

/// Rule: docs/formats.md `next_command`.
#[test]
fn a_status_repeats_the_words_of_a_command_exactly() {
    let guard = serial();
    let log: String = (1..=3)
        .map(|n| record("s", n, "user", json!(format!("it's a  needle\\{n}"))).to_string() + "\n")
        .collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("s", &log)]);
    for pattern in ["it's a  needle", "a  needle|\n\t'", "needle..\\d|$HOME `x`"] {
        let args = ["grep", pattern, "--since", "2026-10-01", "--limit", "1"];
        let (mut page, _) = text(&guard, &store.path, &roots, &args);
        for n in 1..=3 {
            assert!(
                page.contains(&format!("\ns:{n} · user · ")),
                "{pattern}: {page}"
            );
            let (status, _) = framed(&page);
            assert!(status.starts_with("sessidx grep: 1 matching record in "));
            let Some(command) = more(status) else {
                assert_eq!(n, 3, "{status}");
                break;
            };
            // Only what has to be escaped is.
            assert!(!pattern.contains('\n') || command.contains(" $'a  needle|\\x0a\\x09\\'' "));
            (page, _) = follow(&guard, &store.path, command);
        }
    }
}

#[test]
fn the_home_directory_is_printed_as_a_shell_reads_it() {
    let home = std::env::home_dir().unwrap();
    let below = home.join("a/b");
    assert_eq!(directory(home.to_str().unwrap()), "~");
    assert_eq!(directory(below.to_str().unwrap()), "~/a/b");
}
