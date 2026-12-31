use crate::common::{serial, sessidx, shell, stream, three_agents};
use std::{collections::BTreeSet, path::Path, process::Output, sync::MutexGuard};

const SKILL: &str = include_str!("../../skills/sessidx/SKILL.md");
const SQL: &str = include_str!("../../skills/sessidx/references/sql.md");
const COUNTING: &str = include_str!("../../skills/sessidx/references/counting.md");

/// A scratch HOME whose default roots link to the README's fixture, so that
/// documented commands run verbatim.
fn fixture_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/readme");
    for (root, dir) in [
        (".claude/projects", "claude"),
        (".codex/sessions", "codex"),
        (".pi/agent/sessions", "pi"),
    ] {
        let link = home.path().join(root);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(fixture.join(dir), link).unwrap();
    }
    home
}

fn run(serial: &MutexGuard<()>, home: &Path, command: &str) -> Output {
    let bin = Path::new(env!("CARGO_BIN_EXE_sessidx")).parent().unwrap();
    shell(serial, command)
        .env("HOME", home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap()
}

#[test]
fn readme_examples_print_their_shown_output_for_the_readme_fixture() {
    let serial = serial();
    let readme = include_str!("../../README.md");
    let home = fixture_home();
    let mut examples: Vec<(&str, String)> = Vec::new();
    let mut in_console = false;
    for line in readme.lines() {
        if line.starts_with("```") {
            in_console = line == "```console";
        } else if let (true, Some(command)) = (in_console, line.strip_prefix("$ ")) {
            examples.push((command, String::new()));
        } else if in_console {
            let shown = &mut examples.last_mut().unwrap().1;
            shown.push_str(line);
            shown.push('\n');
        }
    }
    assert_eq!(examples.len(), 3, "README console examples not found");
    for (command, shown) in examples {
        let out = run(&serial, home.path(), command);
        assert!(out.status.success(), "{command}: {out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), shown, "{command}");
    }
}

#[test]
fn skill_names_only_commands_and_options_the_cli_accepts() {
    let serial = serial();
    let skill = [SKILL, SQL, COUNTING].concat();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let mut help = String::new();
    let verbs = regex::Regex::new(r"(?m)(?:`|^)sessidx ([a-z]+)").unwrap();
    for verb in verbs.captures_iter(&skill).map(|c| c[1].to_owned()) {
        let out = sessidx(&serial, &db, &[], &[&verb, "--help"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "sessidx {verb} --help");
        help.push_str(&String::from_utf8_lossy(&out.stdout));
    }
    let options = regex::Regex::new(r"--[a-z][a-z-]*").unwrap();
    for option in options.find_iter(&skill).map(|m| m.as_str()) {
        let listed = regex::Regex::new(&format!("{}(?:[^a-z-]|$)", regex::escape(option))).unwrap();
        assert!(listed.is_match(&help), "{option} is not a sessidx option");
    }
}

#[test]
fn skill_examples_run() {
    let serial = serial();
    let home = fixture_home();
    let id = "a1b2c3d4-0000-4000-8000-000000000001";
    let lines = regex::Regex::new(r"\b4\d\d\b").unwrap();
    let mut ran = 0;
    for page in [SKILL, SQL, COUNTING] {
        for block in page.split("```sh\n").skip(1) {
            for example in block.split("\n```").next().unwrap().lines() {
                let example = lines.replace_all(example, "1").replace("SESSION", id);
                let out = run(&serial, home.path(), &example);
                assert_ne!(out.status.code(), Some(2), "{example}: {out:?}");
                assert!(out.stderr.is_empty(), "{example}: {out:?}");
                ran += 1;
            }
        }
    }
    assert!(ran > 10, "examples not found");
}

// Rules: session_search, sql_fts_query
#[test]
fn the_sql_example_counts_one_conversation_per_parent_even_when_a_session_continues() {
    let logs = ["first", "first", "second"].map(|parent| {
        let message = serde_json::json!({"type":"user","agentId":"worker","sessionId":parent,
            "message":{"role":"user","content":"connection refused"}});
        format!("{message}\n")
    });
    let (home, store, roots) = crate::common::indexed_files(
        &sessidx::adapters::CLAUDE,
        &[("one", &logs[0]), ("two", &logs[1]), ("three", &logs[2])],
    );
    let example = SQL.lines().find(|line| line.contains("fts MATCH")).unwrap();
    let command = format!(r#"{example} --db "$HOME/index.db" --root claude="$HOME/logs""#);
    let guard = serial();
    let check = |sessions| {
        let sql = stream(&run(&guard, home.path(), &command), 0);
        assert_eq!(
            sql[0],
            serde_json::json!({"agent":"claude","sessions":sessions})
        );
        let search = sessidx(&guard, &store.path, &roots, &["search", "connection"])
            .output()
            .unwrap();
        let rows = stream(&search, 0);
        assert_eq!(rows.last().unwrap()["matched_sessions"], sql[0]["sessions"]);
    };
    check(2);
    store
        .db
        .execute("UPDATE transcripts SET session_id=''", [])
        .unwrap();
    check(3);
    assert!(sessidx::query::session_transcripts(&store.db, "").is_err());
}

/// An agent that reads the table writes its first query without looking the
/// columns up.
#[test]
fn skill_lists_every_relation_with_its_columns() {
    let (_dir, store, _roots) = three_agents();
    let columns = |relation: &str| -> Vec<String> {
        let sql = "SELECT name FROM pragma_table_info(?1)";
        let mut stmt = store.db.prepare(sql).unwrap();
        let names = stmt.query_map([relation], |r| r.get(0)).unwrap();
        names.collect::<Result<_, _>>().unwrap()
    };
    let named = regex::Regex::new("`([a-z0-9_]+)`").unwrap();
    let names = |text: &str| -> Vec<String> {
        named.captures_iter(text).map(|c| c[1].to_owned()).collect()
    };
    let shared = SQL
        .lines()
        .find(|line| line.starts_with("All but `sessions`"));
    let shared = names(shared.unwrap().split(", so ").next().unwrap());
    let shared: Vec<_> = shared.into_iter().skip(2).collect();
    let mut listed = std::collections::BTreeMap::new();
    for row in SQL.lines().filter(|line| line.starts_with("| `")) {
        let cells: Vec<&str> = row.split(" | ").collect();
        listed.insert(names(cells[0]).remove(0), names(cells[2]));
    }
    let requests = listed["requests"].clone();
    for (relation, own) in &mut listed {
        match relation.as_str() {
            "sessions" | "typed_commands" => {}
            "request_passes" => {
                assert_eq!(own.pop().unwrap(), "requests");
                own.extend(requests.iter().chain(&shared).cloned());
            }
            _ => own.extend(shared.iter().cloned()),
        }
        let mut actual = columns(relation);
        actual.sort();
        own.sort();
        assert_eq!(*own, actual, "{relation}");
    }
    let mut stmt = store
        .db
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'view' AND name NOT LIKE '%\\_base' ESCAPE '\\'")
        .unwrap();
    let views = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
    let views: Result<BTreeSet<_>, _> = views.collect();
    assert_eq!(views.unwrap(), listed.into_keys().collect());
}

#[test]
fn cli_contract_lists_every_count_field() {
    let serial = serial();
    let contract = include_str!("../../docs/cli.md");
    let (_dir, store, roots) = three_agents();
    for metric in ["commands", "failures", "denials", "usage", "compactions"] {
        // Requests and compactions run no program.
        let programs: &[&[&str]] = match metric {
            "usage" | "compactions" => &[&[]],
            _ => &[&[], &["--program", "rg"]],
        };
        for &program in programs {
            let mut args = vec!["count", metric, "--by"];
            args.extend(program);
            let rows = stream(
                &sessidx(&serial, &store.path, &roots, &args)
                    .output()
                    .unwrap(),
                0,
            );
            for field in rows[0].as_object().unwrap().keys() {
                assert!(contract.contains(&format!("`{field}`")), "{metric} {field}");
            }
        }
    }
}

/// Someone whose change breaks a test finds the reason of its rule, and a rule
/// without a test is seen.
#[test]
fn every_rule_is_named_above_a_test() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let formats = include_str!("../../docs/formats.md");
    let row = regex::Regex::new(r"(?m)^\| `([a-z0-9_]+)` \| ").unwrap();
    let rules: BTreeSet<_> = row
        .captures_iter(formats)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    assert!(rules.len() > 100, "rule tables not found");
    let mut sources = String::new();
    let mut directories = vec![root.join("tests/it"), root.join("src")];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|x| x == "rs") {
                sources += &std::fs::read_to_string(path).unwrap();
            }
        }
    }
    let above = regex::Regex::new(r"(?m)((?:^// Rules: .+\n)+)#\[test\]").unwrap();
    let named: BTreeSet<_> = above
        .captures_iter(&sources)
        .flat_map(|c| c.get(1).unwrap().as_str().lines())
        .flat_map(|line| line["// Rules: ".len()..].split(", "))
        .collect();
    assert_eq!(rules, named);
}
