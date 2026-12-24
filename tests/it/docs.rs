use crate::common::{serial, sessidx, shell, stream, three_agents};
use std::{path::Path, process::Output, sync::MutexGuard};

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
    let views: Result<std::collections::BTreeSet<_>, _> = views.collect();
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

#[test]
fn formats_rows_name_existing_fixtures_and_tests() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let formats = std::fs::read_to_string(root.join("docs/formats.md")).unwrap();
    let test_fn = |file: &str, name: &str| {
        std::fs::read_to_string(root.join(file))
            .unwrap()
            .contains(&format!("#[test]\nfn {name}("))
    };
    let mut tests = Vec::new();
    let mut in_rules = false;
    for line in formats.lines() {
        if line == "| Rule | Fixture | Reason | Regression test |" {
            in_rules = true;
        } else if !line.starts_with('|') {
            in_rules = false;
        } else if in_rules && !line.starts_with("| ---") {
            let cell = line.trim_end_matches('|').rsplit(" | ").next().unwrap();
            tests.push(cell.trim().trim_matches('`').to_owned());
        }
    }
    assert!(tests.len() > 100, "rule tables not found");
    let files: Vec<_> = std::fs::read_dir(root.join("tests/it"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().into_owned())
        // Rules that only code inside their module can test.
        .chain(
            [
                "src/clone/tests.rs",
                "src/archive/tests.rs",
                "src/archive/container/tests.rs",
                "src/archive/opaque/tests.rs",
                "src/query/grep/tests.rs",
                "src/query/ranges/tests.rs",
            ]
            .map(str::to_owned),
        )
        .collect();
    for name in &tests {
        assert!(
            files.iter().any(|f| test_fn(f, name)),
            "formats.md names missing test {name}"
        );
    }
    let references = regex::Regex::new(r"`(tests/[^`\s:\[]+)(?:::([a-z0-9_]+))?").unwrap();
    for c in references.captures_iter(&formats) {
        assert!(
            root.join(&c[1]).exists(),
            "formats.md names missing file {}",
            &c[1]
        );
        if let Some(name) = c.get(2) {
            assert!(
                test_fn(&c[1], name.as_str()),
                "formats.md names missing test {}::{}",
                &c[1],
                name.as_str()
            );
        }
    }
}
