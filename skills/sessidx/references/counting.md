# Counts

`sessidx count commands|failures|denials|usage|compactions` counts what agents did. Each row names its population, the parts inside it, and what stands outside it: report the population and its unknown part with every rate.

```sh
sessidx count failures --since 2026-12-01 --by agent,week
sessidx count failures --program rg --by          # --by with no value: one total row
```

`--by` takes a comma-separated part of `agent,model,role,week,session_kind`. `--program NAME` selects the shell calls that name the program. The filters are those of `search`. `usage` and `compactions` take neither `role` nor `--program`. For another grouping or a join, read [sql.md](sql.md).

The rows are JSON objects between two status lines. `complete` and `stale` say whether every log was read, and `not_recorded` names the agents for which a zero means not recorded. The readers of `agy`, `copilot` and `opencode` were checked against fewer real logs than the others, so say so when a conclusion rests on one. When a count looks implausible, `sessidx doctor` gives the parse errors and the unknown part of each population.

## What each metric counts

- `commands`: `sites` are commands in shell calls whose syntax parsed, not executions; `sites_without_program` of them name no literal program. `unparsed_calls` stand outside `sites`. With `--program`, `matching_sites` are the ones that name it.
- `failures`: `calls` = `failed` + `succeeded` + `outcome_unknown`, so `failed / calls` is a lower bound.
  - A recorded nonzero exit code makes the whole call failed, also where the agent reports success; otherwise it is the agent's own verdict. A program's status for no match, such as `grep`'s 1, counts as failed, and a denied call counts here and under `denials`. Read the results with `sessidx show` when it matters which command failed.
  - A Claude Code result without an error flag succeeded, because Claude Code flags every failed one. A Codex `exec` script that completed without stating an exit code is `outcome_unknown`, and many are, so compare the two agents only with that part beside them.
- `denials`: `results`, of which `denied` say so, of which `denied_reason_unknown` have no known reason.
- With `--program`, `calls` or `results` hold only those that name it; `calls_with_unresolved_program` or `results_with_unresolved_program` count others whose program is unknown and might be it.
- `usage`: `requests`, each under its own model, and `passes`, each under the model that ran it, so an advisor's model can show tokens and no requests. The prompt is `uncached_input_tokens` + `cache_read_tokens` + `cache_write_tokens`; `reasoning_tokens` is a part of `output_tokens`. A field with a `*_recorded` count sums only those passes: compare it with that count, not with `passes`.
  - Missing are the requests that write a compaction's summary in Claude Code, Pi and OpenCode, and the replies of `agy` in September 2026 and of most `copilot` versions before 1.0.98, which state no usage.
  - Codex threads from builds without a record per request also count totals they copied from their parent, so a fork's requests can repeat it.
- `compactions`: `auto` + `manual` + `trigger_unknown`. `tokens_before` and `tokens_after` sum only the compactions counted in their `*_recorded` fields.

## Commands a person typed

`typed_commands`, read with `sessidx sql`, holds what the person's shell hook captured at the prompt. It is not agent behavior and is in no `count`. Each row has the UTC `day`, `command`, `subcommand`, `exit_code` and `dir`, and no arguments:

```sh
sessidx sql "SELECT command, subcommand, count(*) AS typed, count(*) FILTER (WHERE exit_code <> 0) AS nonzero, count(*) FILTER (WHERE exit_code IS NULL) AS status_unknown FROM typed_commands WHERE day >= date('now', '-29 days') GROUP BY 1, 2 ORDER BY typed DESC LIMIT 20"
```

- A row is a command typed, not one that ran: one on a branch that was never taken counts too.
- `command` is the word after wrappers such as `sudo`, or the wrapper when an option follows it. It is `?` when it names no alias, function, builtin or program, such as a typo or a password typed at the prompt.
- An alias stands under its own name, so count it apart from the command it stands for. Its `subcommand` is the one that its definition names, as `checkout` for `gco='git checkout'`, otherwise the word typed after it.
- `subcommand` is captured only for the commands that the hook lists. NULL means none was captured, not that none was typed.
- `exit_code` is NULL for every command of a line with a pipe, a list, a group or `!`. Report the zero, nonzero and unknown parts, and a nonzero status as the program's own answer, not as a failure.
- The hook misses a line that starts with a space, a wrapper alone such as `env FOO=bar`, and the last line before a shell exits. Report no captured use, not no use.
