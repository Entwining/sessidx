# Sessidx

Sessidx indexes local Claude Code, Codex, Pi, Antigravity CLI, GitHub Copilot CLI, and OpenCode 2 sessions, and a log of the commands a person types in a shell, into SQLite for two uses: lookup (find the session where something happened, the context behind a commit, a past failure) and retrospective counting by agent, model, role, and week with honest denominators. It replaces grepping gigabytes of logs per question and rewriting a throwaway parser per retrospective.

The caller is almost always an agent with a shell, on the machine that wrote the logs, and it learns Sessidx from the [`sessidx` skill](skills/sessidx/SKILL.md) alone. Over three weeks on the maintainer's two Macs agents made about 5,700 calls, 65% of them `sql`, the rest `search`, `show`, and `grep`, and under 1% `count`. So the relations `sql` reads are the interface used most, a call the agent makes on its own costs it a model turn that takes longer than any query here, while several calls in one shell command cost one, and agents pipe results through `jq` and often keep only the first lines.

## Judging a change

- **Start from that caller.** What matters is what an agent can observe: a wrong answer, a result that passes for complete, a secret in the output, a wait, an extra call, an error that does not say what to do next. Count the calls a question takes, not only the time one call takes.
- **Ship what is reasonable and useful in real use.** A reproduced defect or a claim nobody measured holds a change back; a risk that could exist does not. A gain every call pays for is worth taking when it is found, without waiting for a budget to be exceeded.
- **Sort a concern by whether the logs agents write and the calls agents make can produce it.** Agents append to logs and compress, archive, or move a finished file. OpenCode 2 updates records in SQLite and can undo turns. The index can always be rebuilt from these sources. Skip a condition only a constructed input reaches, unless covering it is small, and say in the rule what stays uncovered.
- **Improve what every query uses before adding a shape for one query.** Correct plans, relations an agent reads without guessing, honest status, and errors that name the cause serve questions nobody predicted. Add a verb or flag where a real lookup failed without it or where the SQL workaround loses selector safety, bounded paging, or honest completeness.
- **Fix the cause where it is owned.** A second code path kept equal to the first by a test, a case for one log, or a raised limit leaves the cause in place. A schema or parser version bump costs users one reindex, which is cheap next to keeping a worse design.
- **Measure on the real logs.** A claim about a lookup result, a count, database size, or speed is unverified until it is measured with a build into a scratch database from the real roots. A design that held up in a database or search engine is worth borrowing and citing in the rule's `docs/formats.md` row, and its reputation elsewhere is not evidence here.
- **Performance has two invariants and no fixed number.** A query's work follows its answer, not the size of the history, which a work test on a large synthetic history holds on any machine. And a limit that ends a query leaves the caller a partial result with its continuation, or the cause. Change a time budget or release target only with a measurement, never to make a slow path pass.
- **Earlier decisions are evidence, not fences.** [`docs/decisions.md`](docs/decisions.md) records what was chosen, what it rejected, and the figures. Read the entries for the area you are changing: several rejected designs look attractive again, such as trigram tokenization, memory-mapped reads, a `commands(program, event_id)` index, event bodies joined into `events`, a batch mode, and learning a guard's wording. A new measurement or a real failing case reopens an entry, and the change rewrites it.

## Never

- Write to a source, or open a network connection.
- Store or print log text that has not passed redaction. The one exception is `sessidx archive`, which stores the logs unredacted in its own directory and prints none of their text. Reading an agent's SQLite database through a private APFS clone, removed before its first row is read, is reading.
- Let a result pass for complete when it is not: every result states `complete` and `stale`, an error carries its recovery instruction, and nothing an agent needs exists only on stderr or in the exit code.
- Let a query wait without bound, or need a daemon, a config file, an environment variable, or a manual step on the ordinary path.
- Report a count whose parts do not add up to the population it names.
- Put real log content in the repository, a pull request, or an issue.

## Where things are owned

| File | Owns |
| --- | --- |
| `README.md` | For a person who followed a link and has no task yet, and an agent finding out what Sessidx can do: what it is and how to install it on the first screen, then a few sentences for each capability with few links, each to the file that owns the details, and the limits. Command output is folded |
| `docs/install.md` | The installation an agent follows from start to finish, upgrades, history retention, source builds, other ways to install the skill, and uninstalling |
| `docs/cli.md` | Commands, output records, the relations `sql` reads, exit codes, and refresh: the contract callers rely on |
| `--help` text (`src/main.rs`, `query::Filters`) | What each option means |
| `skills/sessidx/SKILL.md` | When an agent should use Sessidx, and how it finds and reads a session |
| `skills/sessidx/references/` | What an agent reads before its first `sql` or count; `sessidx skill show sql` and `counting` print them |
| `docs/design.md` | Storage, refresh, privacy, counting units, and known limits as they currently work |
| `docs/formats.md` | One row per normalization rule with its fixture and regression test; the only place a rule's reason lives |
| `docs/decisions.md` | Choices made with their evidence and rejected alternatives, what is not planned, and how speed is measured |
| This file | Purpose, how to judge a change, what never happens, the roadmap, workflow, and environment traps |

Change the owner, not a copy. A CLI contract change, which includes renaming or removing a relation or column `sql` reads, changes the skill in the same commit. A rule, whether it normalizes a record or fixes what a page, a limit, or an error says, needs a `docs/formats.md` row and a fixture whose test fails when the rule is removed. Put a rule in the strongest mechanism that can hold it: a type, then a lint, then a test or CI check, and prose only for what none of them can enforce.

## Roadmap

Nothing is scheduled. Open, in the order real use suggests:

- How many calls a lookup takes to reach its evidence, and which result left the agent without a next step. Nothing measures it yet; 46% of the transcripts that used Sessidx in those three weeks made ten or more calls.
- A refresh that does not walk every session root when nothing changed. Discovery is parallel and `files` is read in one scan; the walk itself still grows with history, and change notifications can drop events, so they would keep the walk as a second path.
- Waiting for a count or lookup that needs them: Codex rate-limit snapshots, a `count usage --by route` grouping, and Claude Code workflow run files.

## Workflow

- **Public repository, private logs.** Never copy real log content into the repository, fixtures, tests, docs, commit messages, pull requests, or issues: that includes session IDs, paths, project names, and quoted fragments. Fixtures are synthetic records shaped like an observed variant; cite real evidence outside the repository by `path:line` and its kind. Before pushing or opening a pull request run `cargo run --example leaks`, with `--file` for the pull request description; it finds this machine's session IDs and home path, and no other real content.
- **Never point a development build at the default database** `~/.cache/sessidx/index.db`. Pass `--db` with a scratch path and at least one `--root SOURCE=PATH`: `--db` does not move the session roots, so without `--root` a scratch database still indexes the real logs, and an explicit root replaces every default.
- **Corpus scans** read only the session roots, with `rg -j 2` or at most two concurrent readers.
- **Checks before a commit**: `cargo fmt`, then `cargo deny --locked check`, `cargo fmt --check`, `CARGO_BUILD_WARNINGS=deny cargo clippy --all-targets --locked`, and `cargo nextest run --locked`; a workflow change also needs `actionlint`. Pull requests run these on Linux, and only a release tag runs the tests on macOS, the one platform Sessidx ships for, so run them on a Mac. Integration tests are one `tests/it` binary with a module per behavior. On a shared Mac, stagger builds, test runs and measurements across worktrees.
- **Mutation tests** run on each pull request with `cargo mutants --in-diff` and `cargo-nextest`. Use the diff against the PR's base branch, including in a stack. Check the local selection with `--list`. After a fix, rerun the misses and any other mutants the code or test changes affect. If you filtered the tests, check a miss against the full suite for that mutant before adding an assertion or exclusion. A missed mutant that would give an agent a wrong answer needs an assertion. One that only changes how much work is done, or that needs a condition these logs do not produce, goes into `.cargo/mutants.toml` with its reason, or shows code that can be deleted. String and regex literals are not mutated, so a rule written as a pattern is protected only when removing or widening each part by hand fails a test.
- **Versions**: a change to how records become rows raises one number, which `check.yml` enforces against the last release: the adapter's `VERSION` when only its file changes rows, or the shared `PARSER_VERSION` when a shared parser source does. A change to tables or triggers raises `SCHEMA_VERSION`, copies `schema.sql` to `tests/fixtures/schema-vN.sql`, and needs release notes telling users to run `sessidx index`. It rises once per release, compared with the last release and not with the last commit. Views and indexes change without a version; release notes for a changed index tell users to run `sessidx index`.
- **Query plans** are checked with the bundled SQLite through `EXPLAIN QUERY PLAN` in a test, because the system `sqlite3` plans some of these queries differently.
- **Speed and memory** are measured with the `measure` example, whose module documentation gives the command; `docs/decisions.md` says how to read its report. Compare a figure only with one from the same run on the same machine, and report the chip and transcript count.
- **Pull requests and issues** outlive the conversation. When one is merged, closed, or superseded, here or in `Entwining/homebrew-tap`, its title and description say what was finally done, and a claim found wrong later is corrected on the page.
- **Merging**: Keep one commit per pull request, since its message becomes the squash commit's; work that needs several commits goes into separate or stacked pull requests.
- **The skill ships from `main`, the binary from a release.** Claude Code and Codex install the skill through `.claude-plugin/marketplace.json`, which Codex reads natively, so there is no `.codex-plugin/` manifest, and Pi from `skills/`, so release a CLI contract change right after it merges, and have the release notes tell Claude Code users to run `claude plugin update sessidx@entwining`.
- **Releases are tag-driven**: bump `version` in `Cargo.toml`, add `docs/releases/VERSION.md`, and push a signed `vVERSION` tag. The workflow reruns the checks, runs the tests on macOS, creates the GitHub Release, and notifies the [Homebrew tap](https://github.com/Entwining/homebrew-tap#upstream-contract), which owns formula pull requests and bottles. The formula installs what `make build` stages; a change to `make build`'s interface or tools also needs a tap pull request that builds the version the formula currently pins: add a build dependency before the release that needs it, and remove one after.
- **Dependencies**: before changing `.github/renovate.json` or how an update is grouped, delayed, or merged, read `gh repo read-file skills/renovate/SKILL.md -R Entwining/renovate-config` in full.

## Environment traps

- macOS has no `timeout`; use `perl -e 'alarm shift; exec @ARGV' SECONDS COMMAND`.
- Agent sandboxes break measurement tools: inside the Codex sandbox nested `sandbox-exec` exits 71 and `/usr/bin/time -l` fails, and inside the Claude Code sandbox `samply` fails with `Unknown(1100)`. Run memory, timing, and profiling measurements from an ordinary shell.
- Do not measure a database made by rewriting an APFS clone (`cp -c`) in place: copy-on-write scatters the rewritten blocks. A clone that is only read is a fair cold copy.
- A read-only sandbox cannot open the live WAL database normally; `sqlite3 "file:$HOME/.cache/sessidx/index.db?immutable=1"` reads it, possibly as a stale snapshot.
