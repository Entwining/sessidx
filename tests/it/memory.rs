use crate::common::{framed, more, serial, sessidx, stream, text};
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

/// Runs `sessidx memory` with HOME at `home` and the database inside it.
fn memory(home: &Path, args: &[&str], exit: i32) -> Vec<Value> {
    let guard = serial();
    let out = sessidx(&guard, &home.join("index.db"), &[], &["memory"])
        .args(args)
        .output()
        .unwrap();
    stream(&out, exit)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn hits(records: &[Value]) -> Vec<&Value> {
    records.iter().filter(|r| r["type"] == "memory").collect()
}

/// The last path components of each hit, in result order.
fn names(records: &[Value]) -> Vec<String> {
    hits(records)
        .iter()
        .map(|h| {
            let path = Path::new(h["path"].as_str().unwrap());
            let parent = path.parent().unwrap().file_name().unwrap();
            format!(
                "{}/{}",
                parent.to_str().unwrap(),
                path.file_name().unwrap().to_str().unwrap()
            )
        })
        .collect()
}

fn end(records: &[Value]) -> &Value {
    records.last().unwrap()
}

/// A home with Claude Code project memory, an active Codex V2 store, and an
/// older V1 store that Codex no longer reads.
fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let claude = h.join(".claude/projects/-work-alpha/memory");
    write(
        &claude.join("MEMORY.md"),
        "- [Review routing](review-routing.md) — reviewer choice for widgetry\n",
    );
    write(
        &claude.join("review-routing.md"),
        "---\nname: review-routing\n---\n\nWidgetry reviews go to a second model.\n",
    );
    write(
        &claude.join("review-routing.md.bak-1"),
        "Widgetry reviews go to the old model.\n",
    );
    write(&claude.join(".draft.md"), "Widgetry hidden draft.\n");
    // A transcript beside a memory directory is not memory.
    write(
        &h.join(".claude/projects/-work-alpha/session.jsonl"),
        "{\"widgetry\":1}\n",
    );
    let v2 = h.join(".codex/memories_v2");
    write(
        &v2.join("memory_summary.md"),
        "# Summary\n\n## User preferences\n\n- Widgetry reviews go to a second model.\n\n## Tools\n\n- Prefers rg.\n",
    );
    write(
        &v2.join("extensions/ad_hoc/notes/2026-01-02-widgetry.md"),
        "# Widgetry correction\n\nWidgetry reviews go to a second model, not the first.\n",
    );
    write(
        &v2.join("rollout_summaries/2026-01-01T00-00-00-a-widgetry.md"),
        "thread_id: synthetic\n\n## Outcome\n\nWidgetry review ran on the first model.\n",
    );
    write(
        &v2.join("rollout_summaries/2026-01-03T00-00-00-b-widgetry.md"),
        "thread_id: synthetic\n\n## Outcome\n\nWidgetry review ran on a second model.\n",
    );
    write(&v2.join("raw_memories.md"), "Widgetry raw extraction.\n");
    write(
        &v2.join("skills/widgetry/SKILL.md"),
        "Widgetry generated skill.\n",
    );
    write(
        &h.join(".codex/memories/MEMORY.md"),
        "# Old\n\nWidgetry reviews go to the first model.\n",
    );
    home
}

// Rules: memory_sources
#[test]
fn memory_reads_current_stores_by_kind_and_falls_back_to_v1() {
    let home = home();
    let h = home.path();
    let records = memory(h, &["widgetry"], 0);
    assert_eq!(
        names(&records),
        [
            "notes/2026-01-02-widgetry.md",
            "memory/review-routing.md",
            "memories_v2/memory_summary.md",
            "memory/MEMORY.md",
            "rollout_summaries/2026-01-03T00-00-00-b-widgetry.md",
            "rollout_summaries/2026-01-01T00-00-00-a-widgetry.md",
        ]
    );
    let field = |f: &str| -> Vec<Value> { hits(&records).iter().map(|h| h[f].clone()).collect() };
    assert_eq!(
        field("kind"),
        [
            "note",
            "memory",
            "summary",
            "index",
            "rollout_summary",
            "rollout_summary"
        ]
    );
    assert_eq!(
        field("agent"),
        ["codex", "claude", "codex", "claude", "codex", "codex"]
    );
    let last = end(&records);
    assert_eq!(last["complete"], true);
    assert_eq!(last["stale"], Value::Null);
    assert_eq!(last["matched_sections"], 6);
    assert_eq!(
        last["stores"],
        serde_json::json!([
            {"agent": "claude", "path": h.join(".claude/projects").display().to_string(), "files": 2, "matched_sections": 2},
            {"agent": "codex", "path": h.join(".codex/memories_v2").display().to_string(), "files": 4, "matched_sections": 4},
        ])
    );
    // Every section of every file, whether or not it matched.
    let bytes: u64 = hits(&records)
        .iter()
        .map(|h| fs::metadata(h["path"].as_str().unwrap()).unwrap().len())
        .sum();
    assert_eq!(
        last["searched"],
        serde_json::json!({"unit": "memory_sections", "records": 10, "bytes": bytes, "returned": 6, "files": 6})
    );
    // A memory search reads no index, so it creates none.
    assert!(!h.join("index.db").exists());

    // The summary's section, not its whole file, with its heading and lines.
    let summary = hits(&records)[2];
    assert_eq!(summary["heading"], "## User preferences");
    assert_eq!(summary["first_line"], 3);
    assert_eq!(summary["last_line"], 6);
    assert!(summary["modified_at"].as_str().unwrap().ends_with('Z'));

    let (page, _) = text(&serial(), &h.join("index.db"), &[], &["memory", "widgetry"]);
    let kinds: Vec<&str> = (page.lines())
        .filter_map(|line| Some(line.split_once(" · ")?.1.split_once(" · changed ")?.0))
        .collect();
    assert_eq!(
        kinds,
        [
            "codex note",
            "claude memory",
            "codex summary",
            "claude index of memories",
            "codex summary of one session",
            "codex summary of one session"
        ]
    );

    // One agent's store alone, when the other's sections fill the page.
    let codex = memory(h, &["widgetry", "--agent", "codex", "--limit", "1"], 0);
    assert_eq!(names(&codex), ["notes/2026-01-02-widgetry.md"]);
    assert_eq!(end(&codex)["stores"].as_array().unwrap().len(), 1);
    assert_eq!(end(&codex)["stores"][0]["matched_sections"], 4);
    let pi = memory(h, &["widgetry", "--agent", "pi"], 1);
    assert_eq!(end(&pi)["stores"], serde_json::json!([]));

    // `--root` names session roots, so it cannot stand for isolating `memory`.
    let rooted = memory(h, &["widgetry", "--root", "claude=/nonexistent"], 2);
    assert!(
        rooted[0]["error"].as_str().unwrap().contains("HOME"),
        "{rooted:?}"
    );

    // A store directory that is a link is followed; a file link inside a store
    // is not, since it can lead outside the store.
    let elsewhere = h.join("elsewhere");
    write(
        &elsewhere.join("linked-dir.md"),
        "Widgetry linked directory.\n",
    );
    let project = h.join(".claude/projects/-work-linked");
    fs::create_dir_all(&project).unwrap();
    std::os::unix::fs::symlink(&elsewhere, project.join("memory")).unwrap();
    let claude = h.join(".claude/projects/-work-alpha/memory");
    std::os::unix::fs::symlink(
        h.join(".codex/memories/MEMORY.md"),
        claude.join("linked.md"),
    )
    .unwrap();
    let linked = memory(h, &["widgetry"], 0);
    assert!(
        names(&linked).contains(&"memory/linked-dir.md".to_owned()),
        "{:?}",
        names(&linked)
    );
    assert!(!names(&linked).contains(&"memory/linked.md".to_owned()));
    fs::remove_dir_all(&project).unwrap();
    fs::remove_file(claude.join("linked.md")).unwrap();

    // A file or directory that cannot be read is named and leaves the result
    // incomplete; the rest is still searched.
    let note = h.join(".codex/memories_v2/extensions/ad_hoc/notes/2026-01-02-widgetry.md");
    let closed = h.join(".claude/projects/-work-closed");
    write(&closed.join("memory/x.md"), "Widgetry closed.\n");
    fs::set_permissions(&note, fs::Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let records = memory(h, &["widgetry"], 0);
    fs::set_permissions(&note, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(hits(&records).len(), 5);
    assert_eq!(end(&records)["complete"], false);
    let unreadable: Vec<_> = end(&records)["unreadable"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        unreadable,
        [
            closed.join("memory").display().to_string(),
            note.display().to_string()
        ]
    );
    assert!(end(&records).get("ended_by").is_none());

    // A `memories_v2` that cannot be read does not make the first store current.
    let v2 = h.join(".codex/memories_v2");
    fs::set_permissions(&v2, fs::Permissions::from_mode(0o000)).unwrap();
    let hidden = memory(h, &["widgetry"], 0);
    fs::set_permissions(&v2, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(hits(&hidden).iter().all(|h| h["kind"] != "consolidated"));
    assert_eq!(end(&hidden)["complete"], false);
    assert_eq!(end(&hidden)["stores"][1]["path"], v2.display().to_string());
    assert_eq!(
        end(&hidden)["unreadable"][0]["path"],
        v2.display().to_string()
    );
    // Nor does one whose existence cannot be checked.
    let codex = h.join(".codex");
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o000)).unwrap();
    let unchecked = memory(h, &["widgetry", "--agent", "codex"], 1);
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(end(&unchecked)["complete"], false);
    assert_eq!(
        end(&unchecked)["stores"][0]["path"],
        v2.display().to_string()
    );

    // Without `memories_v2`, Codex still reads its first store.
    fs::remove_dir_all(&closed).unwrap();
    fs::remove_dir_all(h.join(".codex/memories_v2")).unwrap();
    let v1 = memory(h, &["widgetry"], 0);
    assert_eq!(
        names(&v1),
        [
            "memory/review-routing.md",
            "memories/MEMORY.md",
            "memory/MEMORY.md"
        ]
    );
    assert_eq!(hits(&v1)[1]["kind"], "consolidated");

    // A home with no memory at all is a complete empty result.
    let empty = tempfile::tempdir().unwrap();
    let none = memory(empty.path(), &["widgetry"], 1);
    assert_eq!(end(&none)["complete"], true);
    assert_eq!(end(&none)["stores"][1]["files"], 0);
}

// Rules: memory_sections
#[test]
fn memory_terms_match_redacted_words_within_one_section() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let secret = format!("ghp_{}", "Zq8".repeat(12));
    write(
        &h.join(".claude/projects/-p/memory/notes.md"),
        &format!(
            "# Access\n\nThe deploy token is {secret} for gadgetry.\n\n# Denials\n\nRequests denied by the guard.\n\n```sh\n~~~\n# not a heading\nretry gadgetry\n```\n\n# 中文\n\n签名约束要先核对原始对话。\n"
        ),
    );
    // The value redaction withholds cannot be confirmed by searching for it.
    let probe = memory(h, &[&secret], 1);
    assert_eq!(end(&probe)["complete"], true);
    let records = memory(h, &["deploy token"], 0);
    let text = hits(&records)[0]["text"].as_str().unwrap();
    assert!(!text.contains(&secret), "{text}");
    assert!(text.contains("[REDACTED]"), "{text}");

    // Latin terms are whole words, as `search` matches them.
    memory(h, &["request"], 1);
    assert_eq!(
        hits(&memory(h, &["requests"], 0))[0]["heading"],
        "# Denials"
    );
    // Terms must share a section; a fenced `#` line starts none.
    memory(h, &["token guard"], 1);
    let fenced = memory(h, &["denied retry"], 0);
    assert_eq!(hits(&fenced)[0]["first_line"], 5);
    assert_eq!(hits(&fenced)[0]["last_line"], 14);
    // Chinese matches as written, inside a longer run.
    assert_eq!(hits(&memory(h, &["原始对话"], 0))[0]["heading"], "# 中文");
    // Rule: docs/formats.md `search_grammar`.
    let either = memory(h, &["deploy token OR guard"], 0);
    let headings: Vec<_> = hits(&either).iter().map(|h| &h["heading"]).collect();
    assert_eq!(headings, ["# Access", "# Denials"]);
}

// Rules: memory_page
#[test]
fn memory_pages_end_by_limit_or_size_and_cut_long_sections() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let mut sections = String::new();
    for i in 0..60 {
        sections.push_str(&format!(
            "## Topic {i}\n\nGizmo fact {i}. {}\n\n",
            "Filler words. ".repeat(40)
        ));
    }
    write(&h.join(".claude/projects/-p/memory/many.md"), &sections);
    let limited = memory(h, &["gizmo", "--limit", "2"], 0);
    assert_eq!(hits(&limited).len(), 2);
    assert_eq!(end(&limited)["ended_by"], "limit");
    assert_eq!(end(&limited)["matched_sections"], 60);
    assert_eq!(end(&limited)["complete"], false);

    let huge = h.join(".claude/projects/-q/memory/huge.md");
    write(
        &huge,
        &format!("# Gizmo {}\n\nGizmo.\n", "word ".repeat(6000)),
    );
    let alone = memory(h, &["gizmo", "--limit", "1000"], 0);
    assert_eq!(names(&alone)[0], "memory/huge.md");
    assert_eq!(hits(&alone).len(), 1);
    assert_eq!(end(&alone)["ended_by"], "page_size");
    fs::remove_file(&huge).unwrap();

    let full = memory(h, &["gizmo", "--limit", "1000"], 0);
    assert_eq!(end(&full)["ended_by"], "page_size");
    let page: usize = full[..full.len() - 1]
        .iter()
        .map(|r| r.to_string().len() + 1)
        .sum();
    assert!(page <= 24 * 1024, "{page}");
    assert!(hits(&full).len() > 2);

    // The text says what shows more, and what was not read.
    let read = |args: &[&str]| {
        let args = [&["memory", "gizmo OR gadget"], args].concat();
        text(&serial(), &h.join("index.db"), &[], &args).0
    };
    let page = read(&["--limit", "3"]);
    let (status, _) = framed(&page);
    assert!(status.starts_with(
        "sessidx memory: 3 of 60 sections in 1 memory file · read as gizmo OR gadget · more: "
    ));
    assert!(more(status).unwrap().ends_with(" --limit 6"), "{status}");
    let page = read(&["--limit", "1000"]);
    let full = more(framed(&page).0).unwrap();
    assert_eq!(
        full,
        "the page is full, so add a term or narrow with --agent"
    );
    // A long query stands in the reading, the other reading, and the way on,
    // and as many sections as fit beside them do.
    let others = format!(" OR {}", "another".repeat(6)).repeat(60);
    let long = format!("gadget pool OR gizmo{others}");
    let read_long = |limit: usize| {
        let args = ["memory", &long, "--limit", &limit.to_string()];
        text(&serial(), &h.join("index.db"), &[], &args).0
    };
    let page = read_long(1000);
    let here = framed(&page).0.strip_prefix("sessidx memory: ").unwrap();
    let fit: usize = here.split_once(" of 60 ").unwrap().0.parse().unwrap();
    let page = read_long(fit);
    assert!(more(framed(&page).0).unwrap().contains(" --limit "));
    assert!(page.len() <= 24 * 1024, "{}", page.len());
    for i in 0..5 {
        let path = h.join(format!(".claude/projects/-p/memory/closed{i}.md"));
        write(&path, "gizmo");
        fs::set_permissions(path, fs::Permissions::from_mode(0o0)).unwrap();
    }
    let page = read(&["--limit", "2"]);
    let (_, lacks) = framed(&page)
        .0
        .split_once(" · INCOMPLETE: cannot read ")
        .unwrap();
    assert_eq!(
        lacks
            .matches("; make it readable and run this again")
            .count(),
        3
    );
    assert!(
        lacks.contains(" | 2 paths more cannot be read either · more: "),
        "{lacks}"
    );
    for i in 0..2 {
        fs::remove_file(h.join(format!(".claude/projects/-p/memory/closed{i}.md"))).unwrap();
    }
    assert!(!read(&["--limit", "2"]).contains(" cannot be read either"));

    // The first of two lines holding every term starts the excerpt.
    let long = format!(
        "# Long\n\n{}The gizmo rule is here.\n{}The gizmo rule again.\n{}",
        "Lead line.\n".repeat(200),
        "Trail line.\n".repeat(100),
        "Trail line.\n".repeat(100)
    );
    write(&h.join(".claude/projects/-p/memory/many.md"), &long);
    let cut = memory(h, &["gizmo rule"], 0);
    let hit = hits(&cut)[0];
    let text = hit["text"].as_str().unwrap();
    assert!(text.starts_with("The gizmo rule is here."), "{text}");
    assert_eq!(text.len(), 1024);
    assert_eq!(hit["cut"][0]["field"], "/text");
    assert_eq!(hit["cut"][0]["bytes"], long.len());
    assert_eq!(hit["cut"][0]["offset"], long.find("The gizmo").unwrap());
    assert_eq!(hit["cut"][0]["kept"], 1024);

    // Only an end that was cut has the mark, and the heading stands above a
    // part without it.
    let page = read(&[]);
    assert!(page.contains("\n    # Long\n    …The gizmo rule is here.\n"));
    assert!(framed(&page).1.iter().any(|line| line.ends_with('…')));
    let args = ["memory", "long"];
    let (page, _) = crate::common::text(&serial(), &h.join("index.db"), &[], &args);
    assert!(page.contains("\n    # Long\n") && !page.contains("…# Long"));

    // It counts the terms of what the section holds, not of the other
    // alternative.
    let other = memory(h, &["lead absent OR gizmo"], 0);
    assert_eq!(hits(&other)[0]["cut"], hit["cut"]);

    // A match near the end shows the section's last 1,024 bytes.
    let tail = format!(
        "# Tail\n\n{}The gizmo rule ends it.\n",
        "Lead line.\n".repeat(200)
    );
    write(&h.join(".claude/projects/-p/memory/many.md"), &tail);
    let hit = hits(&memory(h, &["gizmo rule"], 0))[0].clone();
    let text = hit["text"].as_str().unwrap();
    assert!(text.ends_with("The gizmo rule ends it.\n"), "{text}");
    assert_eq!(hit["cut"][0]["offset"], tail.len() - 1024);
    assert_eq!(hit["cut"][0]["kept"], 1024);
    let page = read(&[]);
    assert!(page.contains("\n    The gizmo rule ends it.\n"), "{page}");
}

#[test]
fn memory_pages_stay_whole_at_24_kib_and_a_deadline_leaves_files_unread() {
    use sessidx::memory::{self, EndedBy, Hit, Kind};
    let hit = |text: String| Hit {
        agent: &sessidx::adapters::CLAUDE,
        kind: Kind::Memory,
        path: "/m.md".into(),
        first_line: 1,
        last_line: 1,
        heading: None,
        modified_at: None,
        text,
        cut: Vec::new(),
    };
    let line = |h: &Hit| serde_json::to_string(h).unwrap().len() + r#","type":"memory""#.len() + 1;
    let first = hit("a".repeat(12_000));
    let rest = 24 * 1024 - line(&first) - line(&hit(String::new()));
    let mut hits = vec![first, hit("b".repeat(rest))];
    assert_eq!(hits.iter().map(line).sum::<usize>(), 24 * 1024);
    assert_eq!(memory::page(&mut hits, 20, crate::common::ROOM), None);
    assert_eq!(hits.len(), 2);
    hits[1].text.push('b');
    assert_eq!(
        memory::page(&mut hits, 20, crate::common::ROOM),
        Some(EndedBy::PageSize)
    );
    assert_eq!(hits.len(), 1);

    let home = home();
    let terms = sessidx::query::Terms::parse("widgetry").unwrap();
    let late = memory::search(home.path(), &[], &terms, std::time::Instant::now());
    assert!(late.hits.is_empty());
    assert_eq!(late.files_left, 6);
    assert_eq!(
        late.incomplete(),
        ["the time ran out with 6 files unread; run this again, or with --agent"]
    );
}
