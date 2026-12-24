# Counts

`sessidx count commands|failures|denials|usage|compactions` counts what agents did. Each row names its population, the parts inside it, and what stands outside it: report the population and its unknown part with every rate.

```sh
sessidx count failures --since 2026-12-01 --by agent,week
sessidx count failures --program rg --by          # --by with no value: one total row
```

`--by` takes a comma-separated part of `agent,model,role,week,session_kind`. `--program NAME` selects shell calls by the program they name. The filters are those of `search`. `usage` and `compactions` have no role and no program and refuse them. The output is that of `sql`: one JSON object per row between a `begin` and an `end` line, whose `complete` and `stale` say whether every log was read, and whose `not_recorded` names agents for which a zero means not recorded. The counts for `agy`, `copilot` and `opencode` were checked only on sessions made for a test, so say so when a conclusion rests on one.

## What each metric counts

- `commands`: `sites` are commands in shell calls whose syntax parsed, not executions; `sites_without_program` of them name no literal program. `unparsed_calls` stand outside `sites`. With `--program`, `matching_sites` are the ones that name it.
- `failures`: `calls` = `failed` + `succeeded` + `outcome_unknown`, so `failed / calls` is a lower bound. A recorded nonzero exit code makes the whole call failed, also where the agent reports success; otherwise it is the agent's own verdict. A program's status for no match, such as `grep`'s 1, counts as failed, and a denied call counts here and under `denials`. A Claude Code result without an error flag succeeded, because Claude Code flags every failed one. A Codex `exec` wrapper that completed does not show that the commands inside it succeeded. Read the results with `sessidx show` when it matters which command failed.
- `denials`: `results`, of which `denied` say so, of which `denied_reason_unknown` have no known reason. `source = 'user_rejected'` in the `denials` relation means that the call stopped at a permission prompt, also where nobody could answer it: never report it as a person's refusal.
- With `--program`, `calls` or `results` hold only those that name it; `calls_with_unresolved_program` or `results_with_unresolved_program` count others whose program is unknown and might be it.
- `usage`: `requests`, each under its own model, and `passes`, each under the model that ran it, so an advisor's model can show tokens and no requests. The prompt is `uncached_input_tokens` + `cache_read_tokens` + `cache_write_tokens`; `reasoning_tokens` is a part of `output_tokens`. A field with a `*_recorded` count sums only those passes: compare it with that count, not with `passes`.
- `compactions`: `auto` + `manual` + `trigger_unknown`. `tokens_before` and `tokens_after` sum only the compactions counted in their `*_recorded` fields.

Missing from `usage`: the requests that write a compaction's summary in Claude Code and Pi, and the replies of `agy` in September 2026 and of most `copilot` versions before 1.0.98, which state no usage. Codex threads from builds without a record per request also count totals they copied from their parent, so a fork's requests can repeat it.

`sessidx doctor` reports parse errors and the unknown part of each population when a count looks implausible. For another grouping or a join, read [sql.md](sql.md).

## Commands a person typed

`typed_commands`, read with `sessidx sql`, holds what the person's shell hook captured at the prompt. It is not agent behavior and is in no `count`. Each row has the UTC `day`, `command`, `subcommand`, `exit_code` and `dir`, and no arguments:

```sh
sessidx sql "SELECT command, subcommand, count(*) AS typed, count(*) FILTER (WHERE exit_code <> 0) AS nonzero, count(*) FILTER (WHERE exit_code IS NULL) AS status_unknown FROM typed_commands WHERE day >= date('now', '-29 days') GROUP BY 1, 2 ORDER BY typed DESC LIMIT 20"
```

- A row is a command typed, not one that ran: one on a branch that was never taken counts too.
- `command` is the word after wrappers such as `sudo`. It is `?` when it names no alias, function, builtin or program, such as a typo or a password typed at the prompt. A wrapper followed by its own option is recorded itself.
- An alias stands under its own name, so count it apart from the command it stands for. Its `subcommand` is the one that its definition names, as `checkout` for `gco='git checkout'`, otherwise the word typed after it.
- `subcommand` is captured only for the commands that the hook lists. NULL means none was captured, not that none was typed.
- `exit_code` is NULL for every command of a line with a pipe, a list, a group or `!`. Report the zero, nonzero and unknown parts, and a nonzero status as the program's own answer, not as a failure.
- The hook captures nothing from a line that starts with a space, from a wrapper alone such as `env FOO=bar`, or from the last line before a shell exits. Report no captured use, not no use. A `missing` source `shell` means that there is no log at that path.
