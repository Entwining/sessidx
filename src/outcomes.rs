use crate::{
    model::{Denial, Outcome},
    normalize::text,
};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static EXIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*(?:Process exited with code|Exit code:)\s*(-?\d+)\s*$")
        .expect("static regex is valid")
});
static PARTIAL_REJECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""status"\s*:\s*"rejected"\s*,\s*"reason"\s*:\s*("(?:\\.|[^"\\])*")"#)
        .expect("static regex is valid")
});
// Rule: docs/formats.md `reason_marker`.
static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\[(policy|coverage|error):([a-z][a-z0-9.-]{0,62})/([A-Za-z0-9_.-]{1,63})\](?: |$)",
    )
    .expect("static regex is valid")
});
/// What one agent words its own way in a failed result that it flags.
pub struct Wording {
    /// A whole leading block that says only that the call was blocked.
    pub blocked: Option<&'static str>,
    /// The channel that the first line of a block names where no shared
    /// wording does, told whether the block leads the output.
    pub line: fn(&str, bool) -> Option<&'static str>,
}

/// What the output of a result has said so far.
#[derive(Default)]
struct Stated {
    ok: Option<bool>,
    denials: Vec<Denial>,
}

/// Reads the denials that the output of a result words, for a record that
/// carries its own error flag: `ok` is what that says.
pub fn flagged_result(ok: Option<bool>, output: &Value, wording: &Wording) -> Vec<Denial> {
    let mut stated = Stated {
        ok,
        ..Stated::default()
    };
    flag_blocks(output, wording, &mut stated, &mut true);
    stated.denials
}

/// Reads the outcome and denials of a result that only its output states:
/// script summaries, shell and MCP transports, and rejections. `rejected` is
/// the channel of the rejection that the reply as a whole is.
pub fn script_result(output: &Value, rejected: Option<&'static str>) -> (Outcome, Vec<Denial>) {
    let mut texts = Vec::new();
    let mut stated = Stated {
        denials: rejected.map(Denial::channel).into_iter().collect(),
        ..Stated::default()
    };
    structured(output, &mut texts, &mut stated, 0);
    let mut codes = Vec::new();
    let mut failed = stated.ok == Some(false);
    for s in &texts {
        for capture in EXIT.captures_iter(s) {
            if let Ok(code) = capture[1].parse::<i64>() {
                codes.push(code);
            }
        }
        if s.trim_start().starts_with("Script failed")
            || s.trim_start().starts_with("Script error:")
        {
            failed = true;
        }
        script_denials(s, &mut stated);
    }
    failed |= !stated.denials.is_empty() || codes.iter().any(|n| *n != 0);
    // Mixed shell/MCP outcomes: tests/fixtures/outcomes.jsonl.
    if failed || stated.ok.is_none() && !codes.is_empty() {
        stated.ok = Some(!failed);
    }
    let exit_code = codes
        .iter()
        .copied()
        .find(|n| *n != 0)
        .or_else(|| codes.first().copied());
    // Rule: docs/formats.md `exit_code_outcome`.
    let source = match stated.ok {
        None => "none",
        ok if ok == exit_code.map(|n| n == 0) => "exit_code",
        Some(_) => "text",
    };
    let outcome = Outcome {
        ok: stated.ok,
        source,
        exit_code,
    };
    (outcome, stated.denials)
}

fn structured(v: &Value, texts: &mut Vec<String>, stated: &mut Stated, depth: usize) {
    // String values are parsed again as JSON, so the parser's own nesting
    // limit does not bound this recursion; deeper values stay unclassified.
    if depth > 32 {
        return;
    }
    let depth = depth + 1;
    match v {
        Value::Array(a) => {
            for v in a {
                structured(v, texts, stated, depth);
            }
        }
        Value::Object(m) => {
            if let Some(error) = m.get("isError").and_then(Value::as_bool) {
                stated.ok = Some(!error && stated.ok != Some(false));
                // A call that Codex skips returns its reason as the only text
                // of a failed result; in any other the words are the
                // server's. Rule: docs/formats.md `codex_rejection_position`.
                if error
                    && let Some([item]) = m
                        .get("content")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                    && let Some(source) = item["text"].as_str().and_then(crate::adapters::rejection)
                {
                    crate::adapters::reject(&mut stated.denials, source);
                }
            }
            // Codex Promise outcomes and shell transports: tests/fixtures/outcomes.jsonl.
            if let Some(status) = m.get("status").and_then(Value::as_str) {
                if status == "rejected" {
                    let reason = m
                        .get("reason")
                        .or_else(|| m.get("error"))
                        .map(|r| r.get("message").map(text).unwrap_or_else(|| text(r)))
                        .unwrap_or_default();
                    stated.ok = Some(false);
                    if let Some(source) = crate::adapters::rejection(&reason) {
                        crate::adapters::reject(&mut stated.denials, source);
                    }
                    if reason
                        .trim_start()
                        .starts_with("Command blocked by PreToolUse hook:")
                    {
                        stated
                            .denials
                            .push(codex_hook_denial("batch_hook", reason.trim_start()));
                    }
                } else if status == "fulfilled"
                    && let Some(v) = m.get("value")
                {
                    structured(v, texts, stated, depth);
                }
                return;
            }
            if let Some(n) = m.get("exit_code").and_then(Value::as_i64) {
                texts.push(format!("Exit code: {n}"));
                return;
            }
            if m.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t == "input_text" || t == "text")
            {
                if let Some(v) = m.get("text") {
                    structured(v, texts, stated, depth);
                }
                return;
            }
            // Codex {i,result}/{index,result} envelopes: tests/fixtures/outcomes.jsonl.
            for key in ["content", "results", "items", "result"] {
                if let Some(v) = m.get(key) {
                    structured(v, texts, stated, depth);
                }
            }
            // Labeled shell/MCP transports: tests/fixtures/envelopes.json.
            for (key, v) in m {
                if !matches!(
                    key.as_str(),
                    "content" | "results" | "items" | "result" | "output" | "stdout" | "stderr"
                ) && (v.get("exit_code").and_then(Value::as_i64).is_some()
                    && v.get("output").is_some()
                    || v.get("isError").and_then(Value::as_bool).is_some()
                        && v.get("content").is_some())
                {
                    structured(v, texts, stated, depth);
                }
            }
        }
        Value::String(s) => string_outcome(s, texts, stated, depth),
        _ => {}
    }
}

/// A string value's script summary, and the JSON values it holds.
fn string_outcome(s: &str, texts: &mut Vec<String>, stated: &mut Stated, depth: usize) {
    let mut candidate = s.trim();
    let truncated = candidate.starts_with("Warning: truncated output");
    if candidate.starts_with("Script completed")
        || candidate.starts_with("Script failed")
        || candidate.starts_with("Script error:")
    {
        texts.push(
            candidate
                .lines()
                .take_while(|l| *l != "Output:")
                .collect::<Vec<_>>()
                .join("\n"),
        );
        if let Some((_, tail)) = candidate.split_once("\nOutput:\n") {
            candidate = tail.trim();
        }
    }
    if candidate.starts_with("Warning: truncated output")
        && let Some((_, tail)) = candidate.split_once("\n\n")
    {
        candidate = tail.trim();
    }
    let mut values = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
    let mut parsed = false;
    while let Some(Ok(v)) = values.next() {
        if matches!(v, Value::Object(_) | Value::Array(_)) {
            structured(&v, texts, stated, depth);
            parsed = true;
        } else {
            break;
        }
    }
    // Truncated Codex batches retain complete rejection values: tests/fixtures/truncated.jsonl.
    if truncated {
        for capture in PARTIAL_REJECTION.captures_iter(&candidate[values.byte_offset()..]) {
            if let Ok(reason) = serde_json::from_str::<Value>(&capture[1]) {
                structured(
                    &serde_json::json!({"status":"rejected","reason":reason}),
                    texts,
                    stated,
                    depth,
                );
            }
        }
    }
    if !parsed {
        texts.push(candidate.into());
    }
}

/// Published guard sentences with their class, public reason ID, and the
/// producer commit, file and line that printed them. Frozen: the table never
/// gains rows. Rule: docs/formats.md `legacy_guard_sentences`.
pub const GUARD_REASONS: &[(&str, &str, &str, &str)] = &[
    (
        "The agent guard cannot inspect this shell syntax.",
        "coverage",
        "unsupported_shell_syntax",
        "Entwining/agent-guard@3d74318573e3ee4cd9342dc359f2de7241411711:src/reasons.ts:2",
    ),
    (
        "This reads a protected macOS app-data directory.",
        "policy",
        "app_data",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:2",
    ),
    (
        "A scan rooted at the home directory or ~/Library reaches every app-data entry.",
        "policy",
        "broad_scan",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:3",
    ),
    (
        "This reads a credential or environment file.",
        "policy",
        "credential_file",
        "Entwining/agent-guard@97b0ed550bcd997f8757bc3acb5fc47a90139221:src/reasons.ts:6",
    ),
    (
        "reading .env file contents would expose secrets.",
        "policy",
        "credential_file",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:26",
    ),
    (
        "reading sensitive file contents.",
        "policy",
        "credential_file",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:33",
    ),
    (
        "Credential and environment files are opaque client inputs; do not display their contents.",
        "policy",
        "credential_file",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:90",
    ),
    (
        "This inline code names a credential or environment file.",
        "policy",
        "inline_credential_file",
        "Entwining/agent-guard@97b0ed550bcd997f8757bc3acb5fc47a90139221:src/reasons.ts:8",
    ),
    (
        "A recursive search that includes hidden files can read credentials.",
        "policy",
        "hidden_search",
        "Entwining/agent-guard@3d74318573e3ee4cd9342dc359f2de7241411711:src/reasons.ts:7",
    ),
    (
        "This dumps environment or shell variables, including secrets.",
        "policy",
        "variable_dump",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:5",
    ),
    (
        "dumps environment variables including secrets.",
        "policy",
        "variable_dump",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:12",
    ),
    (
        "dumps shell variables including secrets.",
        "policy",
        "variable_dump",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:19",
    ),
    (
        "Do not dump the process environment.",
        "policy",
        "variable_dump",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:68",
    ),
    (
        "Do not dump an envchain namespace.",
        "policy",
        "variable_dump",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:76",
    ),
    (
        "Do not dump exported variables.",
        "policy",
        "variable_dump",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:100",
    ),
    (
        "Do not dump shell variables.",
        "policy",
        "variable_dump",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:108",
    ),
    (
        "This prints the value of a credential variable.",
        "policy",
        "credential_variable",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:6",
    ),
    (
        "printing secret variable values.",
        "policy",
        "credential_variable",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:55",
    ),
    (
        "Do not print credential environment variables.",
        "policy",
        "credential_variable",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:96",
    ),
    (
        "Do not print credential shell variables.",
        "policy",
        "credential_variable",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:114",
    ),
    (
        "This prints a Git hosting token.",
        "policy",
        "git_hosting_token",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:7",
    ),
    (
        "gh auth token prints GitHub credentials.",
        "policy",
        "git_hosting_token",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:50",
    ),
    (
        "Do not print Git hosting credentials.",
        "policy",
        "git_hosting_token",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:122",
    ),
    (
        "Token-display flags are not allowed in gh auth status.",
        "policy",
        "git_hosting_token",
        "liby/dotfiles@e0bc28ae5873e672eb4123e5588ceac5276717bc:dot_claude/hooks/executable_pre-tool-guard.py:21",
    ),
    (
        "This extracts a password from the macOS Keychain.",
        "policy",
        "keychain",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:8",
    ),
    (
        "Do not extract credentials from the macOS Keychain.",
        "policy",
        "keychain",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:136",
    ),
    (
        "This prints a stored secret or access token.",
        "policy",
        "stored_secret",
        "Entwining/agent-guard@7500ceae31a2db76850056ed7c351b946d08acf2:src/reasons.ts:13",
    ),
    (
        "curl verbose or trace output can print HTTP headers including Authorization.",
        "policy",
        "curl_trace",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:9",
    ),
    (
        "curl verbose prints HTTP headers including Authorization.",
        "policy",
        "curl_trace",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:45",
    ),
    (
        "Authenticated curl tracing can print credential headers.",
        "policy",
        "curl_trace",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:155",
    ),
    (
        "This sends the contents of a credential file.",
        "policy",
        "credential_upload",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:10",
    ),
    (
        "This reads private material in the named .ssh directory or its filesystem alias.",
        "policy",
        "ssh_private",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/policy.rs:26",
    ),
    (
        "This reads private material under ~/.ssh.",
        "policy",
        "ssh_private",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:11",
    ),
    (
        "reading SSH private key.",
        "policy",
        "ssh_private",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:39",
    ),
    (
        "reading private material under ~/.ssh.",
        "policy",
        "ssh_private",
        "liby/dotfiles@b61320361b40cc8c94d755d12b4ccbd085cbca9c:dot_claude/hooks/executable_pre-bash-guard-secrets.sh:29",
    ),
    (
        "Grep would search private ~/.ssh material.",
        "policy",
        "grep_ssh_private",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:12",
    ),
    (
        "Grep would search private material in the named .ssh directory or its filesystem alias.",
        "policy",
        "grep_ssh_private",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/policy.rs:27",
    ),
    (
        "Grep requires a verifiable search scope outside private ~/.ssh material.",
        "policy",
        "grep_ssh_private",
        "liby/dotfiles@e0bc28ae5873e672eb4123e5588ceac5276717bc:dot_claude/hooks/executable_pre-tool-guard.py:157",
    ),
    (
        "The agent guard could not complete its symlink check.",
        "error",
        "unknown",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:13",
    ),
    (
        "rg -r means --replace.",
        "policy",
        "rg_replace",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:15",
    ),
    (
        "rg is not grep: a clustered -r flag invokes --replace, which silently rewrites every match in the output while exiting 0.",
        "policy",
        "rg_replace",
        "liby/dotfiles@8db3bad01bdd7a1edac9b8101efbed6510790bce:dot_claude/hooks/executable_pre-bash-policy.sh:51",
    ),
    (
        "rg has no --include flag.",
        "policy",
        "rg_include",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:16",
    ),
    (
        "rg regex is not grep BRE: a\\|b matches a literal pipe.",
        "policy",
        "rg_bre",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:17",
    ),
    (
        "rg regex is not grep BRE: \\| is an escaped literal pipe, so a\\|b matches the literal text a|b and silently finds nothing.",
        "policy",
        "rg_bre",
        "liby/dotfiles@c75e67980ce61fe2efdf18fe777edac879255e9c:dot_claude/hooks/executable_pre-bash-policy.sh:77",
    ),
    (
        "rg regex is not grep BRE: a\\|b matches literal a|b.",
        "policy",
        "rg_bre",
        "liby/dotfiles@e0bc28ae5873e672eb4123e5588ceac5276717bc:dot_claude/hooks/executable_pre-tool-guard.py:26",
    ),
    (
        "find is harder to scope for this repository's searches.",
        "policy",
        "find",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:14",
    ),
    (
        "Use fd instead of find.",
        "policy",
        "find",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-policy.sh:12",
    ),
    (
        "An explicit path or wrapper bypasses the provider-aware Claude launcher.",
        "policy",
        "claude_launcher",
        "Entwining/agent-guard@8c14bc20cf5245bd00078aa2b8b81de631393d3d:src/reasons.ts:18",
    ),
    (
        "Run Claude as `envchain claude-gateway claude ...`.",
        "policy",
        "claude_launcher",
        "liby/dotfiles@9f5c2a59d298039d7628a6285cf0e15115c98e97:dot_codex/managed-hooks/executable_guard-bash:79",
    ),
    (
        "Run Claude as `claude ...`; the provider-aware launcher selects the persisted mode.",
        "policy",
        "claude_launcher",
        "liby/dotfiles@2df53d4a6affcf10c0bbc4597dabdeceb08be041:dot_codex/managed-hooks/executable_guard-bash:48",
    ),
    (
        "Do not run dev/build/start/serve commands.",
        "policy",
        "dev_server",
        "liby/dotfiles@ec3933b6ba3466bdffca26bb6fe1d53914a53292:dot_claude/hooks/executable_pre-bash-policy.sh:17",
    ),
    (
        "Do not run dev/start/serve commands.",
        "policy",
        "dev_server",
        "liby/dotfiles@ccc3b3049ec88d152d502ef7ed9dc3665db88d8b:dot_claude/hooks/executable_pre-bash-policy.sh:17",
    ),
    (
        "Do not run dev/start/serve commands, even when explicitly asked; do not retry.",
        "policy",
        "dev_server",
        "liby/dotfiles@8a87467c8f823545b1175f93b9c6962aabf399bb:dot_claude/hooks/executable_pre-bash-policy.sh:17",
    ),
    (
        "Shell nesting exceeds the supported depth of 64.",
        "coverage",
        "nesting_limit",
        "Entwining/agent-guard@00fe9158737f92247ce3e54997ae4b7fdf066660:src/policy.rs:56",
    ),
    (
        "The agent guard cannot inspect this unsupported or unresolved operation.",
        "coverage",
        "unknown",
        "Entwining/agent-guard@00fe9158737f92247ce3e54997ae4b7fdf066660:src/policy.rs:71",
    ),
    (
        "The agent guard cannot verify the execution owner for this operation.",
        "coverage",
        "execution_owner_unavailable",
        "Entwining/agent-guard@00fe9158737f92247ce3e54997ae4b7fdf066660:src/policy.rs:68",
    ),
    (
        "The agent guard could not complete this check before its deadline, so the call is blocked.",
        "error",
        "deadline",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/lib.rs:210",
    ),
    (
        "The agent guard could not complete this check within its resource limit, so the call is blocked.",
        "error",
        "resource_limit",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/lib.rs:213",
    ),
    (
        "The agent guard could not complete this check, so the call is blocked.",
        "error",
        "unknown",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/lib.rs:224",
    ),
    (
        "The event is not valid UTF-8.",
        "coverage",
        "invalid_encoding",
        "Entwining/agent-guard@00fe9158737f92247ce3e54997ae4b7fdf066660:src/policy.rs:62",
    ),
    (
        "The event requires an absolute cwd.",
        "coverage",
        "absolute_cwd_required",
        "Entwining/agent-guard@00fe9158737f92247ce3e54997ae4b7fdf066660:src/policy.rs:59",
    ),
    (
        "The guard cannot inspect an inode-addressed /.vol path.",
        "coverage",
        "inode_alias",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/policy.rs:56",
    ),
    (
        "The guard cannot resolve this path through bounded or cyclic aliases.",
        "coverage",
        "identity_bound",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/policy.rs:62",
    ),
    (
        "This changes a protected credential, environment or SSH resource.",
        "policy",
        "resource_change",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/policy.rs:33",
    ),
    (
        "This relocates protected credential, environment or SSH content to an unprotected name.",
        "policy",
        "resource_change",
        "Entwining/agent-guard@98ddc80e6ca761ecb8f242c033f3a67a7a9998d9:src/policy/messages.rs:24",
    ),
    (
        "This command exceeds the guard's inspection budget.",
        "coverage",
        "inspection_budget",
        "Entwining/agent-guard@9a5334c00b42959ac5b37a05c62b6fda6942c452:src/policy.rs:59",
    ),
    (
        "This event exceeds the input byte limit.",
        "coverage",
        "input_byte_limit",
        "Entwining/agent-guard@00fe9158737f92247ce3e54997ae4b7fdf066660:src/policy.rs:53",
    ),
];

/// A reason marker a guard puts at the start of its refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub class: &'static str,
    pub producer: String,
    pub reason: String,
}

/// The marker at the start of `slot`, if one is there.
pub fn parse_marker(slot: &str) -> Option<Marker> {
    let c = MARKER.captures(slot)?;
    Some(Marker {
        class: match &c[1] {
            "policy" => "policy",
            "coverage" => "coverage",
            _ => "error",
        },
        producer: c[2].into(),
        reason: c[3].into(),
    })
}

/// Classifies a recognized denial text by the frozen sentence table:
/// (class, reason ID), or ("unknown", "unknown") when no sentence matches.
/// Shared sentences keep their class with the ID `unknown`.
pub fn reason_id(s: &str) -> (&'static str, &'static str) {
    GUARD_REASONS
        .iter()
        .find(|(sentence, _, _, _)| s.contains(sentence))
        .map_or(("unknown", "unknown"), |(_, class, id, _)| (class, id))
}

pub(crate) fn starts_with_guard_reason(line: &str) -> bool {
    let reason = line.strip_prefix("Blocked: ").unwrap_or(line);
    GUARD_REASONS
        .iter()
        .any(|(sentence, _, _, _)| reason.starts_with(sentence))
}

/// A Codex hook denial: the marker at the start of the hook's reason, which
/// Codex renders as `Command blocked by PreToolUse hook: <reason>. Command:
/// <command>`, or the frozen sentence table.
fn codex_hook_denial(source: &'static str, reason: &str) -> Denial {
    reason
        .strip_prefix("Command blocked by PreToolUse hook: ")
        .and_then(|slot| parse_marker(slot.split_once(". Command: ").map_or(slot, |(r, _)| r)))
        .map_or_else(
            || {
                let (class, id) = reason_id(reason);
                Denial::legacy(source, class, id)
            },
            |m| Denial::from_marker(source, m),
        )
}

/// The marker in a failed result's first non-empty text block: after Claude
/// Code's `PreToolUse:<Tool> hook error: ` wrapper on its first line, past an
/// optional `[<hook command>]: ` segment, on the `hook` channel; otherwise at
/// the block's start, on the `marker` channel.
fn leading_marker(text: &str) -> Option<(&'static str, Marker)> {
    let first = text.lines().next()?;
    if !(first.starts_with("PreToolUse:") || first.starts_with("Error: PreToolUse:")) {
        return parse_marker(text).map(|m| ("marker", m));
    }
    let slot = text.split_once("hook error: ")?.1;
    // A command segment ends in `]: `; a marker ends in `] ` or the end of
    // the text.
    let slot = slot
        .strip_prefix('[')
        .and_then(|s| s.split_once("]: "))
        .map_or(slot, |(_, reason)| reason);
    parse_marker(slot).map(|m| ("hook", m))
}

fn flag_blocks(v: &Value, wording: &Wording, stated: &mut Stated, leading: &mut bool) {
    match v {
        Value::String(s) => {
            flag_denials(s, wording, stated, *leading);
            if !s.trim().is_empty() {
                *leading = false;
            }
        }
        Value::Array(a) => {
            for v in a {
                flag_blocks(v, wording, stated, leading);
            }
        }
        Value::Object(m) => {
            if let Some(v) = m.get("text").or_else(|| m.get("content")) {
                flag_blocks(v, wording, stated, leading);
            }
        }
        _ => {}
    }
}

/// The denial a script error carries from a hook.
fn script_denials(s: &str, stated: &mut Stated) {
    let Some(payload) = s.trim_start().strip_prefix("Script error:") else {
        return;
    };
    if payload
        .trim_start()
        .starts_with("Command blocked by PreToolUse hook:")
    {
        let denial = codex_hook_denial("hook", payload.trim_start());
        if !stated.denials.contains(&denial) {
            stated.denials.push(denial);
        }
    }
}

fn flag_denials(s: &str, wording: &Wording, stated: &mut Stated, leading: bool) {
    // Native success and hook-check errors: tests/fixtures/hook-check.jsonl.
    if stated.ok == Some(true) {
        return;
    }
    // A marker replaces the frozen sentences for its block. Rules:
    // docs/formats.md `reason_marker`, `marker_denial`, `pi_blocked_default`.
    if leading && stated.ok == Some(false) {
        if let Some((source, marker)) = leading_marker(s.trim_start()) {
            stated.denials.push(Denial::from_marker(source, marker));
            return;
        } else if Some(s.trim()) == wording.blocked {
            stated.denials.push(Denial::channel("hook"));
        }
    }
    for line in s.lines() {
        let line = line.trim();
        let source = if line.starts_with("Script error: Command blocked by PreToolUse hook:")
            || (line.starts_with("PreToolUse:") || line.starts_with("Error: PreToolUse:"))
                && (line.contains("DENIED:")
                    || stated.ok == Some(false) && line.contains("hook error:"))
        {
            Some("hook")
        } else if stated.ok == Some(false)
            && (line.starts_with("DENIED:") || line.starts_with("Blocked by agent-guard:"))
        {
            Some("guard")
        } else if stated.ok == Some(false) && s.trim_start().starts_with(line) {
            (wording.line)(line, leading)
        } else {
            None
        };
        if let Some(source) = source {
            let (class, id) = reason_id(line);
            let denial = Denial::legacy(source, class, id);
            if !stated.denials.contains(&denial) {
                stated.denials.push(denial);
            }
        }
    }
}
