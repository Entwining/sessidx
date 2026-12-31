//! `search`: which sessions it finds, in which order, and what it says of the
//! rest.

use crate::common::{
    ROOM, bulk, follow, framed, indexed_files, more, search, serial, sessidx, stream, text,
};
use serde_json::{Value, json};
use sessidx::{
    adapters::{CLAUDE, CODEX},
    discovery::{Root, RootKind},
    output::{Format, Room},
    query::{self, EndedBy, Filters, Role, Session, Terms},
};
use std::{fs, time::Duration};

/// A Claude Code record of session `id` at minute `at` of an hour.
fn said(id: &str, at: u32, role: &str, text: &str) -> String {
    let record = json!({"type":role,"uuid":format!("{id}-{at}-{role}"),"sessionId":id,"cwd":"/synthetic/project",
        "timestamp":format!("2026-10-01T08:{at:02}:00Z"),"message":{"role":role,"content":text}});
    format!("{record}\n")
}

fn ids(sessions: &[Session]) -> Vec<&str> {
    (sessions.iter())
        .map(|s| s.head.session_id.as_str())
        .collect()
}

fn rollout(id: &str, hour: u8, role: &str, messages: &[&str]) -> String {
    let ts = format!("2026-10-01T{hour:02}:00:00Z");
    let meta = json!({"type":"session_meta","timestamp":ts,
        "payload":{"id":id,"source":"cli","cwd":format!("/part/{hour}")}});
    let mut log = format!("{meta}\n");
    for (i, text) in messages.iter().enumerate() {
        let event = json!({"type":"response_item","timestamp":ts,
            "payload":{"type":"message","id":format!("{hour}-{i}"),"role":role,
                "content":[{"type":"input_text","text":text}]}});
        log += &format!("{event}\n");
    }
    log
}

// Rules: session_search, session_listing, reference, session_topic, search_short_ranks
#[test]
fn a_split_session_keeps_one_rank_and_the_best_hit_of_each_part() {
    let guard = serial();
    let first = rollout("thread", 1, "user", &["quince", "quince", "quince"]);
    let later = rollout("thread", 3, "user", &["quince revised"]);
    let other = rollout("other", 2, "user", &["quince with more words"]);
    let (_dir, store, roots) = indexed_files(
        &CODEX,
        &[("first", &first), ("later", &later), ("other", &other)],
    );
    let run = |args: &[&str]| {
        stream(
            &sessidx(&guard, &store.path, &roots, args).output().unwrap(),
            0,
        )
    };
    let path = |name| roots[0].path.join(name).display().to_string();
    let (first, later) = (path("first.jsonl"), path("later.jsonl"));
    let rows = run(&["search", "quince", "--limit", "2"]);
    let (best, end) = (&rows[0], &rows[2]);
    assert_eq!(end["matched_sessions"], 2);
    assert_eq!(end["complete"], true);
    assert_eq!(rows[1]["session_id"], "other");
    assert_eq!(best["ref"], "thread");
    assert_eq!(best["transcripts"], 2);
    assert_eq!(best["path"], first);
    assert_eq!(best["messages"], 3);
    assert_eq!(best["matched_hits"], 4);
    assert_eq!(best["hits"].as_array().unwrap().len(), 3);
    for (i, expected) in [
        format!("{first}:4"),
        format!("{later}:2"),
        format!("{first}:3"),
    ]
    .iter()
    .enumerate()
    {
        let hit = &best["hits"][i];
        assert_eq!(&hit["ref"], expected);
        assert_eq!(run(&["show", expected])[1]["text"], hit["text"]);
    }
    let limited = run(&["search", "quince", "--limit", "1"]);
    assert_eq!(limited[1]["matched_sessions"], 2);
    assert_eq!(limited[1]["ended_by"], "limit");
    let list = run(&["search"]);
    assert_eq!(list[2]["matched_sessions"], 2);
    assert_eq!(list[0]["ref"], "thread");
    assert_eq!(list[0]["path"], later);
    assert_eq!(list[0]["messages"], 1);
    assert_eq!(list[0]["cwd"], "/part/3");
    assert_eq!(list[0]["about"], "quince revised");
    let selected = run(&["search", "--cwd", "/part/1"]);
    assert_eq!(selected[0]["path"], first);
    assert_eq!(selected[0]["about"], "quince");
    let part = run(&["search", "quince", "--session", &later]);
    assert_eq!(part[0]["matched_hits"], 1);
    assert_eq!(part[0]["path"], later);
    assert_eq!(run(&["show", &later])[0]["ref"], later);
    let (page, _) = text(&guard, &store.path, &roots, &["search", "quince"]);
    assert!(
        page.contains("one of 2 transcripts") && page.contains("  session thread"),
        "{page}"
    );
    assert!(page.contains(&format!("{later}:2")), "{page}");
    assert!(page.contains(" · 3 of 4 matches"), "{page}");

    for hour in 4..8 {
        let id = format!("newer-{hour}");
        let log = rollout(&id, hour, "user", &["quince"]);
        fs::write(roots[0].path.join(format!("{id}.jsonl")), log).unwrap();
    }
    let (page, _) = text(
        &guard,
        &store.path,
        &roots,
        &["search", "quince", "--limit", "5"],
    );
    let last = page.split_once("\n5/6 ").unwrap().1;
    assert!(last.contains("  session thread\n"), "{last}");
    assert!(
        last.contains(&format!("  other transcript: {later}:2\n")),
        "{last}"
    );
    assert_eq!(last.matches(&first).count(), 1, "{last}");
    assert!(!last.contains("revised"), "{last}");
}

// Rules: session_selector, next_command, reference
#[test]
fn a_path_and_a_continuation_name_the_session_without_restarting_it() {
    let long = "quince ".repeat(80);
    let first = rollout("thread", 1, "user", &[long.as_str(); 50]);
    let later = rollout("thread", 2, "user", &["revised"]);
    let (_dir, store, roots) = indexed_files(&CODEX, &[("first", &first), ("later", &later)]);
    let path = |name| roots[0].path.join(name).display().to_string();
    let (first, later) = (path("first.jsonl"), path("later.jsonl"));
    let guard = serial();
    let (start, _) = text(&guard, &store.path, &roots, &["show", "thread"]);
    let command = more(framed(&start).0).unwrap();
    assert!(command.contains("--from "), "{command}");
    let (rest, code) = follow(&guard, &store.path, command);
    assert_eq!(code, Some(0));
    assert!(framed(&rest).0.ends_with(" · complete"));
    let (part, _) = text(&guard, &store.path, &roots, &["show", &later]);
    for (page, count) in [(&rest, 2), (&start, 1), (&part, 1)] {
        assert!(!page.contains("show thread"));
        assert_eq!(page.matches("\nsession thread · ").count(), count);
        assert_eq!(page.matches("one of 2 transcripts").count(), count);
    }
    assert!(!part.contains(&first));
    assert!(part.contains(&format!("show {later}:N")));
    for path in [first, later] {
        assert!(rest.contains(&format!("show {path}:N")));
    }
}

// Rules: session_search, search_across, reference
#[test]
fn an_across_match_in_another_part_adds_a_reference_without_a_hit_or_rank() {
    let first = rollout("branch", 1, "user", &["lime leaf"; 3]);
    let later = rollout("branch", 2, "user", &["lime revised", "leaf"]);
    let partial = rollout("branch", 3, "user", &["leaf"]);
    let hidden = rollout("branch", 4, "assistant", &["lime", "leaf"]);
    let (_dir, store, roots) = indexed_files(
        &CODEX,
        &[
            ("first", &first),
            ("later", &later),
            ("partial", &partial),
            ("hidden", &hidden),
        ],
    );
    let guard = serial();
    let args = ["search", "lime leaf", "--role", "user"];
    let run = |args: &[&str]| {
        stream(
            &sessidx(&guard, &store.path, &roots, args).output().unwrap(),
            0,
        )
    };
    let rows = run(&args);
    let (session, end) = (&rows[0], &rows[1]);
    assert_eq!(end["matched_sessions"], 1);
    assert_eq!(end["matched_across"], 0);
    assert_eq!(end["complete"], true);
    assert_eq!(session["across"], false);
    assert_eq!(session["matched_hits"], 3);
    let hits = session["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    assert!(
        hits.iter()
            .all(|h| h["text"] == "lime leaf" && h.get("has").is_none())
    );
    let reference = format!("{}:2", roots[0].path.join("later.jsonl").display());
    assert_eq!(session["other_refs"], json!([reference]));
    assert_eq!(run(&["show", &reference])[1]["text"], "lime revised");
    let (page, _) = text(&guard, &store.path, &roots, &args);
    assert!(
        page.contains(&format!("  other transcript: {reference}\n")),
        "{page}"
    );
    assert!(!page.contains("revised"), "{page}");
    let limited = run(&[&args[..], &["--limit", "1"]].concat());
    assert!(limited[0].get("other_refs").is_none());
    assert_eq!(limited[0]["hits"], session["hits"]);
    assert!(limited[1]["matched_across"].is_null());
    assert_eq!(limited[1]["ended_by"], "limit");
    assert_eq!(limited[1]["complete"], false);
}

// Rules: search_across
#[test]
fn shared_terms_save_work_without_changing_which_tied_alternative_is_shown() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let words = ["zulu", "alpha", "stem", "leaf"];
    let (_dir, mut store, roots) = indexed_files(
        &CODEX,
        &[
            ("first", &rollout("thread", 1, "user", &["direct"])),
            ("later", &rollout("thread", 2, "user", &words)),
            ("other", &rollout("other", 3, "user", &words)),
        ],
    );
    let scans = Arc::new(AtomicUsize::new(0));
    let counter = scans.clone();
    store
        .db
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |event: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = event
                    && sql.contains("fts MATCH")
                {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
            }),
        )
        .unwrap();
    let page = search(
        &mut store.db,
        "direct OR zulu stem OR alpha stem OR zulu leaf OR alpha leaf OR missing (stem OR leaf)",
        &Filters::default(),
        3,
    )
    .unwrap();
    assert_eq!(ids(&page.sessions), ["thread", "other"]);
    let later = format!("{}:2", roots[0].path.join("later.jsonl").display());
    assert_eq!(page.sessions[0].other_refs, [later]);
    let hits = &page.sessions[1].hits;
    assert_eq!(hits[0].has, ["zulu"]);
    assert_eq!(hits[1].has, ["stem"]);
    // One whole expression, five frequencies, three first terms and four nonempty continuations.
    let scans = scans.load(Ordering::Relaxed);
    assert!((1..=13).contains(&scans), "{scans} searches");
}

// Rules: search_short_ranks, search_page_room, search_across, search_body_work
#[test]
fn short_ranks_keep_other_transcripts_only_in_the_room_after_all_heads() {
    let first = rollout("branch", 1, "user", &["lime leaf again"]);
    let later = rollout("branch", 2, "user", &["lime leaf revised again"]);
    let last = rollout("branch", 3, "user", &["lime leaf now revised again"]);
    let extra = rollout("branch", 10, "user", &["lime leaf now revised once again"]);
    let left = rollout("twig", 4, "user", &["lime"]);
    let right = rollout("twig", 5, "user", &["leaf"]);
    let long = format!("lime leaf {}", "more ".repeat(60));
    let (_dir, mut store, _) = indexed_files(
        &CODEX,
        &[
            ("first", &first),
            ("later", &later),
            ("last", &last),
            ("extra", &extra),
            ("left", &left),
            ("right", &right),
            ("a", &rollout("a", 6, "user", &["lime leaf", &long])),
            ("b", &rollout("b", 7, "user", &["lime leaf"])),
            ("c", &rollout("c", 8, "user", &["lime leaf"])),
            ("d", &rollout("d", 9, "user", &["lime leaf"])),
        ],
    );
    // A read of a second body in either short result would find no row.
    store
        .db
        .execute_batch(
            "CREATE TEMP VIEW events_text_base AS
             SELECT * FROM main.events_text_base WHERE event_id NOT IN
                (SELECT e.id FROM event_rows e JOIN transcripts s ON s.id=e.transcript_id
                 WHERE s.cwd IN ('/part/2','/part/3','/part/5','/part/10'))",
        )
        .unwrap();
    let mut find = |bytes| {
        query::search(
            &mut store.db,
            &Terms::parse("lime leaf").unwrap(),
            &Filters::default(),
            6,
            Room {
                format: Format::Text,
                bytes,
            },
            Duration::from_secs(2),
        )
        .unwrap()
    };
    let mut page = find(ROOM.bytes);
    let (one, across) = (&page.sessions[4], &page.sessions[5]);
    assert_eq!(one.matched_hits, 4);
    assert_eq!(one.hits.len(), 1);
    assert_eq!(one.other_refs.len(), 3);
    assert!(one.other_refs[0].ends_with("later.jsonl:2"));
    assert!(one.other_refs[1].ends_with("last.jsonl:2"));
    assert!(one.other_refs[2].ends_with("extra.jsonl:2"));
    assert!(across.across);
    assert_eq!(across.hits.len(), 1);
    assert_eq!(across.other_refs.len(), 1);
    assert!(across.other_refs[0].ends_with("right.jsonl:2"));
    let first_ref = format!("  other transcript: {}\n", one.other_refs[0]);
    for session in &mut page.sessions {
        session.hits.truncate(1);
        session.other_refs.clear();
    }
    let bytes = page
        .sessions
        .iter()
        .map(|s| Format::Text.render(s).len())
        .sum::<usize>();
    let exact = find(bytes);
    assert_eq!(exact.sessions.len(), 6);
    assert_eq!(exact.ranked.ended_by, None);
    assert!(exact.sessions.iter().all(|s| s.other_refs.is_empty()));
    let spare = find(bytes + first_ref.len());
    assert_eq!(spare.sessions[4].other_refs.len(), 1);
    assert!(Format::Text.render(&spare.sessions[4]).contains(&first_ref));
    assert_eq!(find(bytes - 1).ranked.ended_by, Some(EndedBy::PageSize));
}

// Rules: search_across, search_filtered_out
#[test]
fn terms_can_cross_transcripts_only_after_each_text_passes_the_filters() {
    let first = rollout("thread", 1, "user", &["orchard"]);
    let later = rollout("thread", 2, "assistant", &["plum"]);
    let both = rollout("single", 3, "user", &["orchard plum"]);
    let extra = rollout("single", 4, "user", &["orchard", "plum", "orchard plum"]);
    let (_dir, mut store, roots) = indexed_files(
        &CODEX,
        &[
            ("first", &first),
            ("later", &later),
            ("both", &both),
            ("extra", &extra),
        ],
    );
    let all = Filters::default();
    let mut find = |terms, filters: &Filters| search(&mut store.db, terms, filters, 2).unwrap();
    let page = find("orchard plum", &all);
    assert_eq!(ids(&page.sessions), ["single", "thread"]);
    assert_eq!(page.sessions[0].matched_hits, 2);
    assert_eq!(page.ranked.matched_across, Some(1));
    assert_eq!(page.ranked.ended_by, None);
    let second = &page.sessions[1];
    assert_eq!(second.head.path, second.hits[0].path);
    assert_eq!(second.matched_hits, 2);
    assert_eq!(second.hits[0].has, ["orchard"]);
    assert_eq!(second.hits[1].has, ["plum"]);
    assert_ne!(second.hits[0].path, second.hits[1].path);
    assert_eq!(ids(&find("\"orchard plum\"", &all).sessions), ["single"]);
    assert!(find("orchard apple OR pear plum", &all).sessions.is_empty());
    let link = "codex://threads/thread";
    let selected = Filters {
        session: Some(link.into()),
        ..all.clone()
    };
    assert_eq!(ids(&find("orchard plum", &selected).sessions), ["thread"]);
    let guard = serial();
    let first = format!("{}:2", roots[0].path.join("first.jsonl").display());
    for (filters, restored) in [
        (&["--session", &first][..], 2),
        (&["--cwd", "/part/2"], 2),
        (&["--role", "user", "--session", link], 1),
        (&["--until", "2026-10-01T02:00", "--session", link], 1),
    ] {
        let args = [&["search", "orchard plum"], filters].concat();
        let output = sessidx(&guard, &store.path, &roots, &args)
            .output()
            .unwrap();
        let rows = stream(&output, 1);
        let hidden = &rows.last().unwrap()["filtered_out"];
        assert_eq!(hidden["sessions"], 2);
        assert_eq!(hidden["without"][filters[0]], restored, "{filters:?}");
    }
}

// Rules: session_selector, session_listing, search_filtered_out, sql_bind_session
#[test]
fn a_reused_id_never_combines_agents_or_parents() {
    let child = |parent, word| {
        let record = json!({"type":"user","agentId":"sprout","sessionId":parent,
            "message":{"role":"user","content":format!("peach {word}")}});
        format!("{record}\n")
    };
    let (dir, mut store, mut roots) = indexed_files(
        &CLAUDE,
        &[
            ("first", &child("one", "apricot")),
            ("later", &child("one", "pear")),
            ("other", &child("two", "plum")),
            ("sprout", &said("sprout", 1, "user", "peach kiwi")),
        ],
    );
    let path = dir.path().join("codex.jsonl");
    fs::write(&path, rollout("sprout", 2, "user", &["peach fig"])).unwrap();
    roots.push(Root {
        source: RootKind::Agent(&CODEX),
        path,
    });
    store.refresh(&roots, false, None).unwrap();
    let all = Filters::default();
    let list = query::newest(&mut store.db, &all, 10, ROOM, Duration::from_secs(2)).unwrap();
    assert_eq!((list.matched_sessions, list.subagents_left_out), (2, 2));
    let page = search(&mut store.db, "peach", &all, 10).unwrap();
    assert_eq!(page.ranked.matched_sessions, 4);
    for session in &page.sessions {
        let head = &session.head;
        assert_eq!(head.reference, head.path);
        if head.parent_session_id.as_deref() == Some("one") {
            assert_eq!(head.transcripts, Some(2));
            let (shown, _) = text(&serial(), &store.path, &roots, &["show", &head.path]);
            assert!(!shown.contains("show sprout") && !shown.contains("session sprout"));
        } else {
            assert!(head.transcripts.is_none());
        }
    }
    for words in ["apricot plum", "kiwi fig", "pear kiwi"] {
        let page = search(&mut store.db, words, &all, 10).unwrap();
        assert!(page.nothing.unwrap().session_ids.is_empty(), "{words}");
    }
    let guard = serial();
    let hidden = Filters {
        role: Some(Role::Assistant),
        ..all
    };
    let page = search(&mut store.db, "peach", &hidden, 10).unwrap();
    assert_eq!(page.nothing.unwrap().filtered_out.unwrap().sessions, 4);
    let link = "codex://threads/sprout";
    let db = &store.db;
    let error = query::session_transcripts(db, "codex://threads/spr").unwrap_err();
    assert!(error.to_string().contains(link), "{error}");
    let selected = query::session_transcripts(db, link).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(
        crate::common::texts(&crate::common::show(db, link).unwrap()),
        ["peach fig"]
    );
    assert!(query::session_transcripts(db, "sprout").is_err());
    assert!(query::session_binding(db, "sprout").is_err());
    assert_eq!(
        query::session_binding(db, link).unwrap().1.unwrap(),
        selected[0]
    );
    let path = dir.path().join("continued.jsonl");
    fs::write(&path, rollout("sprout", 3, "user", &["continued"])).unwrap();
    roots.push(Root {
        source: RootKind::Agent(&CODEX),
        path,
    });
    let (shown, _) = text(&guard, &store.path, &roots, &["show", link]);
    assert_eq!(shown.matches("one of 2 transcripts").count(), 2, "{shown}");
    assert!(!shown.contains("session sprout"), "{shown}");
}

// Rules: search_across
#[test]
fn a_session_that_holds_the_terms_across_messages_follows_those_that_hold_them_in_one() {
    let filler = "unrelated words that only make this text longer ".repeat(20);
    let sessions = [
        // Every term in one text, however weakly.
        (
            "one",
            said("one", 1, "user", &format!("{filler} kumquat {filler} pool")),
        ),
        // The same words, each in a short text of its own.
        (
            "older",
            said("older", 1, "user", "kumquat") + &said("older", 2, "assistant", "pool"),
        ),
        (
            "newer",
            said("newer", 3, "user", "kumquat") + &said("newer", 4, "assistant", "pool"),
        ),
        // Two terms of three.
        ("part", said("part", 5, "user", "kumquat")),
    ];
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (*id, &**log)).collect();
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &sessions);
    let mut find = |query: &str, filters: &Filters, limit| {
        search(&mut store.db, query, filters, limit).unwrap()
    };
    let all = Filters::default();
    let found = find("kumquat pool", &all, 20);
    assert_eq!(ids(&found.sessions), ["one", "newer", "older"]);
    assert_eq!(
        (found.ranked.matched_sessions, found.ranked.matched_across),
        (3, Some(2))
    );
    assert_eq!(found.ranked.ended_by, None);
    let across: Vec<bool> = found.sessions.iter().map(|s| s.across).collect();
    assert_eq!(across, [false, true, true]);
    // Its texts are the best one of each term.
    let mut texts: Vec<(&str, &[String])> = (found.sessions[1].hits.iter())
        .map(|hit| (hit.text.as_str(), &hit.has[..]))
        .collect();
    texts.sort_unstable();
    let (kumquat, pool) = (["kumquat".to_owned()], ["pool".to_owned()]);
    assert_eq!(texts, [("kumquat", &kumquat[..]), ("pool", &pool[..])]);
    assert!(found.sessions[0].hits.iter().all(|hit| hit.has.is_empty()));

    // A filter keeps texts before their terms are combined.
    let user = Filters {
        role: Some(Role::User),
        ..Filters::default()
    };
    assert_eq!(ids(&find("kumquat pool", &user, 20).sessions), ["one"]);

    // They are looked for only when there is room for one.
    let full = find("kumquat pool", &all, 1);
    assert_eq!(ids(&full.sessions), ["one"]);
    assert_eq!(full.ranked.matched_across, None);
    assert_eq!(full.ranked.ended_by, Some(EndedBy::Limit));
    let some = find("kumquat pool", &all, 2);
    assert_eq!(ids(&some.sessions), ["one", "newer"]);
    assert_eq!(some.ranked.matched_sessions, 3);
    assert_eq!(some.ranked.ended_by, Some(EndedBy::Limit));
    // No session can hold one term across texts.
    let single = find("pool", &all, 3);
    assert_eq!(single.ranked.ended_by, None);
    assert_eq!(single.ranked.matched_across, Some(0));

    // An alternative matches by itself, and a session of two keeps the better.
    let either = find("kumquat absent OR pool one OR kumquat pool", &all, 20);
    assert_eq!(ids(&either.sessions), ["one", "newer", "older"]);

    let guard = serial();
    let read = |args: &[&str], exit| {
        let (page, code) = text(&guard, &store.path, &roots, args);
        assert_eq!(code, Some(exit), "{page}");
        page
    };
    let page = read(&["search", "kumquat pool", "--limit", "1"], 0);
    let (status, lines) = framed(&page);
    assert!(
        status.starts_with("sessidx search: 1 session · more: sessidx "),
        "{status}"
    );
    assert!(lines[0].starts_with("counted here: sessions with all terms in one message;"));
    assert!(lines[0].ends_with(" were not looked for, which a --limit above 1 does"));
    // The command that a status names gives what it promises.
    let (rest, code) = follow(&guard, &store.path, more(status).unwrap());
    assert_eq!(code, Some(0));
    let (status, _) = framed(&rest);
    assert!(
        status.starts_with("sessidx search: 2 of 3 sessions · more: "),
        "{status}"
    );
    let (rest, _) = follow(&guard, &store.path, more(status).unwrap());
    let (status, lines) = framed(&rest);
    assert_eq!(status, "sessidx search: 3 sessions · complete");
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with(" · no message holds every term"))
    );
    assert!(
        lines.contains(&"  newer:4 · assistant · 08:04Z · has: pool")
            || lines.contains(&"  newer:2 · assistant · 08:04Z · has: pool"),
        "{rest}"
    );
}

/// The time runs out only for the sessions that hold the terms across texts:
/// the others are shown, and the answer says what it lacks.
#[test]
fn a_search_that_runs_out_of_time_keeps_what_it_found() {
    let logs: Vec<(String, String)> = (0..400)
        .map(|i| {
            let id = format!("s{i:03}");
            let log = said(&id, 1, "user", "kumquat") + &said(&id, 2, "user", "pool");
            (id, log)
        })
        .chain([("both".to_owned(), said("both", 1, "user", "kumquat pool"))])
        .collect();
    let sessions: Vec<(&str, &str)> = logs.iter().map(|(id, log)| (&**id, &**log)).collect();
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &sessions);
    // A higher limit is named only where it shows more.
    let next = |limit: &str| {
        let args = ["search", "pool", "--limit", limit];
        let (page, _) = text(&serial(), &store.path, &roots, &args);
        more(framed(&page).0).unwrap().to_owned()
    };
    assert!(next("2").ends_with(" --limit 4"));
    let full = next("1000");
    assert!(
        full.starts_with("the page is full, so add a term"),
        "{full}"
    );
    // A listing fills its page as well, to the byte.
    let mut list = |bytes: usize| {
        let (all, room) = (Filters::default(), Room { bytes, ..ROOM });
        let budget = Duration::from_secs(20);
        let listing = query::newest(&mut store.db, &all, 1000, room, budget).unwrap();
        assert_eq!(listing.ended_by, Some(EndedBy::PageSize));
        let sizes: Vec<usize> = listing.sessions.iter().map(|s| ROOM.len(s)).collect();
        sizes
    };
    let sizes = list(ROOM.bytes);
    let used: usize = sizes.iter().sum();
    assert!(used <= ROOM.bytes && used + sizes[0] + 100 > ROOM.bytes);
    assert_eq!(list(used), sizes);
    // A grep that has no time left still has some to count what it left out.
    let (all, none) = (Filters::default(), Duration::ZERO);
    let (_, scanned) = query::scan(&mut store.db, "pool", &all, 1, None, ROOM, none).unwrap();
    assert_eq!(scanned.records_left, Some(801));
    let flags = rusqlite::functions::FunctionFlags::SQLITE_UTF8;
    // The filter of the second group reads each text's session through this.
    store
        .db
        .create_scalar_function("slow", 1, flags, |ctx| {
            std::thread::sleep(Duration::from_millis(2));
            ctx.get::<i64>(0)
        })
        .unwrap();
    let terms = Terms::parse("pool kumquat").unwrap();
    let filters = Filters::default();
    let quick = query::search(
        &mut store.db,
        &terms,
        &filters,
        5,
        ROOM,
        Duration::from_secs(20),
    );
    let quick = quick.unwrap();
    assert_eq!(quick.ranked.matched_across, Some(400));
    store
        .db
        .execute_batch(
            "CREATE TEMP VIEW transcripts AS SELECT * FROM main.transcripts WHERE slow(id)>0",
        )
        .unwrap();
    let budget = Duration::from_millis(400);
    let slow = query::search(&mut store.db, &terms, &filters, 5, ROOM, budget).unwrap();
    assert_eq!(slow.ranked.ended_by, Some(EndedBy::Deadline));
    assert_eq!(slow.ranked.matched_across, None);
    assert_eq!(ids(&slow.sessions), ["both"]);
}

// Rules: session_topic
#[test]
fn a_session_says_what_the_person_asked_first() {
    let injected = json!({"type":"user","uuid":"i","sessionId":"asked","isMeta":true,"timestamp":"2026-10-01T08:00:00Z",
        "message":{"role":"user","content":"needle put there by the program"}});
    let request = format!(
        "Look  at{}the needle. {}",
        "\n".repeat(40),
        "词".repeat(200)
    );
    let asked = format!("{injected}\n")
        + &said("asked", 1, "assistant", "needle, first")
        + &said("asked", 2, "user", &request)
        + &said("asked", 3, "user", "needle, later");
    let guard = serial();
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("asked", &asked)]);
    // Where the message itself follows, the header does without its beginning.
    let show = sessidx(&guard, &store.path, &roots, &["show", "asked"])
        .output()
        .unwrap();
    assert!(stream(&show, 0)[0].get("about").is_none());
    let found = search(&mut store.db, "needle", &Filters::default(), 20).unwrap();
    let head = &found.sessions[0].head;
    let about = format!("Look at the needle. {}…", "词".repeat(140));
    assert_eq!(head.about.as_deref(), Some(&*about));
    assert_eq!(about.chars().count(), 161);
    // Injected text is no message of the session.
    assert_eq!(head.messages, 3);

    // A subagent that another agent wrote to, and no person.
    let line = |payload: Value| {
        let record =
            json!({"type":"response_item","timestamp":"2026-10-01T00:00:01Z","payload":payload});
        format!("{record}\n")
    };
    let content = |text: &str| json!([{"type":"input_text","text":text}]);
    let log = line(
        json!({"type":"message","id":"m","role":"user","content":content("<environment_context>needle")}),
    ) + &line(
        json!({"type":"agent_message","id":"a","content":content(&format!("Count the needles.{}Then stop.", " ".repeat(700)))}),
    ) + &line(
        json!({"type":"message","id":"r","role":"assistant","content":content("needle count: 3")}),
    );
    let (_dir, mut store, roots) = indexed_files(&CODEX, &[("spawned", &log)]);
    let page = text(&guard, &store.path, &roots, &["show", "spawned"]).0;
    assert!(page.contains("\n:2 message between agents · "), "{page}");
    let found = search(&mut store.db, "needle", &Filters::default(), 20).unwrap();
    let head = &found.sessions[0].head;
    assert_eq!(head.about.as_deref(), Some("Count the needles.…"));
    assert_eq!(head.messages, 2);
}

// Rules: search_message_ending
#[test]
fn a_cut_message_of_the_user_shows_how_it_ends() {
    let guard = serial();
    let pasted = "a pasted line about something else\n".repeat(40);
    // The term stands in the pasted part alone, as the best place for a window.
    let paste = format!("kumquat {pasted}");
    let question = "Is this what we agreed on? ".to_owned() + &"问".repeat(90);
    let logs = [
        ("asked", "user", format!("{paste}\n{question}\n\n")),
        // What follows the window is all there is to show, and is whole.
        (
            "near",
            "user",
            format!("kumquat {}\nAnd why?", "x".repeat(520)),
        ),
        // A window that reaches the end, and one with only blank lines after it.
        ("last", "user", format!("{pasted}kumquat")),
        (
            "blank",
            "user",
            format!("kumquat {}{}", "y".repeat(504), "\n".repeat(9)),
        ),
        ("whole", "user", "kumquat".into()),
        ("reply", "assistant", format!("{paste}\nThe end.")),
    ];
    let logs = logs.map(|(id, role, text)| (id, said(id, 1, role, &text)));
    let logs: Vec<(&str, &str)> = logs.iter().map(|(id, log)| (*id, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &logs);
    let run = |args: &[&str]| {
        let out = sessidx(&guard, &store.path, &roots, args).output().unwrap();
        stream(&out, 0)
    };
    let found = run(&["search", "kumquat"]);
    let ending = |id: &str| {
        let session = found.iter().find(|r| r["session_id"] == id).unwrap();
        session["hits"][0].get("ending").cloned()
    };
    let asked = format!("…{}", "问".repeat(80));
    assert_eq!(ending("asked"), Some(json!(asked)));
    let near = format!("{} And why?", "x".repeat(16));
    assert_eq!(ending("near"), Some(json!(near)));
    for id in ["last", "blank", "whole", "reply"] {
        assert_eq!(ending(id), None, "{id}");
    }
    let page = text(&guard, &store.path, &roots, &["search", "kumquat"]).0;
    let line = format!("\n  ends: {asked}\n");
    assert!(page.contains(&line), "{page}");
    assert_eq!(page.matches("\n  ends: ").count(), 2);
    // The log holds only the beginning of the message.
    let cut = "UPDATE event_texts SET truncated=1";
    store.db.execute(cut, []).unwrap();
    let page = text(&guard, &store.path, &roots, &["search", "kumquat"]).0;
    assert!(!page.contains("\n  ends: "), "{page}");
}

// Rules: search_injected_text
#[test]
fn injected_text_is_read_by_grep_and_sql_and_not_by_search() {
    let guard = serial();
    let injected = json!({"type":"user","uuid":"i","sessionId":"s","isMeta":true,"timestamp":"2026-10-01T08:00:00Z",
        "message":{"role":"user","content":"boilerplate reminder"}});
    let log = format!("{injected}\n") + &said("s", 1, "user", "a request");
    let (_dir, store, roots) = indexed_files(&CLAUDE, &[("s", &log)]);
    let run = |args: &[&str], exit| {
        let out = sessidx(&guard, &store.path, &roots, args).output().unwrap();
        stream(&out, exit)
    };
    let end = run(&["search", "boilerplate"], 1).pop().unwrap();
    assert_eq!(end["unknown_terms"], json!(["boilerplate"]));
    assert_eq!(
        run(&["grep", "boilerplate", "--session", "s"], 0)[0]["ref"],
        "s:1"
    );
    let sql = "SELECT line_no FROM events WHERE synthetic=1 AND text LIKE '%boilerplate%'";
    assert_eq!(run(&["sql", sql], 0)[0], json!({"line_no": 1}));
    // The text says so, with the command that reads it.
    let (page, code) = text(&guard, &store.path, &roots, &["search", "boilerplate"]);
    assert_eq!(code, Some(1));
    let (status, lines) = framed(&page);
    assert_eq!(status, "sessidx search: 0 sessions · complete");
    assert!(lines.contains(&"no indexed text holds boilerplate"));
    let grep = lines
        .iter()
        .find_map(|line| line.split_once("; grep does: "))
        .unwrap()
        .1;
    assert!(
        grep.starts_with("sessidx grep '(?i)boilerplate' "),
        "{grep}"
    );
    let (page, code) = follow(&guard, &store.path, grep);
    assert_eq!(code, Some(0), "{page}");
    assert!(
        page.contains("\ns:1 · user, injected by the agent's program · "),
        "{page}"
    );
}

// Rules: search_output_scope, search_filtered_out
#[test]
fn a_search_that_finds_nothing_names_the_commands_that_find_more() {
    let guard = serial();
    let log = said("a", 1, "user", "kumquat") + &said("a", 2, "assistant", "pool");
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[("a", &log), ("b", &said("b", 1, "user", "pool"))],
    );
    let args = [
        "search",
        "kumquat pool",
        "--cwd",
        "/else where",
        "--role",
        "user",
    ];
    let (page, code) = text(&guard, &store.path, &roots, &args);
    assert_eq!(code, Some(1));
    let (_, lines) = framed(&page);
    // Both filters hide the one session, so neither alone brings it back.
    assert!(lines.contains(&"outside the filters the terms match 1 session:"));
    assert!(lines.contains(&"  none by leaving out one filter alone"));
    assert!(!page.contains("  0 without "), "{page}");
    let (page, _) = text(&guard, &store.path, &roots, &args[..4]);
    let (_, lines) = framed(&page);
    let without = "  1 without --cwd: ";
    let command = lines
        .iter()
        .find_map(|line| line.strip_prefix(without))
        .unwrap();
    let (found, code) = follow(&guard, &store.path, command);
    assert_eq!(code, Some(0), "{command}: {found}");
    assert_eq!(framed(&found).0, "sessidx search: 1 session · complete");
    let grep = lines.iter().rfind(|line| !line.is_empty()).unwrap();
    assert!(
        grep.contains(" grep '(?i)kumquat' ") && grep.contains(" --cwd '/else where'"),
        "{grep}"
    );

    // The text of one term passes this filter, and that of the other does not.
    let args = ["search", "kumquat pool", "--role", "user"];
    let (page, _) = text(&guard, &store.path, &roots, &args);
    let without = "\n  1 without --role: sessidx search 'kumquat pool' ";
    assert!(page.contains(without), "{page}");

    // The filter hides nothing that the terms match.
    let args = ["search", "absent", "--role", "user"];
    let (page, _) = text(&guard, &store.path, &roots, &args);
    assert!(!page.contains("outside the filters"), "{page}");

    // A session's own texts need not hold its ID.
    let (page, _) = text(&guard, &store.path, &roots, &["search", "b"]);
    let (_, lines) = framed(&page);
    let command = (lines.iter())
        .find_map(|line| line.strip_prefix("b is a session ID: "))
        .unwrap();
    let (session, _) = follow(&guard, &store.path, command);
    assert!(
        framed(&session)
            .0
            .starts_with("sessidx show: 1 of 1 messages")
    );
}

// Rules: session_listing
#[test]
fn a_search_without_terms_lists_the_newest_sessions() {
    let guard = serial();
    let child = json!({"type":"user","uuid":"c","sessionId":"parent","agentId":"child","isSidechain":true,
        "timestamp":"2026-10-01T08:50:00Z","message":{"role":"user","content":"the task"}});
    let sessions = [
        (
            "long",
            said("long", 1, "user", "first") + &said("long", 40, "user", "again"),
        ),
        ("short", said("short", 20, "user", "between")),
        ("early", said("early", 2, "assistant", "alone")),
        ("agent-child", format!("{child}\n")),
    ];
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (*id, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &sessions);
    let list = |args: &[&str], exit| {
        let args = [&["search"], args].concat();
        let rows = stream(
            &sessidx(&guard, &store.path, &roots, &args)
                .output()
                .unwrap(),
            exit,
        );
        let (end, rows) = rows.split_last().unwrap();
        let ids: Vec<String> = (rows.iter())
            .map(|row| row["session_id"].as_str().unwrap().to_owned())
            .collect();
        (ids.join(" "), end.clone())
    };
    let (ids, end) = list(&[], 0);
    assert_eq!(ids, "long short early");
    assert_eq!(
        (&end["subagents_left_out"], &end["complete"]),
        (&json!(1), &json!(true))
    );
    // A session that goes on after `--until` is as new as that time.
    assert_eq!(
        list(&["--until", "2026-10-01T08:30:00Z"], 0).0,
        "long short early"
    );
    assert_eq!(
        list(&["--until", "2026-10-01T08:10:00Z"], 0).0,
        "long early"
    );
    assert_eq!(
        list(&["--since", "2026-10-01T08:10:00Z"], 0).0,
        "long short"
    );
    // One that spans the window without a record in it is not in it.
    let window = [
        "--since",
        "2026-10-01T08:10:00Z",
        "--until",
        "2026-10-01T08:30:00Z",
    ];
    assert_eq!(list(&window, 0).0, "short");
    assert_eq!(list(&["--role", "assistant"], 0).0, "early");
    let (ids, end) = list(&["--session-kind", "subagent"], 0);
    assert_eq!((&*ids, &end["subagents_left_out"]), ("child", &json!(0)));
    assert_eq!(list(&["--session", "child"], 0).0, "child");
    let (ids, end) = list(&["--limit", "1"], 0);
    assert_eq!((&*ids, &end["ended_by"]), ("long", &json!("limit")));
    assert_eq!(end["complete"], false);
    assert_eq!(list(&["--cwd", "/nowhere"], 1).1["complete"], true);

    let (page, _) = text(&guard, &store.path, &roots, &["search", "--limit", "2"]);
    let (status, lines) = framed(&page);
    assert!(
        status.starts_with("sessidx search: 2 of 3 sessions, newest first · more: sessidx search ")
    );
    assert!(lines.contains(&"  about: first"));
    let (rest, _) = follow(&guard, &store.path, more(status).unwrap());
    assert_eq!(
        framed(&rest).0,
        "sessidx search: 3 sessions, newest first · complete"
    );
    let listed = lines[0].split_once("; list them with ").unwrap();
    assert_eq!(listed.0, "left out: 1 subagent session");
    let (subagents, _) = follow(&guard, &store.path, listed.1);
    assert!(
        subagents.contains("\n1/1 claude · subagent of parent · 2026-10-01 08:50Z to 08:50Z · "),
        "{subagents}"
    );
}

/// What a session's place, topic and terms across texts cost follows what is
/// returned, not the records of the sessions.
#[test]
fn finding_sessions_does_not_read_their_records() {
    let sessions = [
        (
            "large",
            said("large", 1, "assistant", "kumquat") + &said("large", 2, "user", "pool"),
        ),
        (
            "small",
            said("small", 1, "assistant", "kumquat") + &said("small", 2, "user", "pool"),
        ),
    ];
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (*id, &**log)).collect();
    let (_dir, mut store, _) = indexed_files(&CLAUDE, &sessions);
    bulk(&store, 1_000_000, "2026-10-01T09:00:00Z");
    for analyze in [false, true] {
        if analyze {
            store.db.execute_batch("ANALYZE").unwrap();
        }
        let terms = Terms::parse("kumquat pool").unwrap();
        let filters = Filters::default();
        // A scan of the million exceeds this.
        let within = Duration::from_millis(250);
        let found = query::search(&mut store.db, &terms, &filters, 5, ROOM, within).unwrap();
        assert_eq!(found.ranked.matched_across, Some(2));
        assert_eq!(found.sessions[0].head.about.as_deref(), Some("pool"));
        let listed = query::newest(&mut store.db, &filters, 5, ROOM, within).unwrap();
        assert_eq!(listed.sessions.len(), 2);
    }
}

// Rules: search_grammar
#[test]
fn a_query_is_read_with_its_parentheses() {
    let read = |query: &str| {
        let terms = Terms::parse(query).unwrap();
        let alternatives: Vec<String> = terms.alternatives.iter().map(|t| t.join("+")).collect();
        (alternatives.join(" "), terms.reading.unwrap_or_default())
    };
    for (query, alternatives, reading) in [
        ("a (b OR c)", "a+b a+c", "a AND (b OR c)"),
        (
            "(a OR b)(c OR d) e",
            "a+c+e a+d+e b+c+e b+d+e",
            "(a OR b) AND (c OR d) AND e",
        ),
        ("(a b) OR c", "a+b c", "(a AND b) OR c"),
        ("(a) OR b", "a b", "a OR b"),
        ("a () OR b", "a b", "a OR b"),
        ("a b OR c", "a+b c", "(a AND b) OR c"),
        (
            "x (\"a b\" OR c) y",
            "x+a b+y x+c+y",
            "x AND (\"a b\" OR c) AND y",
        ),
        (
            "a ( b OR (c (d OR e)) ) OR f",
            "a+b a+c+d a+c+e f",
            "(a AND (b OR (c AND (d OR e)))) OR f",
        ),
        // A parenthesis in a word is a part of it.
        (
            "main() (foo(bar) OR (*Store).open)",
            "main()+foo(bar) main()+(*Store).open",
            "\"main()\" AND (\"foo(bar)\" OR \"(*Store).open\")",
        ),
        ("f(a OR \"b)\"", "f(a b)", "\"f(a\" OR \"b)\""),
        ("\"OR\" OR a", "OR a", "\"OR\" OR a"),
        // A reading keeps the quotes without which it would be another query.
        (
            "\"(foo)(bar)\" OR \"(OR)\" OR \"(a\"",
            "(foo)(bar) (OR) (a",
            "\"(foo)(bar)\" OR \"(OR)\" OR \"(a\"",
        ),
        // Without a bare OR only spaces part words, as in pasted text.
        ("(a \"b c\") d", "(a+b c+d", ""),
        ("exit) (a", "exit)+(a", ""),
        ("(NOT NULL failed)", "(NOT+NULL+failed)", ""),
        ("a (AND) (OR) (b)(c)", "a+(AND)+(OR)+(b)(c)", ""),
    ] {
        let expected = (alternatives.to_owned(), reading.to_owned());
        assert_eq!(read(query), expected, "{query}");
        if !reading.is_empty() {
            assert_eq!(read(reading), expected, "{reading}");
        }
    }
    let six = "(a OR b) ".repeat(6);
    assert_eq!(Terms::parse(&six).unwrap().alternatives.len(), 64);

    let other = |query: &str| Terms::parse(query).unwrap().other.map(|o| o.query);
    assert_eq!(
        other("x \"y z\" b OR \"c d\" OR e").as_deref(),
        Some("x \"y z\" (b OR \"c d\" OR e)")
    );
    for query in ["a b", "a OR b", "a OR b c", "a b OR c d", "(a b) OR c"] {
        assert_eq!(other(query), None, "{query}");
    }
    // The other reading is a query that means what it says.
    let query = other("x \"(foo)(bar)\" OR \"(OR)\" OR main()").unwrap();
    assert_eq!(read(&query).0, "x+(foo)(bar) x+(OR) x+main()");
    let any = |n: usize| format!("x {}", vec!["a"; n].join(" OR "));
    let query = other(&any(64)).unwrap();
    assert_eq!(Terms::parse(&query).unwrap().alternatives.len(), 64);
    assert_eq!(other(&any(65)), None);
}

/// Text pasted from an error or from code holds parentheses beside words that
/// are operators elsewhere.
// Rules: search_grammar
#[test]
fn pasted_text_with_parentheses_is_found() {
    let pasted = "sqlite failed (NOT NULL constraint failed) (AND) (OR) (foo)(bar)";
    let (_dir, store, roots) =
        indexed_files(&CLAUDE, &[("pasted", &said("pasted", 1, "user", pasted))]);
    let memory = (store.path.parent().unwrap()).join(".claude/projects/-p/memory/pasted.md");
    fs::create_dir_all(memory.parent().unwrap()).unwrap();
    fs::write(&memory, format!("# Pasted\n\n{pasted}\n")).unwrap();
    let guard = serial();
    for query in [
        pasted,
        "(NOT NULL constraint failed)",
        "sqlite (AND)",
        "sqlite (OR)",
        "(foo)(bar)",
    ] {
        let rows = |roots: &[Root], args: &[&str]| {
            let out = sessidx(&guard, &store.path, roots, args).output().unwrap();
            stream(&out, 0)
        };
        let found = rows(&roots, &["search", query]);
        assert_eq!(found[0]["session_id"], "pasted", "{query}");
        let found = rows(&[], &["memory", query]);
        assert_eq!(found[0]["heading"], "# Pasted", "{query}");
        let sql = format!("SELECT rowid FROM fts WHERE fts MATCH fts_query('{query}')");
        assert_eq!(rows(&roots, &["sql", &sql]).len(), 2, "{query}");
    }
}

// Rules: search_grammar
#[test]
fn a_search_gives_the_other_reading_of_a_shared_word() {
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[
            ("both", &said("both", 1, "user", "kumquat lemon")),
            ("one", &said("one", 1, "user", "lemon")),
        ],
    );
    let guard = serial();
    let query = "kumquat pool OR lemon";
    let args = ["search", query, "--role", "user"];
    let page = text(&guard, &store.path, &roots, &args).0;
    let (status, lines) = framed(&page);
    assert_eq!(
        status,
        "sessidx search: 2 sessions · read as (kumquat AND pool) OR lemon · complete"
    );
    let command = lines[0]
        .strip_prefix("for kumquat with any of them: ")
        .unwrap();
    assert!(command.starts_with("sessidx search 'kumquat (pool OR lemon)' "));
    let out = sessidx(&guard, &store.path, &roots, &args)
        .output()
        .unwrap();
    let end = stream(&out, 0).pop().unwrap();
    assert_eq!(end["other_reading"], format!("{command} --json"));
    let (page, _) = follow(&guard, &store.path, command);
    let (status, lines) = framed(&page);
    assert_eq!(
        status,
        "sessidx search: 1 session · read as kumquat AND (pool OR lemon) · complete"
    );
    assert_eq!(lines[0], "");
    let page = text(&guard, &store.path, &[], &["memory", query]).0;
    let other = "for kumquat with any of them: sessidx memory 'kumquat (pool OR lemon)'";
    assert!(framed(&page).1[0].starts_with(other), "{page}");
}

// Rules: search_page_room
#[test]
fn a_page_shows_every_session_before_a_second_excerpt_of_one() {
    let filler = "unrelated words of a long text ".repeat(10);
    let mut sessions: Vec<(String, String)> = (0..20)
        .map(|n| {
            let id = format!("s{n:02}");
            let log = (1..5).map(|at| said(&id, at, "user", &format!("kumquat {filler}")));
            let log = log.collect();
            (id, log)
        })
        .collect();
    let apart = ["pool", "lemon", "gizmo", "quartz"].iter().enumerate();
    let apart =
        apart.map(|(n, term)| said("apart", 5 + n as u32, "user", &format!("{term} {filler}")));
    sessions.push(("apart".into(), apart.collect()));
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (&**id, &**log)).collect();
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &sessions);
    let mut found = search(&mut store.db, "kumquat", &Filters::default(), 20).unwrap();
    assert_eq!((found.sessions.len(), found.ranked.ended_by), (20, None));
    let shown: Vec<usize> = found.sessions.iter().map(|s| s.hits.len()).collect();
    // A page that this fills to the byte holds as much, and so does one that an
    // excerpt of each session fills.
    let mut same = |sessions: &[Session]| {
        let bytes = sessions.iter().map(|s| ROOM.len(s)).sum();
        let (terms, all) = (Terms::parse("kumquat").unwrap(), Filters::default());
        let (room, budget) = (Room { bytes, ..ROOM }, Duration::from_secs(20));
        let again = query::search(&mut store.db, &terms, &all, 20, room, budget).unwrap();
        assert_eq!(json!(again.sessions), json!(sessions));
    };
    same(&found.sessions);
    found.sessions.iter_mut().for_each(|s| s.hits.truncate(1));
    same(&found.sessions);
    assert_eq!(shown[0], 3);
    assert_eq!(shown[19], 1);
    assert!(shown.is_sorted_by(|a, b| a >= b), "{shown:?}");
    // The session past the limit, which is read to know of it, takes no room.
    // Fewer than 14 have room for three excerpts each.
    for limit in 14..20 {
        let found = search(&mut store.db, "kumquat", &Filters::default(), limit).unwrap();
        assert_eq!(found.sessions.len(), limit);
        assert_eq!(found.ranked.ended_by, Some(EndedBy::Limit));
        let used: usize = found.sessions.iter().map(|s| ROOM.len(s)).sum();
        assert!(used <= ROOM.bytes, "{limit}: {used}");
        let excerpts = found.sessions.iter().flat_map(|s| &s.hits);
        let excerpt = excerpts.map(|hit| json!(hit).to_string().len()).max();
        assert!(used + excerpt.unwrap() + 1 > ROOM.bytes, "{limit}: {used}");
    }

    let guard = serial();
    let find = |query: &str, limit: &str| {
        let args = ["search", query, "--limit", limit];
        text(&guard, &store.path, &roots, &args).0
    };
    let page = find("kumquat", "20");
    assert!(page.contains(" · the best 3 of 4 matches\n"), "{page}");
    let page = find("pool lemon gizmo quartz", "20");
    let some = " · no message holds every term, 3 of 4 terms shown\n";
    assert!(page.contains(some), "{page}");
    let page = find("pool lemon gizmo", "20");
    assert!(page.contains(" · no message holds every term\n"), "{page}");
    let page = find("kumquat OR pool lemon gizmo", "21");
    let last = page.split("\n21/21 ").nth(1).unwrap();
    assert!(last.contains(" · has: "), "{last}");
}

// Rules: search_short_ranks
#[test]
fn a_page_of_text_shows_the_sessions_below_the_fourth_in_short() {
    let filler = "无关的长段文字 ".repeat(60);
    let answer = |id: &str| format!("{filler} kumquat {id} {filler}");
    let sessions: Vec<(String, String)> = (0..12)
        .map(|n| {
            let id = format!("s{n:02}");
            let long = answer(&id);
            let answers = (1..5).map(|at| said(&id, at, "assistant", &long));
            let log = answers.fold(said(&id, 0, "user", &filler), |log, record| log + &record);
            (id, log)
        })
        .collect();
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (&**id, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &sessions);
    let guard = serial();
    let find = |limit: &str| {
        let args = ["search", "kumquat", "--limit", limit];
        text(&guard, &store.path, &roots, &args).0
    };
    let page = find("10");
    let (status, lines) = framed(&page);
    assert!(
        status.starts_with("sessidx search: 10 of 12 sessions · more: sessidx search kumquat ")
    );
    assert!(status.ends_with(" --limit 20"), "{status}");
    assert_eq!(
        lines[0],
        "from 5/12 on, one short excerpt each · `sessidx show REFERENCE`"
    );
    let ranked = |line: &&str| line.contains("/12 claude · ");
    let shown: Vec<&[&str]> = lines[2..].chunk_by(|_, next| !ranked(next)).collect();
    assert_eq!(shown.len(), 10, "{page}");
    let args = ["search", "kumquat", "--limit", "10"];
    let out = sessidx(&guard, &store.path, &roots, &args)
        .output()
        .unwrap();
    let found = stream(&out, 0);
    for (rank, session) in (1usize..).zip(shown) {
        assert!(session[0].starts_with(&format!("{rank}/12 ")), "{page}");
        let about = session[1].strip_prefix("  about: 无关").unwrap();
        assert!(!session[2].starts_with("  session "), "{page}");
        let bytes = |line: &&str| line.contains("kumquat").then(|| line.trim().len());
        let texts: Vec<_> = session.iter().filter_map(bytes).collect();
        let references: Vec<_> = session
            .iter()
            .filter_map(|line| line.trim().split_once(" · assistant · ").map(|(r, _)| r))
            .collect();
        assert_eq!(references.len(), texts.len(), "{page}");
        let row = &found[rank - 1];
        assert_eq!(row["hits"][0]["ref"], references[0]);
        if rank == 5 {
            let whole = text(&guard, &store.path, &roots, &["show", references[0]]).0;
            let id = row["session_id"].as_str().unwrap();
            assert!(whole.contains(answer(id).trim()), "{whole}");
        }
        // Each `…` adds three bytes outside the window.
        let short = |&bytes: &usize| (160..=166).contains(&bytes);
        if rank > 4 {
            assert!(about.ends_with('…') && about.len() < 80, "{about}");
            assert!(texts.len() == 1 && short(&texts[0]), "{texts:?}");
        } else {
            assert!(about.len() > 160, "{about}");
            assert!(texts.len() == 3 && texts[0] > 500, "{texts:?}");
            assert!(texts[1..].iter().all(short), "{texts:?}");
        }
    }
    assert!(!find("4").contains("one short excerpt"));
    let last = found
        .iter()
        .rfind(|record| record["type"] == "session")
        .unwrap();
    assert_eq!(last["rank"], 10);
    assert_eq!(last["hits"].as_array().unwrap().len(), 1);
    assert!(last["cut"][0]["kept"].as_u64() > Some(500), "{last}");
}

// Rules: search_short_ranks, search_excerpt
#[test]
fn only_a_short_excerpt_falls_back_to_the_start_of_a_long_match() {
    // FTS5 merges all the overlapping pairs into one span longer than 512 bytes.
    let body = format!("{}{}kumquat", "prefix ".repeat(80), "0 ".repeat(300));
    let log = said("s", 1, "assistant", &body) + &said("s", 2, "assistant", &body);
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("s", &log)]);
    let guard = serial();
    let query = r#""0 0""#;
    let page = text(&guard, &store.path, &roots, &["search", query]).0;
    let mut excerpts = page.lines().filter_map(|line| line.strip_prefix("    "));
    assert!(excerpts.next().unwrap().starts_with("prefix"), "{page}");
    assert!(excerpts.next().unwrap().starts_with("…0 0"), "{page}");
    let json = search(&mut store.db, query, &Filters::default(), 1).unwrap();
    assert_eq!(json.sessions[0].hits[1].cut[0].offset, 0);

    let args = ["search", r#""0 0" kumquat"#];
    let page = text(&guard, &store.path, &roots, &args).0;
    assert_eq!(page.matches("kumquat").count(), 2, "{page}");
}

/// Whether sessions across texts were looked for does not follow from what
/// ended the page.
// Rules: search_across
#[test]
fn a_full_page_says_that_sessions_across_messages_were_not_looked_for() {
    let filler = "unrelated words of a long text ".repeat(20);
    let mut sessions: Vec<(String, String)> = (0..80)
        .map(|n| {
            let id = format!("one{n}");
            let texts = (1..4).map(|at| {
                let text = format!("kumquat {filler} pool {filler}");
                said(&id, at, "user", &text)
            });
            let log = texts.collect();
            (id, log)
        })
        .collect();
    sessions.push((
        "apart".into(),
        said("apart", 1, "user", "kumquat") + &said("apart", 2, "assistant", "pool"),
    ));
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (&**id, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &sessions);
    let guard = serial();
    let find = |limit: &str| {
        let args = ["search", "kumquat pool", "--limit", limit];
        text(&guard, &store.path, &roots, &args).0
    };
    let note = "were not looked for, which a --limit above 80 does";
    let page = find("80");
    let (status, lines) = framed(&page);
    assert!(
        status.contains(" of 80 sessions · more: the page is full"),
        "{status}"
    );
    assert!(lines[0].ends_with(note), "{page}");
    let page = find("81");
    assert!(
        framed(&page)
            .0
            .contains(" of 81 sessions · more: the page is full")
    );
    assert!(!page.contains("not looked for"));
}

/// Sessions past the limit do not fill the page, whichever way they hold the
/// terms.
// Rules: search_matched_sessions
#[test]
fn a_limit_that_ends_a_page_is_what_its_status_raises() {
    let filler = "unrelated words of a long text ".repeat(20);
    let sessions: Vec<(String, String)> = (0..50)
        .map(|n| {
            let id = format!("s{n:02}");
            let log = if n < 12 {
                said(&id, 1, "user", &format!("kumquat pool {filler}"))
            } else {
                said(&id, 1, "user", &format!("kumquat {filler}"))
                    + &said(&id, 2, "assistant", &format!("pool {filler}"))
            };
            (id, log)
        })
        .collect();
    let sessions: Vec<(&str, &str)> = sessions.iter().map(|(id, log)| (&**id, &**log)).collect();
    let (_dir, store, roots) = indexed_files(&CLAUDE, &sessions);
    let args = ["search", "kumquat pool", "--limit", "15"];
    let page = text(&serial(), &store.path, &roots, &args).0;
    let (status, _) = framed(&page);
    assert!(
        status.starts_with("sessidx search: 15 of 50 sessions · more: sessidx search ")
            && status.ends_with(" --limit 30"),
        "{status}"
    );
}

// Rules: session_listing
#[test]
fn a_session_without_a_message_is_listed_unless_a_role_is_asked_for() {
    let guard = serial();
    let quiet = json!({"type":"file-history-snapshot","sessionId":"quiet","timestamp":"2026-10-01T08:30:00Z"});
    // A record that states a model request and holds no text.
    let thinking = json!([{"type":"thinking","thinking":"a snapshot"}]);
    let mut silent: Value = serde_json::from_str(&said("spoken", 2, "assistant", "")).unwrap();
    silent["message"] = json!({"id":"m","role":"assistant","model":"claude-x","content":thinking,
        "usage":{"input_tokens":1,"output_tokens":1}});
    let spoken = said("spoken", 1, "user", "a request") + &format!("{silent}\n");
    let (_dir, store, roots) = indexed_files(
        &CLAUDE,
        &[("quiet", &format!("{quiet}\n")), ("spoken", &spoken)],
    );
    let list = |args: &[&str]| {
        let page = text(&guard, &store.path, &roots, &[&["search"], args].concat()).0;
        assert!(!page.contains("left out: "), "{page}");
        (page.lines())
            .filter_map(|line| line.strip_prefix("  session "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(list(&[]), ["quiet", "spoken"]);
    assert_eq!(list(&["--session", "quiet"]), ["quiet"]);
    let since = ["--since", "2026-10-01T08:10:00Z"];
    let until = ["--until", "2026-10-01T08:40:00Z"];
    assert_eq!(list(&since), ["quiet"]);
    assert_eq!(list(&[since, until].concat()), ["quiet"]);
    assert_eq!(list(&["--role", "user"]), ["spoken"]);
    let page = text(&guard, &store.path, &roots, &["grep", "snapshot"]).0;
    for heading in ["quiet:1 · record", "spoken:2 · assistant record"] {
        assert!(page.contains(&format!("\n{heading} · ")), "{page}");
    }
}

// Rules: search_excerpt
#[test]
fn an_excerpt_shows_the_alternative_that_the_text_holds() {
    let filler = "unrelated words of a long text ".repeat(40);
    // The index holds of the output only what stands before the run that its
    // limit falls in. The last text has the length of an excerpt.
    let output = format!("chapterheading {} true tail", "a".repeat(3000));
    let output = json!({"type":"user","uuid":"o","sessionId":"s","timestamp":"2026-10-01T08:02:00Z",
        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":output}]}});
    let log = said(
        "s",
        1,
        "user",
        &format!("connection {filler} midway {filler} timeout"),
    ) + &format!("{output}\n")
        + &said(
            "s",
            3,
            "assistant",
            &"quince ".repeat(74)[..query::EXCERPT_BYTES],
        );
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("s", &log)]);
    for query in ["connection retry OR timeout", "timeout OR connection retry"] {
        let found = search(&mut store.db, query, &Filters::default(), 20).unwrap();
        let text = &found.sessions[0].hits[0].text;
        assert!(text.ends_with("timeout"), "{query}: {text}");
    }
    // Only an end that was cut has the mark, here or in the index.
    let guard = serial();
    for (query, marked) in [
        ("connection", (false, true)),
        ("midway", (true, true)),
        ("timeout", (true, false)),
        ("chapterheading", (false, true)),
        ("quince", (false, false)),
    ] {
        let args = ["search", query];
        let page = text(&guard, &store.path, &roots, &args).0;
        let shown = page.lines().find_map(|line| line.strip_prefix("    "));
        let shown = shown.unwrap();
        let marks = (shown.starts_with('…'), shown.ends_with('…'));
        assert_eq!(marks, marked, "{page}");
        let out = sessidx(&guard, &store.path, &roots, &args)
            .output()
            .unwrap();
        let session = &stream(&out, 0)[0];
        let cut = ["connection", "midway", "timeout"].contains(&query);
        let field = cut.then_some("/hits/0/text");
        assert_eq!(session["cut"][0]["field"].as_str(), field);
        assert_eq!(session["hits"][0]["truncated"], query == "chapterheading");
    }
}

// Rules: search_across
#[test]
fn a_session_found_across_messages_shows_the_best_text_of_each_term() {
    let filler = "unrelated words of a long text ".repeat(40);
    let texts = [
        &format!("alpha {filler}"),
        "alpha",
        &format!("alpha {filler}"),
        &format!("beta {filler} gamma"),
        "beta",
        "delta",
    ];
    let log: String = (1..)
        .zip(texts)
        .map(|(at, t)| said("s", at, "user", t))
        .collect();
    let (_dir, mut store, roots) = indexed_files(&CLAUDE, &[("s", &log)]);
    let mut find = |query: &str| {
        let found = search(&mut store.db, query, &Filters::default(), 20).unwrap();
        let hits = found.sessions.into_iter().flat_map(|s| s.hits);
        let mut hits: Vec<(String, String)> = hits.map(|h| (h.has.join(" "), h.text)).collect();
        hits.sort_unstable();
        hits
    };
    let hits = find("alpha gamma");
    assert_eq!(hits[0], ("alpha".to_owned(), "alpha".to_owned()));
    // The text also holds beta, for which it was not chosen.
    assert!(
        hits[1].0 == "gamma" && hits[1].1.ends_with(" gamma"),
        "{hits:?}"
    );
    // The better alternative stands for the session, whichever is given first.
    for query in ["alpha beta OR gamma delta", "gamma delta OR alpha beta"] {
        let has: Vec<String> = find(query).into_iter().map(|(has, _)| has).collect();
        assert_eq!(has, ["delta", "gamma"], "{query}");
    }
    let args = ["search", "alpha beta gamma delta"];
    let page = text(&serial(), &store.path, &roots, &args).0;
    assert!(page.contains(", 3 of 4 terms shown\n"), "{page}");
}
