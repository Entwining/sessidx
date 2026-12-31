# Command-line contract

For someone who parses what Sessidx prints, or changes it: the records, fields, values, and exit codes that callers rely on, and what each status means. `sessidx COMMAND --help` explains the options, and `sessidx skill show` how an agent looks something up.

- Common to all commands: [output and exit codes](#output-and-exit-codes), [sources and database](#sources-and-database), [refresh](#refresh), [sessions and references](#sessions)
- Commands: [`search`](#search), [`show`](#show), [`grep`](#grep), [`count`](#count), [`sql`](#sql), [`memory`](#memory), [`doctor`](#doctor), [`archive`](#archive), [`skill`](#skill)

## Output and exit codes

`search`, `show`, `grep`, and `memory` print text for a model or a person to read as it is, and JSON Lines with `--json`. `sql`, `count`, `index`, `doctor`, `archive`, and `skill install` always print JSON Lines. Nothing else decides the form: not a terminal, an environment variable, or a file. Help, version text, and `skill show` are plain text.

Every answer says which of these it is; it can be the last two at once:

- *complete*: this is everything the question covers.
- *more*: there is more, and this is the way to it. A ranked search that shows 20 of 213 sessions is an ordinary answer of this kind.
- *incomplete*: the answer may lack something, because of a stale refresh, a deadline, a source that is missing or unreadable, or a record that could not be read. The cause comes with what to do.

| Exit code | Meaning |
| --- | --- |
| 0 | Data, or maintenance that succeeded, such as an `archive pack` with nothing to add. Also when the reader closed stdout early, as `head` does |
| 1 | No data. Whether that shows absence is in the status, not in the code |
| 2 | An error with recovery instructions, or `sessidx` without arguments, which prints the help. Also an `index` that leaves the index stale (normal records and no `error`), `archive pack` with a nonempty `left`, or `archive verify` that found damage |

Nothing stands only on stderr.

### Text

The first and the last line of a page are the same status line:

```text
sessidx search: 3 sessions · complete
sessidx show: 41 of 96 messages, lines 1 to 388 of 1,204 · more: sessidx show SESSION --from 391
sessidx search: 0 sessions · INCOMPLETE: CAUSE; WHAT TO DO
sessidx grep: 0 matching records in 214,008 read · INCOMPLETE: CAUSE; WHAT TO DO · more: sessidx grep 'REGEX' --cursor '...'
sessidx show: ERROR: CAUSE; WHAT TO DO
```

What follows `more:`, always last, is the whole command that shows the rest, with every option of the call, to be run as it is in bash or zsh. For a search whose page is full it says instead what to change. An error is a single line.

Every line of stored text is indented, and none stands on a status line, so a log that quotes Sessidx cannot pass for a status. Control characters other than newline and tab are left out of stored text. Times are UTC. A record is named by its [reference](#sessions), `SESSION:LINE`.

A page is at most 24 KiB, status lines included. Only a `search` session or a `grep` match whose own fields pass a page, such as a `cwd` of kilobytes, is shown whole beyond it, and `--root` paths that add up to kilobytes can carry the status lines past it.

### JSON Lines

With `--json`, a page is a `begin` record, one record for each item, and an `end` record. The 24 KiB then cover the item records alone, so a page can end at another item than the text would.

`type` names what a record is:

| Command | Item records |
| --- | --- |
| `search` | `session`, with its excerpts in `hits` |
| `grep` | `hit` |
| `memory` | `memory` |
| `show` | `session` or `target` for what was opened, then `event` (a message, call, or result), `calls` (the calls between two messages), `record` (from `--raw`, or a record without an event), `omitted` (texts left out of a record too long for a page), and `error` for a target that did not open |

These fields say how far an answer goes:

| Field | In | Meaning |
| --- | --- | --- |
| `complete` | both | As *complete* above |
| `stale` | both | `false` when the refresh reached every source, `true` when it did not, `null` where none ran |
| `returned` | both | The number of item records |
| `more` | both | Whether there is a way to more |
| `matched_sessions`, `matched_sections` | both | How many `search` or `memory` found |
| `ended_by` | both | Why `search` or `memory` returned fewer than that |
| `next_command` | `end` | The command that shows the rest |
| `advice` | `end` | What to change, where no command alone shows the rest |
| `incomplete` | `end` | The causes, each with what to do |
| `next` | `end` | The cursor, for a page that goes on by one |
| `unavailable_ranges` | `end` | Records that could not be read from their log |
| `searched` | `end` | What was read, see below |
| `refresh` | `end` | See [Refresh](#refresh) |

A text that a page or an excerpt cut has an entry in the record's `cut`: `{"field":"/text","bytes":B,"offset":O,"kept":K}` says that the whole text is `B` bytes and the record holds `K` of them from `O`. A piece ends on a UTF-8 boundary.

`sql` and `count` print each row as an object of its own, between two records that no row can be taken for, because a result column named `sessidx` is refused. They are not paged. Their `end` holds the fields of `refresh` that are not at their default, and [`not_recorded`](#what-an-agent-does-not-record):

```json
{"sessidx":"begin","rows":1,"complete":true,"stale":false}
{"agent":"codex","sessions":12}
{"sessidx":"end","rows":1,"complete":true,"stale":false}
```

`index`, `doctor`, `archive`, and `skill install` print records with a `type` and one `end`.

An error is one `end` record with `error`, `complete` false, and `stale` null.

`searched` has `returned`, the number of data records written, and `records`, what was read in the unit that `unit` names. Neither is an estimate of SQLite's work:

| `unit` | Counts |
| --- | --- |
| `session_hits` | `search`: hits inside the returned sessions |
| `sessions` | `search` without terms: the sessions listed |
| `source_ranges` | `grep`: records it tried to read; `bytes` is the size of those it could |
| `texts` | `show`: messages, calls, results, and records read; `bytes` is their size |
| `memory_sections` | `memory`: sections read; `bytes` and `files` are what they came from |
| `source_records` | `index`: records indexed, which `returned` repeats |
| `archive_members` | `archive`: files written, verified, or restored; `bytes` is their decoded size and `returned` the number of packs |
| `skill_paths` | `skill install`: the two paths linked, even when they are one link |
| `diagnostic` | `doctor`, which counts none |

## Sources and database

Without `--root`, Sessidx reads these places below the home directory:

| `SOURCE` | Default | What is read there |
| --- | --- | --- |
| `claude` | `.claude/projects` | `*.jsonl` |
| `codex` | `.codex/sessions` and `.codex/archived_sessions` | `*.jsonl` and `*.jsonl.zst`. A compressed rollout is reported under its `.jsonl` path, which may not exist on disk; read it with `show` |
| `pi` | `.pi/agent/sessions` | `*.jsonl` |
| `agy` | `.gemini/antigravity-cli` | The log under `brain/` of each conversation that has a `conversations/<id>.db`, and its directory from `conversation_summaries.db`. Not the `.pb` files that agy before 1.0.4 wrote |
| `copilot` | `.copilot/session-state` | Each session's `events.jsonl`. Not `history-session-state/`, which Copilot CLI wrote before 0.0.342 (October 2025) and moves when the session is resumed |
| `opencode` | `.local/share/opencode` | `opencode.db` of OpenCode 2, which must be on the same APFS volume as the index |
| `shell` | `.local/state/zsh/commands.tsv` | The log of [typed commands](#typed-commands), a file |

A root that is a symbolic link is followed; links inside a root are not.

`--root SOURCE=PATH` replaces all defaults, so pass both Codex directories to keep archived threads, and `shell=PATH` to keep a shell log. Give later commands the same `--root` and `--db`. On an ordinary refresh, Sessidx keeps sessions from omitted agent roots in the index and in its answers without checking them for changes. It drops rows from omitted shell logs. For an answer about one root alone, use a separate database (`--db`). An `--agent` for which no `--root` was given, and a `sql` statement that reads `typed_commands` without a shell root, are errors.

The default database is `~/.cache/sessidx/index.db`.

A default root that never held a session is skipped without a word. A source in trouble is named in the text status and in `end.refresh.sources`, as `{"source","path","status","reason"}`; the list is absent when all is well. `reason` says what is wrong and what to do:

| `status` | When | The answer |
| --- | --- | --- |
| `missing` | A path given with `--root` is not there; a root that held sessions is gone; or `--agent` names an agent none of whose default roots exists | Incomplete and stale. What was indexed stays |
| `unreadable` | A root, a directory below it, or a session file cannot be looked up, listed, or opened. For files, `reason` has their number and the first path | Incomplete and stale. What was indexed stays |
| `changed` | An agent's newest sessions all lack something they always had, such as a reply, a call's result, or token usage, so its program may write a form that this version does not know | Incomplete, not stale |
| `unsupported` | The database is of OpenCode 1, or of an OpenCode 2 from before its upgrade of 2026-10-29. Start a current OpenCode 2 once to convert it | Complete, unless `--agent opencode` asked for it |

With `--agent`, only the sources of those agents are named. The shell log is named only when a statement reads `typed_commands` or `--root shell=PATH` was given, and is then `missing` also at its default path. A shell log that was deleted loses its rows, and one that moved counts once, at its new path.

For Antigravity CLI, `cwd` is NULL until its summary database states a local directory. Such a session is absent from `--cwd` results even when `complete` is true.

## Refresh

`search`, `grep`, `show`, `count`, `sql`, and `doctor` first index what is new or changed, with a budget of two seconds, and then answer from what is committed. `index` does the same without a limit. After the refresh, `search` and `sql` have two seconds of their own and a page of `grep` five. A single file or SQLite operation can run past a limit.

`refresh` reports:

| Field | Meaning |
| --- | --- |
| `records`, `files_changed` | What this run indexed |
| `stale` | The refresh did not reach everything |
| `writer_busy` | Another process was writing until the time ran out. `index` does not wait for one |
| `continuation` | The file where the refresh stopped, or a log that moved or was deleted while it ran |
| `sources` | The sources [in trouble](#sources-and-database) |
| `deferred_tails` | Files whose last record has no newline yet and is not indexed. This does not make an answer stale |
| `parse_errors` | Records in the whole index that did not parse or are over 16 MiB |

When a query reports `stale` with a `continuation`, `sessidx index` finishes the work at once.

After an upgrade, what an earlier version indexed can need more work:

- **Logs are read differently**: queries reindex the older transcripts within their two seconds, and until all are done, answer from the earlier rows and say `stale`.
- **An index of the database differs**: until `sessidx index` builds it, queries add no new records and say `stale`.
- **The tables differ.** Queries refuse to answer until `sessidx index` updates the schema. When upgrading from schema 19 to 20, it can reuse rows for unchanged logs, even if only archived copies remain. Older schemas require a rebuild. So does using `--root` to exclude indexed live paths or `--archive` to drop a known pack. An upgrade can take minutes. If interrupted, repeat the same `index` command. Answers remain incomplete while the refresh catches up.

`index --full` starts over every time. Both schema upgrades and rebuilds check the session roots and verify known [packs](#archive) in full. Restore missing sources or explicitly select what remains. Use `--root` for each remaining root. **Only during a schema upgrade or rebuild does `--archive` accept replacements under known names and drop missing packs from the index.** The directory must exist and any known packs in it must pass verification.

Every command that opens a database written by a newer Sessidx or another program leaves it untouched and reports how to proceed.

`index` also compacts the database when most of it is new, which needs free disk space of up to twice its size. When that fails, the index still answers, and the error says so. Queries never compact, so an index that only queries refresh gets slower to read until `index` runs.

## Sessions

- A **session** groups transcripts with the same agent, nonempty session ID and parent ID. Two absent parents agree. Each transcript without an ID stands alone.
- A **transcript** is that session as stored at one `path`. A session can have several, as when Codex goes on with a thread in a new file.
- A **record** is one entry in a transcript: a line of a log, or a numbered record of a database. Its number is its line.
- An **event** is one thing Sessidx understood in a record, such as a message, a tool call, or its result. A record can hold several or none.

A reference names a record as `SESSION:LINE` and several as `SESSION:A-B`, where `SESSION` is an ID or a path. Sessidx prints the ID when exactly one transcript has it, and the path otherwise, so what it prints opens. `PATH:LINE` always works; an ID that has come to name several transcripts since is refused with their paths.

For OpenCode 2, the path is `<database>#<session ID>` and the line is the message's `seq`, which can start at zero and have gaps. An undone turn or a deleted session can invalidate a reference.

`--session`, `sql --bind-session`, and a `show` target take a whole ID, a path, or a `codex://threads/` link, never a prefix. When only one ID begins with the prefix, the error names it. The first two also accept a reference and ignore its line numbers.

- A path names one transcript.
- An ID names every transcript of the session, in the order they began. A link looks only among Codex transcripts. If several sessions match, the command fails and lists their paths.
- One that names none fails. The transcript is not indexed yet, was deleted, or moved, as Codex moves a rollout when a thread is archived; its session ID finds it wherever it is.

`session_kind` is `main` for a session started on its own, `subagent` for one that a session of the same agent spawned, and `unknown` where the log does not say. `parent_session_id` is the session that spawned it or that it was forked from. A subagent of Copilot CLI has no session of its own and is recorded in its parent's. `cwd` is the transcript's starting directory and `started_at` its first timestamp.

## Commands

### search

`search 'TERMS'` finds the sessions that hold the terms:

- A term is a word or a `"quoted phrase"`. Latin terms match whole words, and Chinese matches as written. Punctuation is not indexed: a term of punctuation alone is passed over, and a query of nothing else is an error.
- Every term must be found. `OR` separates alternatives and binds last: `A B OR C` is `(A and B) or C`, and `A (B OR C)` is `A` with either of the others. Parentheses can be nested, to at most 64 alternatives. `AND` changes nothing, and a bare `NOT`, or an `OR` without a term on both sides, is an error. Lowercase and quoted forms are ordinary words.
- Parentheses group only in a query with a bare `OR`, and only where a term can start. Everywhere else, as in `main()` or a pasted `(NOT NULL constraint failed)`, they are punctuation. In a query with `OR`, a group that is not closed, and a `)` that closes nothing, are errors.
- The status says how a query with `OR` was read, and `read_as` in JSON. For the form `A B OR C`, a line under the status gives the command for `A (B OR C)`, and `other_reading` in JSON.

Every term of one alternative must occur in a text that passes every filter. The texts can be in different transcripts of the same session. A phrase must occur in one event. Results come in two groups.

1. Sessions where one text holds all terms of an alternative, by the relevance (BM25) of the best such text, then newest first.
2. Sessions that hold the terms only across several texts, by the sum of the best score of each term, then newest first. They are looked for when the first group has fewer than `--limit` sessions, and a page that did not look for them says so. `matched_across` counts them, and is null when they were not looked for.

Each session has one rank. The path, kind, times, directory, message count and `about` describe the transcript of the first hit, or the newest eligible transcript in a listing. `about` shows the start of the first user message that no program injected. If there is none, it uses the first message from another agent.

When a session spans several transcripts, `transcripts` counts all its indexed parts. The session's `ref` opens them all by ID when unambiguous. Otherwise it opens only the displayed transcript. Each hit's `ref` opens its own record.

Each session gets its best excerpt before any gets a second. It can get two more excerpts as space permits, in rank order. In the first group the best hit of each matching transcript comes before a second from any of them. Excerpts show text around matches, with the record reference, speaker, tool and time. With `OR`, only matching alternatives guide the excerpt. In the second group, `has: TERM` lists the terms for which that text ranked best, rarest first.

From rank 5 on, text replaces additional excerpts from other transcripts with one `other transcript: PATH:LINE` per such transcript. JSON keeps the excerpts.

When the second group is searched, the remaining transcripts of a session in the first group may together match a multi-term alternative. If space remains after that session's excerpts, it gets one more `other transcript:` reference for the rarest term (`other_refs` in JSON). The record can hold just that term. The reference adds nothing to `hits` or `matched_hits`.

| Limits per ranked session | `about` | Best excerpt | Each additional excerpt |
| --- | --- | --- | --- |
| Text, ranks 1–4 | 160 characters | 512 bytes | 160 bytes |
| Text, rank 5 onward | 80 bytes | 160 bytes | None |
| `--json`, all ranks | 160 characters | 512 bytes | 512 bytes |

In text, use the part before `:LINE` to open the transcript. A separate `session` line gives the ID when it opens more parts than that path. Listings without excerpts always give the session reference. At ranks 1–4 the heading reports omitted matches, counting texts in the first group and terms in the second.

If a user message continues past the excerpt, `ends:` (`ending` in JSON) shows the rest on one line, or its last 80 characters after `…`. This can reveal the user's own words after a paste. It is absent if the log omits the ending.

Search covers redacted messages, tool inputs, and the first 2 KiB of tool results (`tool_output_prefix_bytes`). It does not cover text that an agent's own program put into the user's role, such as a reminder, an instruction file, or a skill, nor the requests in a Codex review thread, which quote the session under review; `grep`, `show`, and `sql` read them. `search` and `grep` also pass over a tool call that runs `sessidx` until its result is in the log, so a lookup does not find itself.

`search` returns one page and no cursor. When it returns fewer sessions than match, `ended_by` is one of:

- `limit`: a higher `--limit` shows more.
- `page_size`: the page was full first, so only other terms or a filter change what is shown.
- `deadline`: the time ran out while the second group was looked for. The answer is incomplete.

A search that cannot rank its first group in time fails, since a ranked page cannot be partial. Filters do not make a search faster. The same search can rank differently later, because new text changes the statistics.

A search that finds nothing says why, as far as it can tell:

- `unknown_terms`: the terms that no indexed text holds.
- `session_ids` lists terms that are session IDs. The suggested `show` command opens the session or, for an ambiguous ID, lists the paths to choose from.
- `filtered_out`: how many sessions match without the filters, and without each one, as `{"sessions":N,"without":{"--cwd":A}}`. It is absent when counting takes too long.
- What `search` does not read, with the `grep` command for the same scope.

`search` without terms lists each session once, newest last record first, without excerpts. A time filter requires a record in the window. With `--role`, the transcript must have an event of that role within any time bounds. With `--until`, a transcript that went on afterwards counts as ending then. Subagents' sessions are left out unless `--session-kind` or `--session` asks for them; `subagents_left_out` counts them.

### show

`show TARGET...` reads what each target names, in the order given:

- `show SESSION` prints the conversation: the messages of the user, the assistant, and other agents, without injected text. The tool calls between two messages are one line with the number of calls of each tool, how many failed, and the range that opens them. `--full` prints messages whole.
- `show SESSION:A-B` prints everything between two lines: messages, injected text marked as such, tool calls, and results. An output is at most the 2 KiB that the index holds; `--full` reads it whole from the log.
- `show SESSION:LINE` prints that record whole, tool output included. A result names its call, and a call its results; `asked` is the last user message before the record. `--around N` adds N records on each side, cut as in a range. It counts records and not numbers, which can have gaps.

`show PATH` reads only that transcript. For sessions with several transcripts, conversation and range headers show the session ID if it opens all parts. In JSON the header's `ref` always names one transcript.

`--raw` prints the redacted records in the agent's own JSON shape instead. An option that a target has no use for, such as `--around` with a session, is an error.

Without `--full`, a page of a conversation or a range cuts long texts when room is short: to the longest length that fits everything asked for, or to 500 characters each when the page goes on with `more:`. The heading of a cut text says `N of M characters`, and in JSON it has `cut`. Where the index holds only the start of a tool output, the heading says `the first N bytes`, and JSON has `truncated`.

A full page goes on with the command after `more:`: a session with `--from`, a range as a smaller range, a record longer than a page with `--cursor`, and the targets not reached yet by name. A view that cuts a record too long for a page is incomplete and names the command that prints it whole. When a record changes before its next part is shown, that page fails and names the reference to open again.

A target that cannot be opened has its error in its place, the others are shown, and the answer is incomplete; when none opens, the exit code is 2. A record fails that the index does not hold, that did not parse, or that is over 16 MiB. When a tool output cannot be read from its log, the 2 KiB from the index stand in its place and the answer is incomplete; with `--raw`, the record has `unavailable` with the reason.

### grep

`grep 'REGEX'` matches a regular expression against the bytes of each record in the log, before redaction (for an archived session, [without some reasoning](#what-a-pack-holds)), and prints the matching records in the order of the log. It reads the records of the sessions that the filters select, all of them without a filter. A page stops at `--limit`, at 24 KiB, or after five seconds, and goes on with the command after `more:`. When the time ran out, the cause says how many records are left at most, unless counting them takes too long.

A match is one record with its reference, speaker, time, and the 512 bytes around the first match in its redacted JSON text. That text has its keys sorted and its escapes re-encoded and lacks what redaction removed, so it may not contain the match. Such a hit has `"match_located":false` and shows the start of the text.

`--role` takes a record with any event of that role, and for `assistant` also one that states a model request. The `role` and `model` of a hit are those of the record's first event, or of its request when it has no event; without either, the role is `unknown`.

`grep` passes over a record that did not parse or is over 16 MiB, which `parse_errors` counts. A record that changed since it was indexed cannot be matched: `unavailable_ranges` counts it, and the answer is incomplete.

### Filters and pages

`search`, `grep`, and `count` share the filters. They select results and do not narrow what the refresh reads. Options are checked before anything is read: an unknown value, a `--limit` outside 1 to 1000, or a malformed time or root exits 2 with an error that names the option and, for a closed set, its values.

A cursor is an opaque string for the same command, filters, and, for `show`, first target. After a changed query or a rebuilt index, start again without it. The pages of one `grep` together hold what was indexed before the first:

- A later page can add a few records written since, shows a replaced record as it is now, and can repeat the first records of a log that moved in between.
- It never leaves out a record that is still there. When a transcript that is still to be read was deleted or cut short, start again.

### count

`count METRIC` prints one row for each group of `--by`, with its `metric`, the groups (`agent`, `model`, `role`, `week`, `session_kind`), and any selected `program`. `week` is the ISO week in UTC. Native IDs deduplicate copied history; identical text and retries stay separate. An unknown model or kind is a group of its own.

**`commands`** counts command sites in the syntax of shell tool calls, which do not prove execution.

| Field | Counts |
| --- | --- |
| `sites` | Sites that parsed |
| `sites_without_program` | Of these, the ones without a literal program word, such as `$CMD args`, or with one that redaction withheld |
| `matching_sites` | With `--program`: of `sites`, the ones that name it |
| `unparsed_calls` | Outside `sites`: shell calls whose syntax did not parse, so that their sites are unknown |

**`failures`** counts tool calls: `calls` = `failed` + `succeeded` + `outcome_unknown`.

- A recorded nonzero exit code makes the whole call failed, also where the agent reports success. Otherwise `failed` is the agent's own verdict on the call. It is not a count of failed commands or tasks, and a call with several commands counts once.
- A Claude Code result without `is_error` counts as succeeded, because Claude Code flags every failed result. Any other call without evidence is unknown.
- A denied call can count here and under `denials`.
- With `--program`, `calls` holds the calls that name the program, and `calls_with_unresolved_program` the other calls with a site whose program is unknown.

**`denials`** counts tool results.

| Field | Counts |
| --- | --- |
| `results` | All results, or with `--program` those of calls that name the program |
| `denied` | Of these, the ones with evidence of a denial |
| `denied_reason_unknown` | Of `denied`, the ones without a known reason |
| `results_with_unresolved_program` | Outside `results`, with `--program`: results of other calls with a site whose program is unknown |

**`usage`** counts model requests whose record states token usage. `requests` counts each once under its own model, and `passes` the model passes they ran, each under the pass's model, so an advisor's model can have passes and no requests. A request whose record lists fewer than two passes is one pass. The sums run over passes:

| Field | Sum of |
| --- | --- |
| `uncached_input_tokens` | Input that was neither read from nor written to the cache |
| `cache_read_tokens` | Input read from the cache |
| `cache_write_tokens` | Input written to the cache, of which `cache_write_5m_tokens` and `cache_write_1h_tokens` where the record splits it |
| `output_tokens` | Output |
| `reasoning_tokens` | The part of `output_tokens` that is reasoning |

The prompt is `uncached_input_tokens` + `cache_read_tokens` + `cache_write_tokens`. Every pass records uncached input and output. `cache_read_tokens_recorded`, `cache_write_tokens_recorded`, `cache_write_5m_tokens_recorded`, `cache_write_1h_tokens_recorded`, and `reasoning_tokens_recorded` count the passes that record the others. [Counts](../skills/sessidx/references/counting.md#what-each-metric-counts) lists the requests whose usage no log states.

**`compactions`** counts context compactions: `compactions` = `auto` + `manual` + `trigger_unknown`. `tokens_before` and `tokens_after` are the context sizes, summed over the `tokens_before_recorded` and `tokens_after_recorded` compactions that state them. `model` is the session's model at the time.

Requests and compactions have no speaker and run no program, so `usage` and `compactions` refuse `--by role`, `--role`, and `--program`.

### sql

`sql` runs one read-only `SELECT` or `WITH`. It fails above 10,000 rows or two seconds instead of returning a part. A blob is printed as `"[blob omitted]"`, and two columns of the same name are an error.

A query that ran out of time fails with the causes that SQLite's counters and the plan support, each with a change that returns the same rows. Those that the counters confirm come first; those that only the plan suggests are marked "possibly". A summary of the plan follows, because `sql` does not accept `EXPLAIN`. A name that does not exist fails with the relations and columns that do.

Query `sessions`, `events`, `commands`, `denials`, `requests`, `request_passes`, `request_errors`, `compactions`, and `typed_commands`, defined in [`src/schema.sql`](../src/schema.sql), and words through [`fts`](#full-text-matching). The other tables and the `_base` views are index storage. [Questions for `sessidx sql`](../skills/sessidx/references/sql.md) lists every column and shows how to use them; what follows are the exact values and the edges.

Sessidx aims to keep the documented SQL names, meanings, join keys, [JSON Lines](#json-lines) format and [exit codes](#output-and-exit-codes) stable. New columns and status fields can appear, so scripts should select columns by name, qualify them in joins and ignore extra status fields. When scripts need to change, the release notes explain how.

#### One session

`--bind-session` takes a [session](#sessions) and binds `:session_id` to its ID and `:transcript_id` to its transcript, in the snapshot that the query reads. It does not filter: the query has to use them. Either one without the option fails, as does the option without either, and any other parameter.

When the selector names several transcripts, a query that uses `:transcript_id` fails and lists their paths in the order they began. `:session_id` is the raw ID. Equality on it alone matches every agent and parent that uses it, even when the selector is a path or a link. Select a path's rows by `:transcript_id`.

```sh
sessidx sql --bind-session ID "SELECT line_no, ordinal, substr(text, 1, 500) AS preview FROM events WHERE transcript_id = :transcript_id AND kind = 'message' AND role = 'user' AND synthetic = 0 ORDER BY line_no, ordinal LIMIT 20"
```

#### Full-text matching

`fts` is the index that `search` reads, with one row for each indexed event, whose `rowid` is the event's `id`. Its `text` reads as NULL. `fts_query('WORDS')` returns the expression that `search` matches for the same terms:

```sh
sessidx sql "SELECT agent, count(DISTINCT transcript_id) AS transcripts, count(*) AS events FROM events WHERE id IN (SELECT rowid FROM fts WHERE fts MATCH fts_query('permission denied')) GROUP BY agent"
```

- An event matches only when its own text holds every term of an alternative. Words that a Claude Code reply spreads over several records match no event together.
- It matches whole words and phrases, so `deny` does not match `denied`. Prefix queries such as `deny*` are not part of the contract. For a substring, use `text LIKE` within one `transcript_id`.
- A MATCH string written by hand skips the conversion: an unspaced Chinese phrase in it matches nothing, and the result still says `complete`.
- `complete` covers what the index holds, which is what `search` covers. Text past an output's first 2 KiB, quoted in a Codex review thread, or replaced by redaction does not match.

#### What an agent does not record

What an agent's records do not state is NULL, except that `compactions.trigger` and `session_kind` are then `unknown`, and `synthetic` is 0 for Pi and Antigravity CLI.

`not_recorded` in the `end` of `sql` and `count` maps each relation or `relation.column` that the answer read to the agents that never write it, such as `{"request_errors":["codex"]}`. A zero, a NULL, or a missing group of those agents means not recorded, not none. It is absent when there is nothing to say. `SELECT *` reads every column, and `request_passes` shares the entries of `requests`. `sql` looks at every agent with a session in the index, and `count` at those with a session that passes the filters other than the time window. `doctor` lists the facts for each agent.

#### Sessions and events

`sessions` has one row for each transcript. `min_ts` and `max_ts` are the times of its earliest and latest indexed records, so `max_ts` does not show that a session ended. `archived` is 1 when the file at `path` is gone and the [archive](#archive) holds the log.

`transcript_id`, `events.id` and `call_event_id` are integer join keys when present. Their values can change when Sessidx refreshes or rebuilds the index.

`events` has one row for each event:

- `kind` is `message`, `tool_call`, `tool_result`, `server_tool_call`, `server_tool_result`, `tool_output`, or `communication`, a message from another agent, whose `role` is `unknown`.
- `ordinal` is its place within the record. Each text of a Claude Code reply written as several records is a message of its own.
- `canonical` is 0 only on a copy of an event that counts elsewhere, such as history that a fork copied.
- `synthetic` is 1 when the record shows that the agent's own program put the text into the user's role. It does not say who wrote the rest: a program that drives the agent, such as `claude -p` or an SDK, writes as the user does, and a subagent's task is not marked.
- `tool` is the agent's own name for the tool. It stands on the call, and on the result only for Pi.
- `ok` of a `tool_call` is the outcome of its results: 0, 1, or NULL when unknown. A result has its own.
- `ok_source` names the evidence: `flag` for the agent's own result flag, `exit_code`, `text` for other words of the result, `default` for a Claude Code result without `is_error`, and `none`. It is NULL on kinds without an outcome.
- `call_event_id` of a `tool_result` is the `id` of its call, which can be in another transcript of the session, and NULL when that is not indexed.
- `text` is `''` with `text_truncated` 1 when redaction withheld all of an output's start, and for a quotation in a Codex review thread.

A command that goes on in the background has no outcome at its start in Codex, Antigravity CLI, Copilot CLI, and OpenCode. Antigravity CLI and OpenCode state its end later as a result of the call. Copilot CLI states the exit code with the result of a later `read_bash` call. Claude Code flags the start as no error, so there `ok = 1` says only that the command started.

#### Commands

`commands` has one row for each command site in a shell call of any agent. `event_id` is the call, `site` the order within it, and `ok` the outcome of the whole call.

`program` is NULL where the command word is not literal or redaction withheld it. A call whose syntax did not parse, wholly or in part, also has a row with NULL `program` and `argv_json` `[]`. That row is not a site.

`argv_json` is a JSON array of the words as they were spelled, with their quotes and with arguments such as `title=hello`, but without assignments before the command, as in `FOO=1 env`.

#### Denials

`denials` has one row for each denial recognized on a tool result, `event_id`. `source` is the channel:

| `source` | What the record shows |
| --- | --- |
| `hook` | A hook of the agent refused the call |
| `batch_hook` | A hook refused one of the calls that a Codex script made together |
| `guard` | A failed result has a guard's known sentence and names no hook |
| `marker` | A failed result begins with a guard's reason marker and names no hook |
| `permission_rule` | A rule refused it, or an approval setting that allows no question |
| `user_rejected` | It stopped at a permission prompt: declined by a person or by the program answering prompts, or with nobody to ask. The row does not always say which |
| `classifier` | An automatic reviewer refused it |
| `classifier_unavailable` | An automatic review reached no decision, so the call did not run |
| `native_denial` | The agent refused it and does not say by which of these |

`class` is `policy`, `coverage`, `error`, or `unknown`. `producer` is the name in a reason marker, NULL without a marker or where redaction withheld it. `reason_id` is the producer's own ID for the rule. For the earlier wording of agent-guard and of the guards before it, which had no markers, it is agent-guard's public ID, and `unknown` for text that no rule or several share. Such a row has a NULL `producer`, so all of agent-guard's are `producer = 'agent-guard' OR (producer IS NULL AND reason_id <> 'unknown')`.

#### Requests and passes

`requests` has one row for each model request that states its usage, with the token columns that `count usage` sums. When several records state a request, the row and its transcript come from one of them, one that states the end of the response before any other.

`request_passes` has one row for each pass, joined by `request_id` and numbered by `pass`. A request whose record lists fewer than two is its own pass 0 with NULL `kind`. A listed pass has its own `kind` and `model`, and NULL `reasoning_tokens`.

`route` is what the record says of where the request went, not how it was billed, and `route_source` the field it came from. Both are NULL without evidence:

| `route_source` | `route` is |
| --- | --- |
| `message.id` | The prefix of a Claude message ID before its last `_`: `msg` for Anthropic's API, `msg_vrtx` for Vertex |
| `session_meta.model_provider` | The provider in a Codex rollout's header |
| `message.provider` | The provider of a Pi entry |
| `model.providerID` | The provider of an OpenCode message |
| `error.requestId`, `requestId` | In `request_errors`: the prefix of a Claude request ID |

#### Request errors

`request_errors` has one row for each record that says a model request failed. `source` names the record:

| `source` | Record |
| --- | --- |
| `api_error` | An attempt that Claude Code retries, with `retry_attempt` and either `http_status` or, for a failed connection, `code` |
| `api_error_message` | A failure that Claude Code reported, with its category in `code` and any `http_status` |
| `stop_reason` | A Pi request that ended in an error. It is also the row of `requests` with the same `transcript_id` and `line_no` |
| `error_message` | An attempt that Antigravity CLI retried, with `retry_attempt` and any `http_status` |
| `session.error` | A Copilot CLI error of a model call, with its category in `code` and any `http_status` |
| `session.compaction_complete` | A Copilot CLI compaction whose summary request failed, with the reason in `code` and any `http_status` |
| `error` | An error on an OpenCode reply or compaction, with the provider's error type in `code` and any `http_status`. Errors known to precede a request are left out |

`model` is the session's model at the time, NULL before its first response. A Pi request that the user aborted is not a failure, and Codex records none. The rows are reports and not a part of `requests`: a retried attempt can end in a request, so do not divide them by `requests`. Each agent records other failures, so compare weeks of one agent rather than agents.

#### Compactions

`compactions` has one row for each compaction, with `trigger` (`auto`, `manual`, or `unknown`) and the context sizes `tokens_before` and `tokens_after`. `request_id` is the row of `requests` that wrote the summary, for Codex, Antigravity CLI, and Copilot CLI, and NULL when none is linked. Copilot CLI links one only where the summary took a single request, and its failed compactions are only in `request_errors`. The requests that write a summary in Claude Code, Pi, and OpenCode are not in `requests`.

#### Typed commands

`typed_commands` holds what a shell hook logged of the commands a person typed at a prompt. It has no agent, model, or session, and `count commands` does not include it. Sessidx does not ship the hook. The hook appends one line to the log for each command, in UTF-8, without a header, with five fields separated by tabs:

| Field | Holds |
| --- | --- |
| `day` | The UTC day, `YYYY-MM-DD` |
| `command` | The command word after assignments and wrappers such as `sudo`, an executable typed as a path by its last part, an alias under its own name. `?` for a word that names no alias, function, builtin, or executable, because it can be a password typed at the prompt |
| `subcommand` | The next word, for commands known to have subcommands and only when it looks like one, or nothing |
| `exit_code` | The exit status, or nothing for a line with a pipe, a list, a group, or `!`, where the shell reports only the last status |
| `dir` | `~`, up to two directories below home such as `Code/GitHub`, or `/` and the first directory elsewhere |

An empty field is NULL, and so is one that redaction would change. A line with fewer fields, an invalid day, or a status that is not an integer is a parse error. Fields after the fifth are passed over.

[Commands a person typed](../skills/sessidx/references/counting.md#commands-a-person-typed) says what the rows do and do not show. For example, the subcommands typed most often in the last 30 days and how many of them ended in a nonzero status:

```sh
sessidx sql "SELECT command, subcommand, count(*) AS typed, count(*) FILTER (WHERE exit_code <> 0) AS nonzero, count(*) FILTER (WHERE exit_code IS NULL) AS status_unknown FROM typed_commands WHERE day BETWEEN date('now', '-29 days') AND date('now') GROUP BY 1, 2 ORDER BY typed DESC LIMIT 20"
```

### memory

`memory 'TERMS'` searches the memory files that Claude Code and Codex load into later sessions, as they are now. It opens no index, so `stale` is null.

- Claude Code: the `*.md` files in each project's `memory` directory under `~/.claude/projects`.
- Codex: `memory_summary.md`, `MEMORY.md`, `rollout_summaries/*.md`, and `extensions/ad_hoc/notes/*.md` in `~/.codex/memories_v2`, or in `~/.codex/memories` when that does not exist. Codex picks its store by a setting that Sessidx does not read, so a `memories_v2` that cannot be read is reported and not replaced by the older store.

Hidden files, backups, and links to files are not read. `--root` does not move these directories, so `memory` refuses it; to search another home directory, set `HOME`.

A file is split before every Markdown heading outside a code fence, and a section matches when its redacted text holds every term, or every term of one side of an `OR`, ignoring case. Terms are written as for `search`, and a Latin term matches whole words.

A `memory` record has `agent`, `kind`, `path`, `first_line`, `last_line`, `heading`, `modified_at`, and the redacted `text`, at most 1,024 bytes from the first line that holds the most terms. `modified_at` is when the file last changed, not when anything in it was decided: Codex rewrites every rollout summary when it consolidates.

Records come in the order of `kind`, then newest file first:

| `kind` | What it is |
| --- | --- |
| `note` | A Codex ad hoc note of what the user asked it to keep |
| `memory` | A fact that Claude Code wrote down |
| `summary`, `consolidated` | What a Codex model wrote from sessions and notes: `memory_summary.md` and `MEMORY.md` |
| `index` | Claude Code's list of its memories |
| `rollout_summary` | Codex's summary of one past session, which is history and not the current state |

`memory` returns one page and no cursor, and `ended_by` is `limit` or `page_size`. `end.stores` lists each store with its `agent`, `path`, number of `files`, and `matched_sections`, so that a page full of one agent's sections shows what `--agent` would find in the other. `end.unreadable` lists what could not be read, as `{"path","error"}`, and `end.files_left` counts the files not reached in two seconds. Either makes the answer incomplete.

### doctor

`doctor` prints one record that sets each unknown part beside its population. It counts stored rows, copies included, unlike `count`.

| Population | Unknown part |
| --- | --- |
| `files` | `incomplete_files` |
| `records` | `parse_errors` |
| `sessions` | `sessions_with_unknown_kind` |
| `events`, `canonical_events` | |
| `tool_events` (calls and results) | `tool_events_without_model` |
| `shell_calls` | `shell_calls_unparsed` |
| `denials` | `denials_with_unknown_reason` |

`sources` has one entry for each root, well or not: `source`, `product`, `level` (`full`, or `lookup` for a reader that was checked less), `path`, `status` (`ok`, `not_found`, or one [in trouble](#sources-and-database)), `reason`, `files`, `sessions`, `newest` (the time of its newest record), and `not_recorded`. A name there that ends in `*` stands for every column that begins so.

### archive

`archive` keeps copies of old session logs, **unredacted**, in `~/.local/share/sessidx/archive/`, or where `--archive PATH` says. It never changes or removes an original. It covers Claude Code, Codex, Pi, and GitHub Copilot CLI.

#### Reading archived sessions

Queries use the agent's file while it exists, then the latest archived copy with the same path, line numbers and references. `sessidx index` can build a fresh index from a mix of packs from 0.0.28, 0.0.29 and this release, even if the originals are gone. Queries report `stale` while the refresh catches up.

No other tool can open the path of such a session, so `show` says beside it that the session is archived, the records of `show` and `search` have `"archived": true`, and `sessions.archived` is 1.

With default roots, queries and `index` use the default archive unless you pass `--archive`. With `--root` they use only an explicit archive or one the index already knows. The `archive` commands work without an index, so repeat `--archive` for a custom location.

A missing default archive that the index has never used is harmless (`not_found` in `doctor`). Otherwise, `end.refresh.sources` and `doctor` report `archive` as `missing` for an absent archive or known pack, or a detected replacement. Read errors and unsupported packs give `unreadable`. If the reason names a newer format or agent, update Sessidx. Queries that include agents covered by the archive report incomplete, stale answers.

If a pack is missing or unreadable, an ordinary refresh keeps its indexed rows unless a live log or a newer archived copy supersedes them. `search` can still find those rows, but `show` and `grep` need the pack to read the full records. Damage can go unnoticed until a query reads the affected frame, an upgrade or rebuild verifies the pack, or you run `archive verify`.

#### What a pack holds

A session becomes eligible once all its files have been idle for 90 days. This includes subagent transcripts and side files such as `tool-results`, and the whole session directory for Copilot CLI. A Claude Code project's `memory` directory stays out. Sessidx decodes a `.jsonl.zst` transcript and stores it under its `.jsonl` name. Side files keep their names and bytes, even when both `.jsonl` and `.jsonl.zst` exist.

A transcript in a pack is **not a byte-for-byte copy**. The encrypted or signed reasoning that only its vendor's API can read is replaced by an empty string, so an agent cannot continue a restored session, and a `grep` for a pattern in it finds nothing:

- Claude Code: `signature` of a `thinking` block
- Codex: `encrypted_content` of a `reasoning` item, also inside a `compacted` record
- Pi: `thinkingSignature` of a `thinking` block
- Copilot CLI: `reasoningOpaque` and `encryptedContent` of an `assistant.message`, and `signature` and `encrypted_content` in its `reasoningBlocks`

Every other byte is the original's, so a record keeps its line number and readable reasoning stays.

To extract a pack without Sessidx, run `zstd -dc PACK | tar -x` in an empty private directory outside the session roots. Use a separate directory for each pack to keep all copies. Member paths start with the agent and the root's last directory, as in `codex/sessions/2026/09/01/rollout-….jsonl`. The last member, `sessidx-manifest.json`, contains the following fields.

- `version` (1), `sealed_at` and the original directory of each entry in `roots`
- `rules`, the omissions applied to transcripts (`reasoning-2` for the list above, `reasoning-1` before Copilot CLI)
- `members` in archive order, each with its `path`, main `session`, `transcript` flag, `offset` in the decoded pack, stored `length` and `sha256`, and `modified` time
  - Members with omissions also have `emptied` with the number of `values`, their `bytes`, and the decoded `original` file's `length` and `sha256`.
- `links`, the paths and targets of links between sessions

#### pack, verify, restore

`archive pack` writes one pack of new or changed files, or none if there is nothing to add. A file that switches between transcript and side file gets a fresh copy. Only one run can write to an archive at a time. With `--root` it needs `--archive`. Each agent root to pack must be a directory or a link to one. For Claude Code and Copilot CLI, use the directory containing projects or sessions respectively. A transcript directly under either of those roots stops the run.

Sessidx reads the pack back and checks the originals before sealing it under the UTC start time of the run, as in `2026-12-24T061203.123Z.tar.zst`. If the run stops before sealing, the next run starts over. An interruption after sealing can leave a pack even if the command printed nothing. Back up every pack under its original name. Earlier packs can hold unchanged files from the same session.

A new pack gets one `pack` record with `pack`, `sessions`, `members` (files), `bytes` (decoded), `pack_bytes` and, for omissions, `emptied` with their number (`values`) and `bytes`. The `end` record adds the following fields.

- `recent_sessions`: sessions that are not old enough.
- `archived_files`: files of older sessions that the archive already holds.
- `left` lists problems as `{"path","reason"}`. An unreadable file keeps the session out if Sessidx can identify it. A failed check before sealing also keeps the session out. If the final check finds a missing file or a change in length or modification time, the sealed pack stays in place. A nonempty list means an incomplete run and exit code 2.
- `not_covered`: the other agents that have a directory here.

Require a final `end` record with `"complete": true` and `"left": []`, even when there was nothing to add. Otherwise keep the originals and retry when the sessions are idle.

`archive verify` checks each pack present against its own manifest. It needs neither the originals nor the index, so it cannot detect a missing pack or a valid replacement. A pack that fails has `error` in its record. With no packs the command exits 1.

`archive restore TARGET --to DIR` requires an empty or new directory outside the session roots. Give the main session ID or the original path of one of its files to restore the latest copy of each file across packs. This requires every manifest to be readable. If an older pack stored a `.jsonl.zst` attachment as `.jsonl`, use the main session ID. Attachment paths must match the stored name exactly. Give a pack's file name to restore just that pack, even if another is unreadable. Where values were left out, the `pack` record has `emptied` and a `notice` that says what this means.

### skill

`skill show` prints the skill that this version ships, and `skill show sql` and `skill show counting` the two pages it refers to. None reads logs or the index.

`skill install` links `~/.claude/skills/sessidx`, which Claude Code reads, and `~/.agents/skills/sessidx`, which Codex and Pi read, to the skill packaged beside the binary. It uses the binary's path as it was run: through Homebrew's `bin`, the skill changes with every upgrade, and by a versioned `Cellar` path it stays at that version. When a file or a directory is at either path, it fails and changes neither. It prints a `link` record with `path` and `target` for each. Without a packaged skill, as after `cargo install`, it fails; use one of the [other ways](install.md#other-ways-to-install-the-skill).
