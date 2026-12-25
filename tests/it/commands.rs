use crate::common::{call_sites, parse_one};
use sessidx::adapters::{CLAUDE, CODEX};
use sessidx::shell;

// Rules: shell_argv_assignments
#[test]
fn suffix_assignments_stay_in_argv_and_prefix_assignments_do_not() {
    for (command, expected) in [
        ("make CC=clang all", vec!["make", "CC=clang", "all"]),
        (
            "gh api repos/o/r/issues -f title=hello -F draft=true",
            vec![
                "gh",
                "api",
                "repos/o/r/issues",
                "-f",
                "title=hello",
                "-F",
                "draft=true",
            ],
        ),
        ("FOO=1 env", vec!["env"]),
    ] {
        let items = parse_one(
            &CLAUDE,
            &serde_json::json!({"type":"assistant","uuid":"assign","sessionId":"claude-assign","message":{"role":"assistant","content":[{"type":"tool_use","id":"call-assign","name":"Bash","input":{"command":command}}]}}),
        );
        let sites: Vec<_> = call_sites(&CLAUDE, &items);
        assert_eq!(sites.len(), 1, "{command}");
        assert_eq!(
            sites[0].argv.iter().map(|a| &**a).collect::<Vec<_>>(),
            expected,
            "{command}"
        );
    }
}

// Rules: shell_ast
#[test]
fn brush_sites_include_nested_syntax_without_counting_quoted_program_names() {
    let sites = shell::sites(
        "rg one src | cat; if test -d src; then rg two src; fi; echo \"$(rg three src)\"; printf 'rg is an argument'; f() { rg four src; }; cat <(rg five src); while read l; do echo \"$l\"; done < <(rg six src); cat <<< \"$(rg seven src)\"; cat <<EOF\n$(rg eight src)\nEOF\n",
    );
    assert_eq!(
        sites
            .iter()
            .filter(|s| s.program.as_deref() == Some("rg"))
            .count(),
        8
    );
    assert!(sites.iter().all(|s| s.parsed));
    assert_eq!(
        shell::sites("printf 'rg quoted'; cat <<'EOF'\n$(rg quoted)\nEOF\n")
            .iter()
            .filter(|s| s.program.as_deref() == Some("rg"))
            .count(),
        0
    );
    let unparsed = shell::sites("echo 'unterminated");
    assert_eq!(unparsed.len(), 1);
    assert!(!unparsed[0].parsed);
}

// Rules: code_mode_literals, code_mode_opaque, code_mode_escape, code_mode_template
// Rules: code_mode_duplicate, code_mode_override, code_mode_field_array, code_mode_field_regex
// Rules: code_mode_quoted_control, code_mode_comments, code_mode_quoted_key
// Rules: code_mode_empty_literal, code_mode_value_end, code_mode_receiver
// Rules: code_mode_regex_control
#[test]
fn codex_code_mode_literals_decode_exactly_and_other_sites_stay_unparsed() {
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/code-mode.json")).unwrap();
    // Longer than any fixture literal: size caps must not make ordinary commands opaque.
    let long = serde_json::json!({"name":"long","source":format!("tools.exec_command({{cmd: \"rg {}\"}});", "a".repeat(2000)),"programs":["rg"],"unparsed":0});
    for f in fixtures.as_array().unwrap().iter().chain([&long]) {
        let items = parse_one(
            &CODEX,
            &serde_json::json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"wrapper","input":f["source"]}}),
        );
        let sites = call_sites(&CODEX, &items);
        let mut programs: Vec<_> = sites.iter().filter_map(|s| s.program.as_deref()).collect();
        let mut expected: Vec<_> = f["programs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        programs.sort();
        expected.sort();
        assert_eq!(programs, expected, "{}", f["name"]);
        assert_eq!(
            sites.iter().filter(|s| !s.parsed).count(),
            f["unparsed"].as_u64().unwrap() as usize,
            "{}",
            f["name"]
        );
        if let Some(argv) = f["argv"].as_array() {
            let expected: Vec<Vec<String>> =
                serde_json::from_value(serde_json::Value::Array(argv.clone())).unwrap();
            assert_eq!(
                sites
                    .iter()
                    .map(|s| s.argv.iter().map(|a| a.to_string()).collect())
                    .collect::<Vec<Vec<String>>>(),
                expected,
                "{}",
                f["name"]
            );
        }
    }
}

// Rules: values_from_text
#[test]
fn a_program_is_kept_only_when_full_redaction_leaves_it_unchanged() {
    let random = "zQ8vN2rK7xP4mT9aF6wH3cS5";
    for (command, program) in [
        (format!("./bin/{random} x"), None),
        (format!("./node_modules/.bin/{random}/tool x"), Some("tool")),
    ] {
        let r = parse_one(
            &CLAUDE,
            &serde_json::json!({"type":"assistant","uuid":"u","sessionId":"s","message":{"role":"assistant","content":[{"type":"tool_use","id":"c","name":"Bash","input":{"command":command}}]}}),
        );
        let site = call_sites(&CLAUDE, &r).remove(0);
        assert!(site.parsed, "{command}");
        assert_eq!(site.program.as_deref(), program, "{command}");
        assert!(site.argv[0].contains("[REDACTED]"), "{command}");
    }
}
