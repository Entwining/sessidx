---
name: sessidx
description: Look up and count past local Claude Code, Codex, Pi, Antigravity CLI, GitHub Copilot CLI, and OpenCode 2 sessions through the `sessidx` CLI index, and search what Claude Code and Codex keep in their memory files now. Use when you need to find an earlier session or conversation, the discussion behind a commit, decision, or file change, a standing preference, constraint, or decision any agent may have recorded, a past error or failure, a `codex://threads/...` link or session ID, or to count agent behavior such as shell commands, tool failures, denials, token usage, or context compactions by agent, model, role, or week, or which commands, aliases, and subcommands the user runs in their own shell and how often each exits nonzero. Not for the current conversation's own context or a log file whose path is already known and only needs reading.
license: MIT
allowed-tools: Bash(sessidx:*) Bash(jq:*) Read
---

`sessidx` finds and opens past sessions of Claude Code, Codex, Pi, Antigravity CLI (`agy`), GitHub Copilot CLI and OpenCode 2 on this machine, from an index of their logs. The text it prints is redacted; never rebuild a credential from it. It covers this machine only: when the history may be on another machine you can reach, run the same command there, and otherwise say that machine was not searched. If `sessidx -V` shows a version older than 0.0.28, ask for an upgrade. Before 0.0.32, `search` matches and ranks each transcript separately.

Read the output as printed, without `jq`, `head` or `grep`: a page is at most 24 KiB, and its first and last line say whether it is the whole answer and how to get the rest.

## Find

```sh
sessidx search 'invoice timeout'
sessidx search 'deploy (timeout OR "timed out" OR 超时)' --cwd ~/Code/acme --since 2026-12-01
sessidx search --cwd ~/Code/acme               # no terms: the newest sessions there
```

Search with the most distinctive words of the request: identifiers, error text, file names. A session must hold every term, even if they occur in different messages or transcripts. Quote a phrase to keep it in order in one message. Group synonyms or translations with `OR`. Write `A (B OR C)` for a shared term because `A B OR C` means `(A B) OR C`. Three groups of four choices reach the limit of 64 combinations. Chinese matches as written, so put spaces between words. Add a filter only when the request states it: `--cwd DIR`, `--since` and `--until` (a UTC date or time), `--agent`, `--role user` for what the user said (in a subagent's session, what its parent asked), `--session-kind main|subagent`.

Each session gets one rank. The times, directory, message count and opening request (`about`) belong to the transcript of the first excerpt, or the newest matching transcript in a listing. Each excerpt has its own `SESSION:LINE`. From the fifth result on, only the best one appears, in short. `ends:` under one is how that message of the user ends: when the excerpt lies in something they pasted, their own words are there. `other transcript:` points to a record in another part that may hold just one term.

When nothing fits, change the words before you conclude: fewer terms, a synonym, the other language, an identifier instead of prose. `search` reads messages, tool inputs and the first 2 KiB of each tool output, and not the text an agent's program injected. For an exact string or regular expression anywhere in the logs, run `sessidx grep 'REGEX'`; `(?i)` ignores case. It reads the logs for up to five seconds a page, so add `--session`, `--cwd`, `--since` or `--agent` where you can, to let it finish.

Before you rely on a standing preference, constraint or earlier decision, or report that none exists, run `sessidx memory 'review preference'`: it reads what Claude Code and Codex keep in their memory files now. A memory is an agent's note, not what the user said. Find the session and read it, because a later statement by the user overrides it.

## Read

```sh
sessidx show SESSION                 # the conversation, tool calls counted; long messages cut when room is short
sessidx show SESSION --from 412      # from that line on; --role user for the user's side
sessidx show SESSION:410-431         # everything between two lines, tool calls and results included
sessidx show SESSION:412 SESSION:498 # these records whole
```

Pass a session ID whole. Its first characters open nothing, and when only one ID begins so, the error names it. A path opens one transcript. Keep the path in `PATH:LINE` because line numbers restart.

An excerpt is not the message, nor is a text whose heading says how much of it is shown: open its reference before you quote it or rest an answer on it. A text in `show` without such a heading is whole. Where `show` says that a session is archived, the file at its path is gone and no other tool opens it; `show` and `grep` read it like any other. To trace a decision, read the request, the reasons, later objections and the outcome, then search again with the words that came up, and tell a proposal from what happened.

Your own conversation is indexed too. Leave it out only by a session ID you know is yours.

## When a result is not the whole answer

The first and last line say `complete`, `more:` with the way to the rest, or `INCOMPLETE:` with the cause and what to do. Nothing found under `INCOMPLETE` does not show that nothing exists. Report absence only for what a complete result covered, and name it: the words, the filters, this machine. When a line says to run `sessidx index`, run it once with a timeout of ten minutes, then repeat the command.

For `archive pack`, point each custom agent `--root` at a directory. Use the directory containing projects for Claude Code and the one containing sessions for Copilot CLI. Report success only if the final `end` record has `complete: true` and an empty `left`. When making a backup, include every pack in the archive directory even if the command printed nothing.

## Report

In plain text, give the agent and the printed `SESSION:LINE` for only the records needed to verify the answer. Say when the answer rests on an incomplete result.

## Analyze or count

For a question these commands cannot express, such as a join or a grouping across sessions, read [references/sql.md](references/sql.md) before the first `sessidx sql`. To count shell commands, tool failures, denials, token usage or compactions, or the commands a person typed in a shell, read [references/counting.md](references/counting.md) first; ranked search results are not a count.
