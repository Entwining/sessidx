# Design

For someone about to change Sessidx: the terms the code and the documents share, what a change costs users, what each part has to hold and why, and what it cannot do. How a function works stands in the code. A name in parentheses, such as (`long_texts`), is a rule, and its row in [`formats.md`](formats.md) has the reason. What a caller sees is in [`cli.md`](cli.md), and what was tried and rejected in [`decisions.md`](decisions.md).

## Terms

- A **session** for lookup is a conversation identified by the recorded agent, session ID and parent ID. Two absent parents agree. A transcript with an empty session ID stands alone.
- A **transcript** is that session as its source stores it. A session can have several, because Codex continues a thread in a new rollout. One ID can also name different sessions, because a Claude Code subagent's ID can repeat under another parent.
- A **record** is one unit of a transcript as the agent numbers it, for a log a line.
- An **event** is one thing a record says that Sessidx understands, such as a message, a tool call, or its result. A record can give several or none.
- A **reference**, `SESSION:LINE`, names a record; the transcript's path stands for the ID when several transcripts have it. When an agent rewrites a log so that lines move, an old reference can name another record.

A transcript's session ID, parent, kind, starting directory, and first timestamp come from its own header or name, never from history copied into it. An event therefore belongs to the transcript it appears in, not to the session it was copied from.

A log is the evidence. The index points into it and the archive can preserve it. `search` ranks sessions and shows possible leads. `show` opens the records behind them. The caller decides whether those records answer the question, including whether a later decision superseded an earlier one.

## What a change costs users

- **How a record becomes rows**: a version for each file, the sum of the shared `PARSER_VERSION` and the adapter's `VERSION`. Queries read the files with another number again, a part at a time, and answer as `stale` until that is done (`parser_version`).
- **Views and indexes**: no version. Every refresh compares them with `src/schema.sql`. It recreates views that differ, but only `sessidx index` builds an index, and until then queries index nothing new (`schema_definitions`).
- **Tables and triggers** change the schema version. Queries refuse an older schema until `sessidx index` updates it. When the [upgrade](cli.md#refresh) from 19 to 20 can reuse rows, replacing the archive tables and adding a file key preserves the index identity and the IDs of unchanged records (`schema_replacement`).

For this reason the tables are private and `sql` reads views: a public name or a join changes without a schema version. What belongs to the archive but not to a row, such as which files form a session, stays out of the adapters, since a change there would read that agent's logs again for the same rows.

Schema upgrades and `index --full` check the selected sources before replacing tables. The first transaction records the verified packs (`pack_trouble`). A full rebuild loses the old roots, so a root that goes missing before its first file is indexed can leave answers that pass for complete, as during a first index.

## Agents and their logs

An agent whose store resembles a supported one is a file in `src/adapters/`, a line in the table `ADAPTERS`, a store its program wrote under `tests/fixtures/stores/`, its `formats.md` rows, and its name in the README and the skill. Some code outside the adapters also knows agents, and an added agent may need it: `src/archive/trees.rs` and `src/archive/opaque.rs`, without which its sessions are not archived; `src/memory.rs`; and `src/outcomes.rs`, which reads the forms of Codex's output.

Sessidx follows no agent's complete log schema. A record that no rule reads, such as one of a type an agent adds, has its row in `records` and nothing else: no event, no text, and no part in a search or a count (`unread_records`). `show` and `grep` print it, but no answer says that it was not understood. A maintainer finds new record types by scanning the agent's session root.

Some sources behave unlike a directory of logs that only grow:

- **OpenCode** keeps all sessions in one database, so one file has many transcripts. A session has a revision, and one whose revision changed or is unknown is read again from its first message, because the reader's state has to be rebuilt. If a single session takes longer to read than a query's budget, only `sessidx index` gets through it (`database_refresh`).
- **Codex** can replace an idle rollout with a compressed copy, restores the plain file before it appends again, and moves a rollout when its thread is archived. Sessidx knows both forms by the plain path and counts offsets in decoded bytes, so records keep their references (`rollout_form_race`, `moved_log`, `packed_moved`).
- **Pi** changes the version in the header of an older log in place before it appends (`record_comparison`).
- **Antigravity CLI**'s logs state no directory. It comes from another database, which can fill it in later (`agy_directory_retry`).
- **The shell log** gives `typed_commands` rows, with no transcript, records, or events. Only the shell logs that a refresh reads keep their rows, so a moved one is not counted twice (`typed_commands`).

## Storage

- **Every record has a row, understood or not**, with its place and a short digest. `show` and `grep` read by record, so they print one once however many events it has, also when it has none. A record that is no valid JSON or is over the size limit is passed over (`record_rows`).
- **An event's body is stored apart** and read only when a query names `text` (`events_body_on_demand`, `long_texts`). A tool result keeps only the start of its output, but its outcome is read from all of it. A Codex review thread stores no text that it quotes from the session under review (`codex_review_quote`).
- **Transcript and file keys are never reused**, so a cursor that names a transcript cannot reach its replacement.
- **What depends on other rows is stored by the writer**: whether an event is the first copy, a call's outcome, which call a result answers, which row stands for a request, and the sums that `count` and `doctor` report. The transaction that changes an input settles them (`derived_facts`, `call_pairing`, `daily_counts`, `rollup_work`).
- **A request has a row for each record that states it**, because Claude Code writes one response as several records and copies them into resumed transcripts. The `requests` view reports one of them (`usage_snapshot`). The model call that wrote a compaction's summary is a request only where a record states its usage alone; a sum over several calls stays in the record.
- **`fts` stores no text.** Text that an agent's program injected is left out of it (`search_injected_text`). A trigger removes an event's postings with the event, and scores must then equal those of a fresh index (`fts_delete_scores`).
- **`events`, `requests`, `commands`, and `denials` have a private `_base` view each.** When SQLite would build a whole public view for a statement, `sql` tries a second plan over the `_base` view and keeps it only if it reads no more (`sql_join_views`).

## Refresh

A query refreshes the index first, with a budget; `sessidx index` has none. New records come first, then the rows of vanished files, then the files that an earlier parser indexed (`refresh_budget`). One writer at a time holds an advisory lock, up to the first read of the query's snapshot, so that the query reads the index its refresh left (`query_snapshot`).

**The cost of a refresh grows with the number of logs.** It walks every root, reads only the directories that changed since the last one (`stored_list`), and compares each file's metadata with the stored one. It opens a file that differs, that an earlier parser read, or whose reading was cut off. The metadata is taken before the log is read, so what is written meanwhile is read next time.

**What did not change keeps its rows and event IDs**, on which cursors depend. A log that only grew, in the same file, goes on after its last record, once its first and its last indexed record are found unchanged. Any other changed log is compared by digests, and rows are replaced from the first record that differs (`record_comparison`). Not seen: an edit in place between the first and the last indexed record of a log that also grew, which no agent here makes.

**A stop loses nothing.** A transaction holds the rows together with the file's position and the parser's state, so the next refresh goes on there, and answers are `stale` until the end is reached. There are two exceptions. A comparison of digests writes nothing and starts again, so a log too large to digest within a query's budget needs `sessidx index`. And the budget is checked between steps, so one filesystem call or one SQLite operation can run past it.

**Absent is not the same as unreadable.** A file that was deleted from a root that is there loses its rows, unless a pack holds it. A missing root that had files keeps its rows and leaves answers stale; a default root that never had any does not matter, but one named with `--root` or by `--agent` does. A root, directory, or file that cannot be read keeps its rows and has the same effect (`root_unchecked`); after a replacement a file has no rows to keep until it can be opened. A refresh records what it saw of each root, and what an answer says of it is derived for what the command asked (the `source_*` rules).

**The index gets slow without `sessidx index`.** One transaction for each file scatters the pages of every table, and cold reads then wait for the disk. `index` compacts once more than half of the records were written since the last time (`index_compaction`), and gathers the statistics that SQLite plans joins with (`planner_statistics`). Queries never do, because it takes too long and locks them out.

## Reading

**No record is printed that is not the one indexed.** What `show` and `grep` read from a log or a pack must have the digest in the index. One that was replaced, cut, or moved is unavailable, and the answer is incomplete (`grep_source_check`).

**`search`** walks every match of a term in the whole history before filters apply, so its work grows with how often the terms occur, and a filter does not shorten it. It groups eligible hits by session before ranking. Within the snapshot, the lowest transcript key identifies the group even if that transcript supplies no hit. Records keep their own paths and line numbers. It returns one page and no cursor, because appended records change the scores and two rankings must not mix (`search_matched_sessions`). Sessions that hold the terms only across several texts are looked for last, and only when the others are fewer than `--limit`, with part of the time kept back for reading the page (`search_across`).

**`grep`** reads ahead with several threads, but one thread hands out the hits in transcript and line order (`grep_traversal`), so a page can go on from a cursor. Later pages end where the first would have, but show records as they are now. A cursor stays valid until a transcript still to be read is deleted or cut below that end, or the index is rebuilt (`cursor_bound`).

**`show`** prints messages and calls from the index and reads the log only for whole records and whole tool outputs. Its pages go on from a line; only a page inside one record needs a cursor (`show_cursor`).

`search` and `grep` leave out `sessidx` calls that have no result yet, so that a lookup does not find itself.

## Archive

A record keeps its name, the path the agent wrote it to and its line, wherever its bytes are. A transcript therefore keeps its one row when its original is gone. The agent's own file wins while it is there, then the copy in the pack that was sealed last (`packed_log`).

**A v1 pack is a pax `tar` in independent, checksummed zstd frames.** The last data frame holds [`sessidx-manifest.json`](cli.md#what-a-pack-holds) on its own. A zstd seek table follows with compressed and decoded lengths and no optional checksum column. The reader accepts windows up to 128 MiB and decoded frames up to 1 GiB. It locates members by their 64-bit offsets in the decoded stream, independent of the writer's choice of frame boundaries (`archive_earlier`).

**A sealed pack is never changed.** The writer checks each transcript line against the original as it goes (`archive_proof`), then reads the new pack back. Before sealing it, the writer compares each new member's original digest with the file at its path and checks the length and modification time of every file read for the pack. It rebuilds the pack without sessions that fail either check. A final check of lengths and times covers even files already held in earlier packs (`archive_changed_original`). It can miss a rewrite that preserves both after the digest check.

**The reasoning that a pack leaves out moves the records behind it.** When the original is gone and the pack's copy was made of the very file that was indexed, only places and digests change in the index, and events keep their rows and IDs (`packed_places`). Any other copy is compared as a changed log.

**Reading a record requires decoding every frame it spans.** The current writer keeps each transcript line in one frame. In earlier packs a line can cross a boundary, so `grep` may decode a frame again and need another page to finish the scan (`packed_frames`).

An ordinary refresh lists pack names without opening settled packs. Before indexing logs at saved offsets, it checks the digest of the manifest frame and its decoded offset on the file it will read (`pack_replaced`).

## Privacy and limits

The database, `~/.cache/sessidx/index.db`, holds redacted copies of messages, tool inputs, and shell arguments, the start of each tool output, exact source paths, and session IDs. From a shell log it holds the command and subcommand words a person typed, with their day, exit status, and kind of directory. The archive holds the logs unredacted; `archive` prints paths, sizes, and session IDs but no text from them. Both are created readable only by you; keep them as private as the logs, because redaction can miss a secret. Sessidx makes no network connections and never writes to a log. Deleting `~/.cache/sessidx` removes everything Sessidx stored except the archive.

**Text is redacted once, before it is stored**, and `show`, `grep`, and `memory` redact what they read from files in the same way. What comes from the index is printed as stored. The type of a field decides its treatment (`stored_strings`):

- Bodies, tool inputs, and shell arguments first lose what a context marks as a credential: a private-key block, a `Bearer` value, a known token prefix, a cookie header, or a value whose name's last meaningful word is a credential word (`credential_name`). Then each remaining run of 16 or more characters with high entropy is removed. Paths, email addresses, and runs made of identifier parts stay, because lookups need them.
- Labels and identities, such as session IDs, directories, models, and tools, lose only what a context marks, because they are the filters and groups of lookups. So do JSON keys and values named as identifiers, such as `request_id`.
- A value cut out of a text into its own column is stored only when redaction leaves it unchanged.
- Source paths are stored exactly, so that callers can open them.

These secrets can survive:

- An unmarked secret that looks like an identifier: pure hexadecimal, a UUID, an absolute path, or a run of words and digit groups. A random value made only of letters is taken for one; of uniformly sampled alphanumeric values that is about 6% at 16 characters and 0.36% at 32, before those with trailing digits.
- An unmarked secret shorter than 16 characters or with low entropy, and one with non-ASCII characters.
- A credential whose name's last meaningful word is another, such as `pass`, `password_for_db`, `session`, or `sid`, unless it stands in a cookie header or another credential context.
- A secret split across JSON fields, since each value is judged alone.
- A secret in a label, a session ID, or a path.

**OpenCode's database also holds login tables.** Sessidx clones it into a private directory beside the index, on the same APFS volume, removes that before it reads a session row, and lets the connection read only the columns its adapter lists (`clone_private`). If the process is killed while it clones, the copy can stay until the next refresh of that source (`clone_leftover`). If a writer that uses `synchronous=FULL` is killed during a commit while another connection stays open, a clone, which rebuilds the WAL's index, can show a transaction that the original never commits; with `synchronous=NORMAL`, which OpenCode uses, this was not observed.

## Counting and attribution

**Copies.** `canonical` marks one event for each agent, native ID, and kind, and does nothing else. An event without a native ID is its own, and equal text is never taken for a copy, so retries stay separate. The copy in the transcript that began first counts as the first; where timestamps are missing or equal, that choice is stable but may be wrong. Claude Code writes one reply as several records with one message ID, so each text of a reply is a message of its own, identified by the message ID and the text.

**Parents.** Only a parent that the agent recorded is kept. A session that another agent started in a terminal of its own is a main session with no link to its launcher. Session kind comes only from native evidence and is otherwise unknown (`session_kind`). Pi's branches are not reconstructed.

**Models** come from the record that states one and are carried forward to records that do not. Claude's `<synthetic>` stands on its own reply and is not carried forward.

**Who wrote a text.** `synthetic = 1` says that the record shows that the agent's own program put a text into the user's role, such as a reminder or a context block. It says nothing about who wrote the rest. A message from another agent has its own kind, `communication`. Text that a person may have typed is `role = 'user' AND synthetic = 0 AND session_kind = 'main'`, and even that can come from a program, through `claude -p`, `codex exec`, or an SDK. A subagent's task is not marked; its `session_kind` tells it apart. Pi records give no sign, so there `synthetic = 0` says nothing.

**Outcomes** come only from evidence: an exit code, an agent's error or status field, or, for Codex, the forms its output takes. A nonzero exit code decides the call also where the agent reports success. Failed evidence wins when several results answer one call, and a call without evidence is unknown, not successful. So `failed` is the verdict on a whole call. In a compound command nothing says which command set the status, and an expected status such as `rg`'s 1 for no match can count as a failure.

**Denials.** A result with several denials counts once in `count` and has a row for each in `denials`. A call can count as failed while its result counts as denied. The reason comes from a marker the guard wrote (`reason_marker`), or from a table of past guard sentences that gains no rows (`legacy_guard_sentences`), and is otherwise `unknown`.

**Two ways to the same count.** `count` and `doctor` read sums that the writer keeps, and `count` reads events only at the edges of a window. They must equal the same counts written over the views (`count_view_parity`).

What an agent never writes is listed in its adapter's `not_recorded`, and an answer that read it says so, so that unknown is not taken for zero (`not_recorded`).

Results of the single items of a batch, whole tool outputs, and failures that only the wording of an output reports are not in the index. A question about them needs the raw records, through `grep` or `show`.

## Shell command sites

A site is syntax. It says that a command stands in a call's command line, also in a branch that was not taken, and not that it ran. Aliases, `env` and `command` wrappers, quoted `sh -c` strings, and programs named by a variable are not resolved. Neither are commands inside parameter or arithmetic expansions. What the parser refuses, a source above 256 KiB, and what is nested too deeply is unparsed. So name these limits and `unparsed_calls` beside any claim about how often a program is used.

Codex's code mode wraps commands in JavaScript. Only literal `cmd` fields of direct `tools.exec_command` calls are taken, and the script is never evaluated. A wrapper that names a shell tool but gives no site is one unparsed site. A site found this way does not show that the script is valid.
