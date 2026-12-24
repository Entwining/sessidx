# Questions for `sessidx sql`

`sessidx sql 'SELECT …'` refreshes the index as the other commands do, then runs one read-only `SELECT` or `WITH`. The verbs answer these without SQL: `sessidx search --cwd DIR` lists a project's sessions with what each was first asked, `sessidx show SESSION` reads one, `--role user` the user's side of it.

## Output

One JSON object per row, with the columns as its keys, between two status lines:

```json
{"sessidx":"begin","rows":2,"complete":true,"stale":false}
{"agent":"codex","sessions":12}
{"agent":"claude","sessions":31}
{"sessidx":"end","rows":2,"complete":true,"stale":false}
```

- `complete` and `stale` are about the index, not about your `LIMIT`. `stale:true` means the refresh did not reach every log; `refresh` then says what to do, and `refresh.sources` names a log that is missing or unreadable.
- `not_recorded` names the agents that never write a relation or a column that the query read: their zero, NULL or missing group means not recorded, not none.
- `error` stands on the one line of a query that failed, with its cause and a change to make.
- A query fails above 10,000 rows or two seconds instead of returning a part. Its output is not paged, and your shell may show only its start, so aggregate in SQL and select `substr(text, 1, 300)` rather than `text`.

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

All but `sessions` and `typed_commands` also have `agent`, `session_id`, `session_kind`, `transcript_id`, `path`, `cwd`, `line_no`, `ts` and `model`, so join `sessions` only for `parent_session_id` and a session's times. Times are UTC text such as `2026-12-01T09:30:00.000Z`; `ts >= '2026-12-01'` and `ts >= date('now', '-7 days')` compare as they read. The other tables are index storage.

## What the columns mean

- One session ID can name several transcripts: join by `transcript_id`, and count conversations with `count(DISTINCT session_id)`; a reference is then `path || ':' || line_no`.
- `archived = 1` means that the file at `path` is gone and only `sessidx show` and `sessidx grep` read the log.
- `cwd` is where the session started. `max_ts` is its latest indexed record, not proof that it ended.
- `kind` is `message`, `tool_call`, `tool_result`, `communication` (a message from another agent, with `role = 'unknown'`), `server_tool_call`, `server_tool_result` or `tool_output`.
- What a person may have typed is `kind = 'message' AND role = 'user' AND synthetic = 0 AND session_kind = 'main'`; a program that drives the agent, such as `claude -p`, writes the same. `synthetic = 1` is text that the agent's own program put into the user's role. Pi and `agy` mark none.
- `canonical = 1` leaves out history that a fork copied. Use it across sessions and in counts, not when you read one transcript, whose agent saw the copy.
- `text` holds messages and tool inputs whole and at most the first 2 KiB of a tool output; `text_truncated = 1` marks a cut one. Read the record with `sessidx show SESSION:LINE`.
- `tool` is the agent's own name for the tool, so list the names before you filter by one. The shell commands of every agent are in `commands`.
- On a `tool_call`, `ok` is the outcome of its results, NULL when unknown. `ok = 0` alone also matches the result, so name the `kind`. Join a call `c` to its results `r` with `c.id = r.call_event_id`.
- `commands.event_id` is a call and `denials.event_id` a result, both an `events.id`. A command site does not prove that the command ran: read the call's result. Count calls with `count(DISTINCT event_id)`, and sites without `argv_json = '[]'`, which marks syntax that did not parse.
- `denials.producer` is NULL when no marker named one. A row with a known `reason_id` and NULL `producer` was inferred from older wording, so for all of agent-guard's write `producer = 'agent-guard' OR (producer IS NULL AND reason_id <> 'unknown')`.
- `requests.route` is what the record says of where the request went, not how it was billed. `request_errors` are reports, not a part of `requests`, and each agent records other failures, so compute no error rate from them and do not compare agents by them.

## Words

Match words through the index, not with `text LIKE`, which reads every text and can pass two seconds:

```sh
sessidx sql "SELECT agent, count(DISTINCT session_id) AS sessions FROM events WHERE id IN (SELECT rowid FROM fts WHERE fts MATCH fts_query('\"connection refused\" OR ECONNREFUSED')) GROUP BY agent"
```

`fts_query` reads terms as `search` does, with `OR`, parentheses and quoted phrases, but an event matches only when its own text holds every term. Do not write the MATCH string yourself: unspaced Chinese in one matches nothing and the result still says `complete`. It matches whole words, so `deny` does not find `denied`. It covers what `search` covers, without injected text. `fts.text` is NULL: read `events.text`. For a substring use `text LIKE` within one `transcript_id`, or on what a person may have typed, which has an index.

## One session

`--bind-session` takes a session ID, a reference, a path or a `codex://threads/` link, and binds `:transcript_id` and `:session_id`:

```sh
sessidx sql --bind-session SESSION "SELECT line_no, tool, substr(text, 1, 200) AS input FROM events WHERE transcript_id = :transcript_id AND kind = 'tool_call' AND ok = 0 ORDER BY line_no LIMIT 50"
```

When the ID names several transcripts, `:transcript_id` fails and lists their paths; query them one after the other.

## Examples

What a person asked in a project in the last seven days:

```sh
sessidx sql "SELECT session_id || ':' || line_no AS ref, ts, substr(text, 1, 300) AS text FROM events WHERE kind = 'message' AND role = 'user' AND synthetic = 0 AND session_kind = 'main' AND canonical = 1 AND cwd = '/Users/me/Code/acme' AND ts >= date('now', '-7 days') ORDER BY ts LIMIT 50"
```

The commits that agents made there:

```sh
sessidx sql "SELECT session_id || ':' || line_no AS ref, ts, ok, argv_json FROM commands WHERE program = 'git' AND canonical = 1 AND cwd = '/Users/me/Code/acme' AND EXISTS (SELECT 1 FROM json_each(argv_json) WHERE value = 'commit') ORDER BY ts DESC LIMIT 20"
```

Your own running call can be in the index and match a query over text; leave it out only by a session ID you know is yours. When a query takes too long, follow the causes its error names and keep the question's own window.
