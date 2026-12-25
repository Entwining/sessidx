# Sessidx

Sessidx gives your coding agents a searchable history of your past sessions. Ask Codex about something you settled in Claude Code last month, and it can find the conversation.

> **You:** Why did we drop Redis?
>
> **Codex:** Redis kept timing out under load and added an unnecessary failure point for a single-host deployment. Claude Code switched the session cache to SQLite with WAL in the `webapp` project.

Codex gave this answer from sample sessions. Sessidx reads the history of Claude Code, Codex, Pi, Antigravity CLI, GitHub Copilot CLI, and OpenCode 2. It runs on your Mac and never goes online.

## Install

On a Mac with Apple Silicon, run:

```sh
brew install entwining/tap/sessidx
sessidx index
sessidx skill install
```

Or paste this into your coding agent:

```text
Install Sessidx on this Mac by following
https://github.com/Entwining/sessidx/blob/main/docs/install.md
```

The first index takes a few minutes. After that, each search looks for new sessions first, so there is nothing to keep running. Open a new session in Claude Code, Codex, or Pi, and ask about something you did last week.

`sessidx skill install` only links the [skill](skills/sessidx/SKILL.md) that teaches your agent to use Sessidx. It changes no settings. `brew upgrade sessidx` updates the program and the skill together, and you can [uninstall](docs/install.md#uninstall) both at any time.

## Find the conversation

Your agent could grep the logs, but then it has to read what grep finds. In December 2026, on our M4 Mac mini with 14 GB of logs, the word `redis` was in 1,906 files, and grep misses the ones Codex has compressed.

Sessidx searched the same Mac in under half a second, using a 3.1 GB index. The best matches come first. Each shows how the session began and up to three excerpts with their line numbers, so your agent can open the conversation there and read how the decision was made.

<details>
<summary>What your agent sees</summary>
<br>

```console
$ sessidx search 'Redis SQLite'
sessidx search: 1 session · complete

1/1 claude · main · 2026-09-14 09:00Z to 09:00Z · /Users/alex/webapp · 2 messages
  about: The cache layer keeps timing out under load. Should we keep Redis?
  session a1b2c3d4-0000-4000-8000-000000000001
  a1b2c3d4-0000-4000-8000-000000000001:6 · result of Bash · 09:00Z
    [main 9f3e2a1] Replace Redis session cache with SQLite
  a1b2c3d4-0000-4000-8000-000000000001:5 · call of Bash · 09:00Z
    {"command":"git commit -m 'Replace Redis session cache with SQLite'"}
  a1b2c3d4-0000-4000-8000-000000000001:2 · assistant · 09:00Z
    Decision: switch the session cache from Redis to SQLite with WAL, because the deployment is single-host and Redis adds an extra failure point.

sessidx search: 1 session · complete
```

</details>

Claude Code and Codex also save memories about you and your projects. Your agent can search those too, then open the original conversation to see what you actually said.

## Count what your agents do

Which agent has the most failed tool calls? Which model uses the most tokens? Sessidx counts these by agent, model, and week, along with shell commands and denied calls. If a log doesn't show whether a call worked, it counts as unknown, not as a success.

For other questions, your agent can query the index in [SQL](docs/cli.md#sql).

<details>
<summary>Which agent had a failed call, and what was it?</summary>
<br>

```console
$ sessidx count failures --by agent
{"complete":true,"rows":3,"sessidx":"begin","stale":false}
{"agent":"claude","calls":2,"failed":0,"metric":"failures","outcome_unknown":0,"succeeded":2}
{"agent":"codex","calls":3,"failed":1,"metric":"failures","outcome_unknown":0,"succeeded":2}
{"agent":"pi","calls":1,"failed":0,"metric":"failures","outcome_unknown":0,"succeeded":1}
{"complete":true,"rows":3,"sessidx":"end","stale":false}
```

```console
$ sessidx sql "SELECT agent, text FROM events WHERE kind = 'tool_call' AND ok = 0 AND canonical = 1"
{"complete":true,"rows":1,"sessidx":"begin","stale":false}
{"agent":"codex","text":"{\"cmd\":\"./scripts/upload.sh dist\"}"}
{"complete":true,"rows":1,"sessidx":"end","stale":false}
```

</details>

## Keep old sessions

By default, Claude Code deletes sessions after 30 days, and then Sessidx can't find them either. To [keep them](docs/install.md#keep-history-searchable), set that limit well above 90 days and run `sessidx archive pack` now and then. It makes compressed copies of sessions you haven't touched for 90 days, and those stay searchable after the originals are gone. On another Mac, 12.4 GB of old logs became a 1.6 GB archive.

The archive covers Claude Code, Codex, Pi, and GitHub Copilot CLI. Sessions from Antigravity CLI and OpenCode 2 stay searchable for as long as the agent keeps them.

## How it stays accurate

Every answer says whether it is complete. If a search runs out of time, it says so instead of reporting that nothing was found.

Resuming a session can copy its old messages into a new file, and agents insert their own reminders as if you had typed them. Sessidx recognizes copies by their message ID and counts them once. It also leaves the reminders it recognizes out of search results. Each [rule](docs/formats.md) like this has a test, and the design [decisions](docs/decisions.md) record what we measured and what we rejected.

## Privacy and limits

Passwords and keys are redacted in the index and in results, but Sessidx can [miss some](docs/design.md#privacy-and-limits). Archives keep the original text. Keep the index and the archives as private as the logs. What your agent finds becomes part of its conversation, like any file it reads.

Search matches words, not meaning, and reads only the start of long command output. `sessidx grep` reads all of it. Each Mac has its own history.

## Contributing

Is your agent missing? Open an issue and tell us which one you use. To change the code, start with [AGENTS.md](AGENTS.md).

Sessidx is [MIT licensed](LICENSE).
