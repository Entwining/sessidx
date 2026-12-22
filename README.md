# Sessidx

Search, query, and count your Claude Code, Codex, Pi, Antigravity CLI, GitHub Copilot CLI, and OpenCode 2 history in one local SQLite index. Use it from your shell or let your agent look up earlier work.

## Find the discussion behind a commit

`search` ranks sessions and returns their best hits. Each data line below is one session, so you can compare the line count with `returned`. A test reproduces the examples here from a [synthetic history](tests/fixtures/readme).

```console
$ sessidx search 'Redis SQLite' | jq -c 'if .type == "session" then {type, hits: [.hits[] | {role, text}]} elif .complete then {type, complete, stale, returned, matched_sessions} else . end'
{"type":"begin","complete":true,"stale":false,"returned":1,"matched_sessions":1}
{"type":"session","hits":[{"role":"tool","text":"[main 9f3e2a1] Replace Redis session cache with SQLite"},{"role":"assistant","text":"{\"command\":\"git commit -m 'Replace Redis session cache with SQLite'\"}"},{"role":"assistant","text":"Decision: switch the session cache from Redis to SQLite with WAL, because the deployment is single-host and Redis adds an extra failure point."}]}
{"type":"end","complete":true,"stale":false,"returned":1,"matched_sessions":1}
```

`sessidx show REF` opens the records around a hit's `path:line`. For exhaustive matching, [`grep` scans original records within a scope you choose](docs/cli.md#grep-and-show).

## Ask anything else in SQL

`sql` runs one read-only query over the index's [relations](docs/cli.md#sql): sessions, events, tool-call outcomes, shell commands, denials, model requests, compactions, and the commands you typed. It is the command agents use most.

```console
$ sessidx sql "SELECT s.agent, s.cwd, e.text FROM events e JOIN sessions s ON s.transcript_id = e.transcript_id WHERE e.kind = 'message' AND e.role = 'user' AND e.text <> '' ORDER BY e.ts LIMIT 5" | jq -c 'if .type == "row" then .data elif .complete then {type, complete, stale, returned: .searched.returned} else . end'
{"agent":"claude","cwd":"/Users/alex/webapp","text":"The cache layer keeps timing out under load. Should we keep Redis?"}
{"agent":"pi","cwd":"/Users/alex/ops","text":"上线后错误率升高，我们决定执行部署回滚，回到上一个稳定版本。"}
{"type":"end","complete":true,"stale":false,"returned":2}
```

A query stops after two seconds or 10,000 rows instead of returning part of an answer.

## Count what your agents did

Count shell command sites, tool failures, denials, token usage, and compactions. Group results by agent, model, role, week, or session kind.

```console
$ sessidx count failures --by agent | jq -c 'if .type == "count" then {agent, calls, failed, succeeded, outcome_unknown} elif .complete then {type, complete, stale, returned: .searched.returned} else . end'
{"agent":"claude","calls":2,"failed":0,"succeeded":2,"outcome_unknown":0}
{"agent":"codex","calls":3,"failed":1,"succeeded":2,"outcome_unknown":0}
{"agent":"pi","calls":1,"failed":0,"succeeded":1,"outcome_unknown":0}
{"type":"end","complete":true,"stale":false,"returned":3}
```

Unknown outcomes stay separate from successes. The [count definitions](docs/cli.md#count) name each population and what lies outside it.

## Let your agent search its history

The [`sessidx` skill](skills/sessidx/SKILL.md) teaches agents when to look up past work and how to read the results. Homebrew ships it with the binary; [plugin and package installs](docs/install.md#agent-skills) are also available.

## Get started

Sessidx supports only Apple Silicon macOS.

```sh
brew install entwining/tap/sessidx
sessidx index
```

If you have an older skill copy, [remove it first](docs/install.md#agent-skills). Install the bundled skill for Claude Code, Codex, and Pi:

```sh
sessidx skill install
```

Start a new agent session to load the skill. The [installation guide](docs/install.md) covers source builds, upgrades, and keeping old sessions searchable.

Queries refresh the index within a two-second budget. Nothing runs in the background. Results are JSON Lines for `jq`; check the final [`end.complete` field](docs/cli.md#output-and-exit-codes) before treating an empty result as absence.

## What it covers

Sessidx reads sessions on the machine it runs on, and the commands you type in a shell when a shell hook writes them to a [log of words without arguments](docs/cli.md#typed-commands). Work done on another machine is in that machine's index, so an empty result here does not show that something never happened there. It matches words and phrases, not meaning. `sessidx memory 'TERMS'` searches the memory files Claude Code and Codex keep now, read on request rather than indexed, so you can check what an agent remembers against what was said.

## Your logs stay local

Sessidx makes no network connections and never writes to its sources. It reads OpenCode 2 through a private APFS clone of `~/.local/share/opencode/opencode.db` on the same volume as the index. Start OpenCode 2 once to copy sessions from OpenCode 1.

Redaction is heuristic. Keep the database as private as the logs themselves; the [privacy limits](docs/design.md#privacy-and-limits) describe what it stores and what redaction can miss.

## Contributing

[Normalization rules](docs/formats.md) pair supported log variants with synthetic fixtures and regression tests. [AGENTS.md](AGENTS.md) defines how a change is judged, the roadmap, and the required development checks, and [docs/decisions.md](docs/decisions.md) records the choices made with their evidence.

Sessidx is [MIT licensed](LICENSE).
