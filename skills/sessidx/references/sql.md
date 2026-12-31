# Questions for `sessidx sql`

`sessidx sql 'SELECT …'` refreshes the index as the other commands do, then runs one read-only `SELECT` or `WITH`. A query fails above 10,000 rows or two seconds instead of returning a part, and its output is not paged, so your shell may show only the start. Aggregate in SQL, and select `substr(text, 1, 300)` rather than `text`. When a query takes too long, follow the causes that its error names and keep the time window that the question asks for.

## Reading the result

One JSON object per row stands between two status lines.

- `complete` and `stale` are about the index, not about your `LIMIT`. When a refresh did not reach every log, `refresh` says what to do.
- `not_recorded` names the agents that never write a relation or a column that the query read: their zero, NULL or missing group means not recorded, not none.

## Relations

| Relation | One row is | Columns of its own |
| --- | --- | --- |
| `sessions` | a transcript: a session as stored in one file | `agent`, `session_id`, `parent_session_id`, `session_kind`, `transcript_id`, `path`, `cwd`, `started_at`, `min_ts`, `max_ts`, `archived` |
| `events` | a message, a tool call or a tool result | `id`, `ordinal`, `role`, `synthetic`, `kind`, `tool`, `ok`, `ok_source`, `exit_code`, `call_event_id`, `text`, `text_truncated`, `canonical` |
| `commands` | a command in a shell call, by its syntax | `event_id`, `site`, `program`, `argv_json`, `ok`, `canonical` |
| `denials` | a tool result that says the call was denied | `event_id`, `call_event_id`, `source`, `class`, `producer`, `reason_id`, `ok`, `canonical` |
| `requests` | a model request that states its usage | `request_id`, `route`, `route_source`, `uncached_input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cache_write_5m_tokens`, `cache_write_1h_tokens`, `output_tokens`, `reasoning_tokens` |
| `request_passes` | a pass of a request | `pass`, `kind`, and the columns of `requests` |
| `request_errors` | a record that says a request failed | `source`, `http_status`, `code`, `retry_attempt`, `route`, `route_source` |
| `compactions` | a context compaction | `trigger`, `tokens_before`, `tokens_after`, `request_id` |
| `typed_commands` | a command a person typed in a shell | `line_no`, `day`, `command`, `subcommand`, `exit_code`, `dir` |

All but `sessions` and `typed_commands` also have `agent`, `session_id`, `session_kind`, `transcript_id`, `path`, `cwd`, `line_no`, `ts` and `model`, so join `sessions` for `parent_session_id`, transcript times or `archived`.

Times are UTC text such as `2026-12-01T09:30:00.000Z`; `ts >= '2026-12-01'` and `ts >= date('now', '-7 days')` compare as they read.

## Sessions

- Join by `transcript_id` and write a reference as `path || ':' || line_no`. Each transcript numbers its own lines.
- To [count conversations](#words), group by `agent`, `session_id` and `parent_session_id`. One conversation can span transcripts, and different parents can reuse an ID. Group an empty ID by `transcript_id` instead.
- `cwd` is where the transcript started. `max_ts` is its latest indexed record, not proof that the session ended.
- `archived = 1` means that the file at `path` is gone. `sessidx show` and `sessidx grep` still read the log.
- `canonical = 1` leaves out history that a fork copied. Use it across sessions and in counts, not when you read one transcript, whose agent saw the copy.

## Messages and tools

- `kind` is `message`, `tool_call`, `tool_result`, `communication` (a message from another agent, whose `role` is `unknown`), or, rarely, `server_tool_call`, `server_tool_result` or `tool_output`.
- What a person may have typed is `kind = 'message' AND role = 'user' AND synthetic = 0 AND session_kind = 'main'`; a program that drives the agent, such as `claude -p`, writes the same. `synthetic = 1` is text that the agent's own program put into the user's role.
- `text` holds messages and tool inputs whole and at most the first 2 KiB of a tool output; `text_truncated = 1` marks a cut one, which `sessidx show SESSION:LINE` prints whole.
- Join a call `c` to its results `r` with `c.id = r.call_event_id`. `exit_code` stands on the result. `tool`, the agent's own name for the tool, stands on the call and is NULL on most agents' results; list the names before you filter by one.
- `ok` of a `tool_call` is the outcome of its results, NULL when unknown. The result has an `ok` too, so name the `kind` when you count failures.

## Shell commands

- `commands` has the shell commands of every agent. Its `event_id` is the call, an `events.id`, and its `ok` is that of the whole call. A row does not prove that the command ran: read the call's result.
- `argv_json` holds the words as typed, with their quotes, the program first. Options can precede a subcommand, as in `git -C DIR commit`, so find it with `json_each`, as in the example of commits below, and not at `$[1]`.
- Count calls with `count(DISTINCT event_id)`. Count commands without the rows whose `argv_json` is `[]`, which mark syntax that did not parse.

## Denials and requests

- `denials.event_id` is the result and `call_event_id` the call. `source = 'user_rejected'` means that the call stopped at a permission prompt, also where nobody could answer it: never report it as a person's refusal.
- `denials.producer` is NULL when no marker named one. A row with a known `reason_id` and NULL `producer` was inferred from older wording of agent-guard, so for all of agent-guard's write `producer = 'agent-guard' OR (producer IS NULL AND reason_id <> 'unknown')`.
- `requests.route` is what the record says of where the request went, not how it was billed.
- `request_errors` are reports, not a part of `requests`, and each agent records other failures, so compute no error rate from them and do not compare agents by them.

## Words

Count conversations with a matching event, by agent.

```sh
sessidx sql "SELECT agent, count(*) AS sessions FROM (SELECT s.agent FROM events e JOIN sessions s USING (transcript_id) WHERE e.id IN (SELECT rowid FROM fts WHERE fts MATCH fts_query('\"connection refused\" OR ECONNREFUSED')) GROUP BY s.agent, s.session_id, s.parent_session_id, CASE WHEN s.session_id = '' THEN s.transcript_id END) GROUP BY agent"
```

`fts_query` reads terms as `search` does, with `OR`, parentheses and quoted phrases, but an event matches only when its own text holds every term. Do not write the MATCH string yourself: unspaced Chinese in one matches nothing and the result still says `complete`. It matches whole words, so `deny` does not find `denied`, and it covers what `search` covers, without injected text. `fts.text` is NULL: read `events.text`.

`text LIKE` finds a substring but reads every text that the other conditions leave. Use it within one `transcript_id`, or within a `ts` window on what a person may have typed.

A query over text also matches your own running call, which `search` leaves out. Leave it out only by a session ID you know is yours.

## Examples

What a person asked in a project in the last seven days:

```sh
sessidx sql "SELECT path || ':' || line_no AS ref, ts, substr(text, 1, 300) AS text FROM events WHERE kind = 'message' AND role = 'user' AND synthetic = 0 AND session_kind = 'main' AND canonical = 1 AND cwd = '/Users/me/Code/acme' AND ts >= date('now', '-7 days') ORDER BY ts LIMIT 50"
```

The commits that agents made there:

```sh
sessidx sql "SELECT path || ':' || line_no AS ref, ts, ok, argv_json FROM commands WHERE program = 'git' AND canonical = 1 AND cwd = '/Users/me/Code/acme' AND EXISTS (SELECT 1 FROM json_each(argv_json) WHERE value = 'commit') ORDER BY ts DESC LIMIT 20"
```

For failed calls across a session, pass its whole, unambiguous ID. Order by time because each transcript numbers its own lines.

```sh
sessidx sql --bind-session SESSION "SELECT path || ':' || line_no AS ref, tool, substr(text, 1, 200) AS input FROM events WHERE session_id = :session_id AND kind = 'tool_call' AND ok = 0 ORDER BY ts, path, line_no, ordinal LIMIT 50"
```

For one transcript, pass its path or `PATH:LINE` to `--bind-session` and use `WHERE transcript_id = :transcript_id`. With that filter, an ID naming several transcripts fails and lists their paths. `session_id = :session_id` matches every use of that ID across agents and parents, even when you bind a path or a `codex://threads/` link.
