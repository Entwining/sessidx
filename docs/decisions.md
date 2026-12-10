# Decisions

Choices that were argued and measured, each with what it rejected, so that a later change does not undo one by accident. An entry records evidence and is not a prohibition: a new measurement or a real lookup or count that fails reopens it, and general reputation does not. Read the entries for an area before changing it, and when a change overturns one, rewrite the entry in the same commit.

## Language and sources

- **Rust.** Go was proposed for its shell parser's maturity. On the maintainer's real commands `brush-parser` matched it. Brush stays pinned exactly.
- **Raw logs are the source of truth and are never written.** The index is derived and can always be rebuilt with `index --full`.

## Redaction and stored text

- **Redacted text is stored.** The alternative, storing no text, was rejected by the user. Redaction leans toward recall, but identifiers are lookup keys and must stay searchable: paths and `path:line` locators, session and thread IDs, hexadecimal runs, UUIDs, timestamps, and code identifiers such as `tools.exec_command`. A secret in one of those shapes is caught only by credential context. A change to the run pattern or its exemptions can silently redact hundreds of thousands of identifiers, so count redactions on a real-text sample before and after, by shape, without printing values. A value parsed out of log text into its own column, such as a reason marker's producer and reason, is stored only when redaction leaves it unchanged, so no column holds what the stored text lost.
- **Tool outputs are pointers plus their first 2 KiB in full-text search.** On held-out "find the session where this error happened" cases, `search` found all 42 with the prefix and none without it; the only fallback, `grep` narrowed to an agent and month, found 14 and completed 3 within its deadline. The prefix costs about a quarter of the database and some ranking noise when output text outranks a message. Full outputs would multiply size and secret exposure; the rest is reached by `grep` or `show`.
- **Chinese text is matched as phrases over a character-spaced copy** in FTS5 `unicode61`. Trigram tokenization was rejected because queries under three characters fall back to a full scan.

## Parsing and sessions

- **Codex code-mode commands are taken only from `cmd` string literals** in the wrapper source; nothing evaluates JavaScript (user decision). Anything else in a wrapper that references a shell tool stays one unparsed site, so it is counted in `unparsed_calls` instead of disappearing from `count commands`.
- **Records no rule reads are passed over, not classified** (`context_pointers` in `docs/formats.md`). Sessidx does not detect or report record types it does not read: a list of the types known to be metadata made every new Claude Code type a parser release that changed no answer. A type becomes a rule when a lookup or count fails without it.
- **A transcript file is one session, identified by its own header or name.** Copied history carries other sessions' IDs: taking the last one misattributed 201 Codex subagent threads to their parents, and taking a Claude main transcript's first record can name the session it resumed. A separate transcripts table was considered and dropped because transcripts and sessions are one to one apart from a few shared IDs, which selectors refuse with their paths.
- **A session another agent launched is linked only by an ID a producer records.** `parent_id` and `session_kind` come from the agent's own parent fields, so a Claude Code, Codex, or Pi session that another agent starts in a terminal of its own is `main`, and no link is inferred from time, directory, process, or matching prompt text. The launcher knows the launch happened, so it owns any marker; Sessidx reads one, in a relation of its own rather than `parent_id`, once a lookup or count fails without it.
- **Guards declare their denial reasons; Sessidx does not learn their wording.** A reason comes from the agent's own structured fields or from a producer-neutral reason marker read the same way for every producer (#56). The table of the maintainer's past guard sentences is frozen: a sentence or a producer-specific case added for a new guard, agent-guard included, ties Sessidx releases to that guard's wording and still leaves every other guard `unknown`. Structured hook fields cannot carry the reason, because Claude Code drops unknown fields, Codex fails the hook on one and runs the command, and Pi passes only a block flag and reason.

## Storage and query plans

- **Facts that depend on other rows, and the sums counts report, are stored by the writer**, not derived per query: whether an event is the first copy of its native event, a tool call's outcome, and `daily_counts`, the per-transcript, per-day sums behind `count` and `doctor`. Derived per query the first two were nine tenths of a whole-history scan, 1.5 s warm over `call_outcomes`; stored, 0.2 s. Summed per day, a whole-history count reads 68,717 rows instead of 2.2 million events. The writer keeps them equal to their definitions after every commit (`derived_facts` and `daily_counts` in `docs/formats.md`) and reads only the keys a transaction touched (`derived_work`), and a change to a definition changes its maintenance in `src/store/derived.rs` or `src/store/rollups.rs` and that test's reference query together.
- **No memory-mapped reads and no `commands(program, event_id)` index.** A SIGBUS from a mapped page would end a command without its `end` record, and the probe `PRAGMA mmap_size` sped up is now a column the writer stores; revive it only if those columns go. The index made `count denials --program` take 346 s, because the planner switched driving tables.
- **Event bodies stay out of the event row** and the `events` view reads them only through subqueries. Joined in, they made every whole-history aggregate read about half the database. Storing role, kind, model, and labels inline instead of interned costs about 6% of the database and removes the `strings` table agents joined by hand.
- **No database size target.** Remove waste that does not reduce function and report the measured size.

## Refresh

- **Refresh happens on query within a two-second budget.** There is no daemon or LaunchAgent. Never raise the budget to hide a slow path, and never let a query wait without bound on the writer lock: a wedged refresh that holds the lock blocks every later query. Deleting the rows of vanished transcripts counts against the budget too, after new records.

## Counting

- **Counts name what they count and partition their population**, as `calls` = `failed` + `succeeded` + `outcome_unknown`, and name what lies outside it apart. A generic numerator, denominator, and unclassified once mixed parts inside the denominator with parts outside it, in different units per metric. Shell command sites are static syntax and never prove execution. Inherited history is deduplicated only by native IDs, never by identical text.
- **The Claude Code, Codex, or Pi dimension is `agent`.** Schema 6 renamed it from `harness`, a coined term the user rejected; agentsview, cass, and ccusage call it `agent`, and the vendors describe these products as coding agents.

## The CLI

- **Agents compose lookups in their own shell.** Each command's JSON Lines compose with the caller's shell, `jq`, and read-only `sql`, so Sessidx embeds no script runtime and adds no batch mode or query language. On the maintainer's logs, 1,698 of 4,043 shell calls that ran `sessidx` also ran `jq` and 406 looped over it with `for`, while Codex's `js` tool named `sessidx` in 5 of 12,983 calls and Pi's `codemode` in 19 of 3,443. Given both packaged verbs and `sql`, agents chose `sql` for 65% of calls. A loop of lookups pays each one's refresh, which is the refresh's cost to lower. Reopen this for a real lookup that these cannot complete, not for refresh cost.
- **Extended only with the real case that fails:** `show`'s continuation inside a record larger than a page (`part` and `cut`), `search`'s frozen order of its first 100 ranked sessions, and the code-mode `cmd` literal rule under Parsing and sessions. Each was built for a failure seen in real use, and extending one for a shape no real log has shown adds a path nothing uses. Change one with the failing case as its fixture. Redaction follows the same rule: add or widen a pattern or exemption only with the by-shape redaction counts under Redaction and stored text.
- Ranked lookup (`search`) and exhaustive matching (`grep`) are different contracts and stay different verbs; ranked results are grouped by session.
- Nothing an agent needs exists only on stderr or only in the exit code: the final `end` record carries completeness, staleness, the cursor, and any error with its recovery instruction. A lookup page also states its status first in `begin`, because agents keep a lookup's first lines more often than its last (`page_status` in `docs/formats.md`); removing it as a duplicate of `end` brings that loss back.
- Enumerated values are validated and have no aliases: an evaluator once passed `claude_code`, got an empty result, and lost four tasks.
- The relations `docs/cli.md` lists for `sql` are a contract like the verbs' records: renaming or removing a relation or column breaks queries agents already write, so it is a CLI contract change with a skill change and release notes, whether or not the tables changed.
- Add a verb or flag only for a lookup that failed without it, or where the SQL workaround drops single-call selector safety, bounded paging, or honest completeness (`show --messages` covers sequential conversation reads without raw/zstd decoding); arbitrary filtering, ordering, and aggregation stay in read-only `sql`.

- **A packaged query serves the questions its author predicted.** Denial questions went through `sql` 87 times in three weeks of the maintainer's logs and through `count denials` 9, because its groupings do not include a denial's rule. A failure that does not name its cause sends the agent to a different question: one `sql` query that hit its limit on a time filter was rewritten with an event ID bound and then reported on another window.

## Configuration and code shape

- **No production switches.** No config file, environment variables, or feature toggles.
- **Length is a review signal; only a function has a limit.** Clippy's `too_many_lines` (`Cargo.toml` `[lints]`) fails a function whose lines of code pass its threshold; blank and comment lines are not counted, so deleting them satisfies nothing. An `#[expect]` names what keeps the function whole. Tests are exempt, as `allow-unwrap-in-tests` exempts them from `unwrap_used`: a scenario reads as one fixture, its calls, and its assertions. No lint measures a file or module, so none is limited: split a file where its behavior separates, as the module system does, and read a file past a few hundred lines for that seam instead of cutting it at a count.

## Not planned

Each until a real lookup or count fails without it.

- Semantic search: one of thirteen lookup misses was a wording mismatch; the others came from unindexed data, redaction, ranking, or evaluation-setup errors.
- Indexing agent memory files: what an agent writes through its file tools is already in the logs, and the miss that prompted the idea was an agent that did not look.
- An MCP server, a TUI, cost accounting, loaded-instruction attribution, and Pi branch reconstruction.

## Measuring

- Passing `cargo test` is not real-corpus acceptance, and the repository holds no real-corpus gate because one would reference private sessions. A claim about real logs, such as a lookup result, a count, database size, or speed, stays unverified until it is measured with a full build into a scratch `--db` from the real roots. The release targets are warm lookup p95 within 2 s and indexing RSS within 512 MiB, measured on an otherwise idle machine; a contended run is not a measurement. Measure speed and memory with the `measure` example (`examples/measure/main.rs`, whose module documentation gives the command and the report's fields), not with a timing script of your own: it replays each verb's most recent invocations that the index itself recorded with a tool result, one per transcript, and warm lookup p95 is its `warm` p95 for `search`, `show`, and `sql` over every run, deadline failures included, and for `grep` its `p95_seconds_within_budget`. A `grep` deadline ends a page rather than failing it, and starts after the refresh, so a page it ends takes the refresh plus two seconds at any scan speed. So that a binary cannot pass by sending more runs to the deadline, compare `grep`'s `past_budget` and `past_budget_bytes_per_second` with the baseline's in the same run: more such runs, or fewer bytes per second, is a regression unless its pages return more. The maintainer's machines hold different histories, so compare a figure only with one measured in the same run on the same machine, and report it with that machine's chip and transcript count.
- Check a query plan with the bundled SQLite, through `EXPLAIN QUERY PLAN` in a test as `tests/it/lookup.rs` does: the system `sqlite3` and Python planned some of these queries differently. A plan or work test of an `UPDATE … FROM` needs a row that changes, because SQLite scanned `event_rows` only then.
