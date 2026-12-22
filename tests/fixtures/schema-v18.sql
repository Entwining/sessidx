-- `written` counts the records indexed since the database was last compacted. Rule:
-- docs/formats.md `index_compaction`.
CREATE TABLE IF NOT EXISTS index_identity (
 id INTEGER PRIMARY KEY CHECK(id=1), instance TEXT NOT NULL, written INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO index_identity(id,instance) SELECT 1,lower(hex(randomblob(16))) WHERE NOT EXISTS(SELECT 1 FROM index_identity);
-- A transcript that lost or replaced records it had: `last_line` is the last one it held
-- before, which bounds the later pages of a cursor. Rule: docs/formats.md `cursor_bound`.
CREATE TABLE IF NOT EXISTS index_changes (
 id INTEGER PRIMARY KEY AUTOINCREMENT, transcript_id INTEGER NOT NULL, last_line INTEGER NOT NULL
) STRICT;
-- What Sessidx opens: an agent's log, or the log of typed commands. One look at it decides
-- whether its rows are current. Rules: docs/formats.md `ctime_invalidation`, `parser_version`.
CREATE TABLE IF NOT EXISTS files (
 id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE,
 source TEXT NOT NULL,                       -- an adapter's name, or `shell`, which is no agent
 dev INTEGER NOT NULL, inode INTEGER NOT NULL, size INTEGER NOT NULL,
 stamp TEXT NOT NULL,                        -- its modification and status-change times
 parser INTEGER NOT NULL,                    -- the shared parsing version plus the adapter's own
 bytes_indexed INTEGER NOT NULL DEFAULT 0,   -- where the next record starts
 records_indexed INTEGER NOT NULL DEFAULT 0, -- the number of the last line read
 -- Lines of the shell log that did not parse, or 1 for a compressed log that does not decode
 -- to its end; a transcript counts its own records.
 parse_errors INTEGER NOT NULL DEFAULT 0,
 -- ready, deferred_tail and budget_exhausted tell an expected live tail from staleness.
 status TEXT NOT NULL CHECK(status IN ('ready','deferred_tail','budget_exhausted','unreadable','unsupported')),
 reason TEXT CHECK((reason IS NOT NULL)=(status IN ('unreadable','unsupported'))),
 state_json TEXT NOT NULL DEFAULT 'null'     -- what a log's parser carries to the next record; the shell log's last line
) STRICT;
-- A session as stored at one path, identified by its own header or name rather than by history
-- copied into it. A session that goes on in another file has a transcript for each. Rule:
-- docs/formats.md `transcript_identity`.
CREATE TABLE IF NOT EXISTS transcripts (
 id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
 path TEXT NOT NULL,
 agent TEXT NOT NULL,                        -- its file's source, repeated so that a view joins one table
 session_id TEXT NOT NULL, parent_session_id TEXT,
 session_kind TEXT NOT NULL CHECK(session_kind IN ('main','subagent','unknown')),
 cwd TEXT,
 started_at TEXT,                            -- its first record's time, which decides which copy of a record is the first
 min_ts TEXT, max_ts TEXT,                   -- of all its records. Rule: docs/formats.md `grep_traversal`
 parse_errors INTEGER NOT NULL DEFAULT 0,
 revision TEXT                               -- of a session in a database: what its rows were read from
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS transcripts_path ON transcripts(path);
CREATE INDEX IF NOT EXISTS transcripts_session ON transcripts(session_id);
CREATE INDEX IF NOT EXISTS transcripts_file ON transcripts(file_id);
-- Every refresh sums them, and few transcripts have any.
CREATE INDEX IF NOT EXISTS transcripts_parse_errors ON transcripts(parse_errors) WHERE parse_errors>0;
-- Every record an agent wrote, understood or not. The source is the authority: `show` and `grep`
-- read a record there and check it against `digest`, the first 8 bytes of the SHA-256 of what was
-- read, as a refresh does. A range includes the record's newline. Rules: docs/formats.md
-- `record_rows`, `record_comparison`.
CREATE TABLE IF NOT EXISTS records (
 transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE,
 line_no INTEGER NOT NULL, ts_ms INTEGER, byte_off INTEGER, byte_len INTEGER,
 digest BLOB NOT NULL CHECK(length(digest)=8),
 PRIMARY KEY(transcript_id,line_no)
) STRICT, WITHOUT ROWID;
-- What was said and done. Bodies live in event_texts so that scans over this table stay narrow.
-- `canonical` (the first copy of a native event), a call's `ok` and `ok_source` (the outcome of
-- its session's results) and `call_event_id` (a result's call, whose shell sites decide the
-- program counts read for the result) depend on other rows. The writer derives them in the
-- transaction that changes their inputs, so queries read stored values instead of probing.
-- Rules: docs/formats.md `canonical_first_copy`, `call_outcome_evidence`, `call_pairing`,
-- `derived_facts`.
CREATE TABLE IF NOT EXISTS event_rows (
 id INTEGER PRIMARY KEY AUTOINCREMENT, transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE,
 line_no INTEGER NOT NULL, ordinal INTEGER NOT NULL, ts TEXT, role TEXT NOT NULL,
 synthetic INTEGER NOT NULL DEFAULT 0 CHECK(synthetic IN (0,1)), -- the agent's own harness put this text into the user's role
 kind TEXT NOT NULL CHECK(kind IN ('message','tool_call','tool_result','server_tool_call','server_tool_result','tool_output','communication')),
 model TEXT, tool TEXT,
 -- The first 16 bytes of the SHA-256 of an ID the agent gave.
 native_id BLOB CHECK(length(native_id)=16), call_id BLOB CHECK(length(call_id)=16),
 ok INTEGER CHECK(ok IN (0,1)),
 ok_source TEXT CHECK((ok_source IS NOT NULL)=(kind IN ('tool_call','tool_result')) AND ok_source IN ('flag','exit_code','text','default','none')),
 exit_code INTEGER,
 call_event_id INTEGER CHECK(call_event_id IS NULL OR kind='tool_result'),
 canonical INTEGER NOT NULL CHECK(canonical IN (0,1)),
 UNIQUE(transcript_id,line_no,ordinal)
) STRICT;
CREATE INDEX IF NOT EXISTS events_time ON event_rows(ts);
CREATE INDEX IF NOT EXISTS events_user_time ON event_rows(ts) WHERE role='user' AND synthetic=0;
CREATE INDEX IF NOT EXISTS events_user_line ON event_rows(transcript_id,line_no) WHERE role='user' AND synthetic=0;
CREATE INDEX IF NOT EXISTS events_native ON event_rows(native_id,kind) WHERE native_id IS NOT NULL;
-- Calls and results pair by call ID within a session.
CREATE INDEX IF NOT EXISTS events_call ON event_rows(call_id) WHERE call_id IS NOT NULL;
-- Tool calls join forward to their results via call_event_id as results join back by rowid.
-- Rule: docs/formats.md `call_pairing`.
CREATE INDEX IF NOT EXISTS events_call_event ON event_rows(call_event_id) WHERE call_event_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS event_texts (
 event_id INTEGER PRIMARY KEY REFERENCES event_rows(id) ON DELETE CASCADE,
 text TEXT NOT NULL, truncated INTEGER NOT NULL
) STRICT;
-- Message/input text already lives in event_texts; FTS retains tokens and positions only.
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(text, content='', contentless_delete=1, tokenize='unicode61');
CREATE TRIGGER IF NOT EXISTS events_delete AFTER DELETE ON event_rows BEGIN DELETE FROM fts WHERE rowid=old.id; END;
-- The shell command sites of a call. Static sites are not execution counts, and a site has no
-- outcome of its own: results belong to the call.
CREATE TABLE IF NOT EXISTS command_rows (
 event_id INTEGER NOT NULL REFERENCES event_rows(id) ON DELETE CASCADE, site INTEGER NOT NULL,
 program TEXT, argv_json TEXT, parsed INTEGER NOT NULL CHECK(parsed IN (0,1)),
 PRIMARY KEY(event_id,site)
) STRICT, WITHOUT ROWID;
-- Keeps search and grep in-flight sessidx checks on a tiny partial index
-- instead of probing the full table. Rule: docs/formats.md `in_flight_lookup`.
CREATE INDEX IF NOT EXISTS commands_sessidx ON command_rows(event_id) WHERE program='sessidx';
CREATE TABLE IF NOT EXISTS denial_rows (
 event_id INTEGER NOT NULL REFERENCES event_rows(id) ON DELETE CASCADE,
 source TEXT NOT NULL, class TEXT NOT NULL, producer TEXT, reason_id TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS denials_event ON denial_rows(event_id);
-- What each record states about the tokens of a model request: a Claude message written as
-- several records, or copied into another transcript, has a row per record. `finished` is
-- whether the record states that the response ended; `canonical` marks the one row per request
-- that `requests` reports. Rules: docs/formats.md `usage_columns`, `usage_snapshot`,
-- `request_route`, `usage_count_work`.
CREATE TABLE IF NOT EXISTS request_rows (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE, line_no INTEGER NOT NULL, ts TEXT, model TEXT,
 native_id BLOB CHECK(length(native_id)=16),
 canonical INTEGER NOT NULL CHECK(canonical IN (0,1)), finished INTEGER NOT NULL CHECK(finished IN (0,1)),
 route TEXT, route_source TEXT CHECK((route IS NULL)=(route_source IS NULL)),
 uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
 cache_write_5m_tokens INTEGER, cache_write_1h_tokens INTEGER, output_tokens INTEGER NOT NULL, reasoning_tokens INTEGER,
 UNIQUE(transcript_id,line_no)
) STRICT;
CREATE INDEX IF NOT EXISTS requests_time ON request_rows(ts);
CREATE INDEX IF NOT EXISTS requests_native ON request_rows(native_id) WHERE native_id IS NOT NULL;
-- The model passes of a request whose record lists several, such as an advisor's. Rule:
-- docs/formats.md `claude_usage_passes`.
CREATE TABLE IF NOT EXISTS pass_rows (
 request_id INTEGER NOT NULL REFERENCES request_rows(id) ON DELETE CASCADE,
 pass INTEGER NOT NULL, kind TEXT NOT NULL, model TEXT,
 uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
 cache_write_5m_tokens INTEGER, cache_write_1h_tokens INTEGER, output_tokens INTEGER NOT NULL,
 PRIMARY KEY(request_id,pass)
) STRICT, WITHOUT ROWID;
-- Records in which the agent states that a model request failed; `source` names the kind of
-- record. `model` is the session's when it failed, because a failure Claude Code reports names
-- `<synthetic>`. Rule: docs/formats.md `request_errors`.
CREATE TABLE IF NOT EXISTS error_rows (
 transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE, line_no INTEGER NOT NULL, ts TEXT, model TEXT,
 native_id BLOB CHECK(length(native_id)=16), canonical INTEGER NOT NULL CHECK(canonical IN (0,1)),
 source TEXT NOT NULL, http_status INTEGER, code TEXT, retry_attempt INTEGER,
 route TEXT, route_source TEXT CHECK((route IS NULL)=(route_source IS NULL)),
 PRIMARY KEY(transcript_id,line_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS errors_native ON error_rows(native_id) WHERE native_id IS NOT NULL;
-- `request_native_id` is the hashed native ID of the request that wrote the summary.
-- Rules: docs/formats.md `compaction_records`, `codex_compaction_request`.
CREATE TABLE IF NOT EXISTS compaction_rows (
 transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE, line_no INTEGER NOT NULL, ts TEXT, model TEXT,
 native_id BLOB CHECK(length(native_id)=16), canonical INTEGER NOT NULL CHECK(canonical IN (0,1)),
 trigger TEXT NOT NULL CHECK(trigger IN ('auto','manual','unknown')), tokens_before INTEGER, tokens_after INTEGER,
 request_native_id BLOB CHECK(length(request_native_id)=16),
 PRIMARY KEY(transcript_id,line_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS compactions_native ON compaction_rows(native_id) WHERE native_id IS NOT NULL;
-- What `count` and `doctor` sum per transcript, UTC day, and the event fields counts group
-- by, so that whole days are read here instead of event by event. The writer applies each
-- transaction's changes as deltas. Rule: docs/formats.md `daily_counts`.
CREATE TABLE IF NOT EXISTS daily_counts (
 transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE,
 day TEXT, kind TEXT NOT NULL, role TEXT NOT NULL, model TEXT, canonical INTEGER NOT NULL,
 events INTEGER NOT NULL, failed INTEGER NOT NULL, succeeded INTEGER NOT NULL,
 denied INTEGER NOT NULL, denied_reason_unknown INTEGER NOT NULL,
 denial_rows INTEGER NOT NULL, denial_rows_reason_unknown INTEGER NOT NULL,
 sites INTEGER NOT NULL, sites_without_program INTEGER NOT NULL,
 shell_calls INTEGER NOT NULL, unparsed_calls INTEGER NOT NULL, unresolved_program INTEGER NOT NULL
) STRICT;
-- An empty blob, which no text equals, keys an absent day or model.
CREATE UNIQUE INDEX IF NOT EXISTS daily_counts_key ON daily_counts(transcript_id,ifnull(day,x''),kind,role,ifnull(model,x''),canonical);
CREATE INDEX IF NOT EXISTS daily_counts_empty ON daily_counts(transcript_id) WHERE events=0;
-- The first-copy tool calls and results of `daily_counts` once per program their call's
-- sites name, for `count --program`. Rule: docs/formats.md `daily_counts`.
CREATE TABLE IF NOT EXISTS daily_program_counts (
 transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE,
 day TEXT, kind TEXT NOT NULL, role TEXT NOT NULL, model TEXT, program TEXT NOT NULL,
 events INTEGER NOT NULL, failed INTEGER NOT NULL, succeeded INTEGER NOT NULL,
 denied INTEGER NOT NULL, denied_reason_unknown INTEGER NOT NULL,
 unresolved_program INTEGER NOT NULL, matching_sites INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS daily_program_counts_key ON daily_program_counts(transcript_id,ifnull(day,x''),kind,role,ifnull(model,x''),program);
CREATE INDEX IF NOT EXISTS daily_program_counts_program ON daily_program_counts(program,kind,day);
CREATE INDEX IF NOT EXISTS daily_program_counts_empty ON daily_program_counts(transcript_id) WHERE events=0;
-- One row per line of a shell log: a command a person typed in an interactive shell, with
-- no arguments. `command` is `?` for a word that names no command. An alias is its own
-- `command`, with the subcommand its definition names or, when it names only a command, the
-- word typed after it; a NULL `subcommand` means none was captured. `exit_code` is NULL for
-- every command of a line with a pipe, list, grouping, or `!`. Rule: docs/formats.md
-- `typed_commands`.
CREATE TABLE IF NOT EXISTS typed_rows (
 file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE, line_no INTEGER NOT NULL,
 day TEXT NOT NULL, command TEXT, subcommand TEXT, exit_code INTEGER, dir TEXT,
 PRIMARY KEY(file_id,line_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS typed_commands_day ON typed_rows(day);
-- The relations `sql` reads. The body columns are subqueries so that a query that does not name
-- them never reads them. `events`, `canonical_events`, `call_outcomes`, and `requests` take
-- every column but the session's from a `_base` view of one table, which `sql` reads with the
-- session's columns as subqueries where SQLite would materialize the join. Aliases inside views
-- start with the view's name, because plans quote them. Rule: docs/formats.md `sql_join_views`.
CREATE VIEW IF NOT EXISTS sessions AS
 SELECT sessions_row.id AS file_id,sessions_row.agent,sessions_row.session_id,sessions_row.parent_session_id AS parent_id,
 sessions_row.session_kind,sessions_row.path,sessions_row.cwd,sessions_row.started_at,sessions_row.min_ts,sessions_row.max_ts
 FROM transcripts sessions_row;
CREATE VIEW IF NOT EXISTS events_base AS
 SELECT events_row.id,events_row.line_no,events_row.ts,events_row.role,events_row.kind,events_row.model,events_row.tool,
 events_row.call_event_id,events_row.ok,events_row.exit_code,
 (SELECT events_text.text FROM event_texts events_text WHERE events_text.event_id=events_row.id) AS text,
 coalesce((SELECT events_text.truncated FROM event_texts events_text WHERE events_text.event_id=events_row.id),0) AS text_truncated,
 events_row.ok_source,events_row.transcript_id AS file_id,events_row.ordinal,events_row.canonical
 FROM event_rows events_row;
CREATE VIEW IF NOT EXISTS events AS
 SELECT events_row.id,events_session.agent,events_session.session_id,events_session.path,
 events_row.line_no,events_row.ts,events_row.role,events_row.kind,events_row.model,events_row.tool,
 events_row.call_event_id,events_row.ok,events_row.exit_code,events_row.text,events_row.text_truncated,
 events_row.ok_source,events_row.file_id,events_row.ordinal,events_row.canonical
 FROM events_base events_row JOIN transcripts events_session ON events_session.id=events_row.file_id;
-- Rule: docs/formats.md `user_lines`.
CREATE VIEW IF NOT EXISTS user_lines AS
 SELECT user_lines_row.transcript_id AS file_id,user_lines_row.line_no,user_lines_row.id FROM event_rows user_lines_row
 WHERE user_lines_row.role='user' AND user_lines_row.synthetic=0;
CREATE VIEW IF NOT EXISTS commands AS
 SELECT commands_row.event_id,commands_row.site,commands_row.program,commands_row.argv_json FROM command_rows commands_row;
CREATE VIEW IF NOT EXISTS denials AS
 SELECT denials_row.event_id,denials_row.source,denials_row.class,denials_row.producer,denials_row.reason_id
 FROM denial_rows denials_row;
-- Native identity, never matching text, deduplicates inherited events for counts.
CREATE VIEW IF NOT EXISTS canonical_events_base AS
 SELECT canonical_events_row.id,canonical_events_row.line_no,canonical_events_row.ts,canonical_events_row.role,
 canonical_events_row.kind,canonical_events_row.model,canonical_events_row.tool,
 canonical_events_row.call_event_id,canonical_events_row.ok,canonical_events_row.exit_code,
 (SELECT canonical_events_text.text FROM event_texts canonical_events_text
  WHERE canonical_events_text.event_id=canonical_events_row.id) AS text,
 coalesce((SELECT canonical_events_text.truncated FROM event_texts canonical_events_text
  WHERE canonical_events_text.event_id=canonical_events_row.id),0) AS text_truncated,
 canonical_events_row.ok_source,canonical_events_row.transcript_id AS file_id,canonical_events_row.ordinal,
 canonical_events_row.canonical
 FROM event_rows canonical_events_row WHERE canonical_events_row.canonical=1;
CREATE VIEW IF NOT EXISTS canonical_events AS
 SELECT canonical_events_row.id,canonical_events_session.agent,canonical_events_session.session_id,canonical_events_session.path,
 canonical_events_row.line_no,canonical_events_row.ts,canonical_events_row.role,canonical_events_row.kind,canonical_events_row.model,
 canonical_events_row.tool,canonical_events_row.call_event_id,canonical_events_row.ok,
 canonical_events_row.exit_code,canonical_events_row.text,canonical_events_row.text_truncated,
 canonical_events_row.ok_source,canonical_events_row.file_id,canonical_events_row.ordinal,canonical_events_row.canonical
 FROM canonical_events_base canonical_events_row
 JOIN transcripts canonical_events_session ON canonical_events_session.id=canonical_events_row.file_id;
-- One row per canonical tool call, with the outcome of its results in its session, which
-- can span transcripts.
CREATE VIEW IF NOT EXISTS call_outcomes_base AS
 SELECT call_outcomes_row.id,call_outcomes_row.line_no,call_outcomes_row.ts,call_outcomes_row.role,call_outcomes_row.model,
 call_outcomes_row.tool,call_outcomes_row.transcript_id AS file_id,call_outcomes_row.ok,call_outcomes_row.ok_source
 FROM event_rows call_outcomes_row WHERE call_outcomes_row.kind='tool_call' AND call_outcomes_row.canonical=1;
CREATE VIEW IF NOT EXISTS call_outcomes AS
 SELECT call_outcomes_row.id,call_outcomes_session.agent,call_outcomes_session.session_id,call_outcomes_session.path,
 call_outcomes_row.line_no,call_outcomes_row.ts,call_outcomes_row.role,call_outcomes_row.model,call_outcomes_row.tool,
 call_outcomes_row.file_id,call_outcomes_row.ok,call_outcomes_row.ok_source
 FROM call_outcomes_base call_outcomes_row
 JOIN transcripts call_outcomes_session ON call_outcomes_session.id=call_outcomes_row.file_id;
-- One row per model request.
CREATE VIEW IF NOT EXISTS requests_base AS
 SELECT requests_row.id,requests_row.line_no,requests_row.ts,requests_row.model,requests_row.route,requests_row.route_source,
 requests_row.uncached_input_tokens AS input,requests_row.cache_read_tokens AS cache_read,requests_row.cache_write_tokens AS cache_write,
 requests_row.cache_write_5m_tokens AS cache_write_5m,requests_row.cache_write_1h_tokens AS cache_write_1h,
 requests_row.output_tokens AS output,requests_row.reasoning_tokens AS reasoning,requests_row.transcript_id AS file_id
 FROM request_rows requests_row WHERE requests_row.canonical=1;
CREATE VIEW IF NOT EXISTS requests AS
 SELECT requests_row.id,requests_session.agent,requests_session.session_id,requests_session.path,requests_row.line_no,
 requests_row.ts,requests_row.model,requests_row.route,requests_row.route_source,
 requests_row.input,requests_row.cache_read,requests_row.cache_write,requests_row.cache_write_5m,requests_row.cache_write_1h,
 requests_row.output,requests_row.reasoning,requests_row.file_id
 FROM requests_base requests_row JOIN transcripts requests_session ON requests_session.id=requests_row.file_id;
-- One row per model pass of a request: the passes its record lists, or the request itself
-- as pass 0 of no kind when it lists none. Rule: docs/formats.md `claude_usage_passes`.
CREATE VIEW IF NOT EXISTS request_passes AS
 SELECT request_passes_request.id AS request_id,request_passes_pass.pass,request_passes_pass.kind,request_passes_pass.model,
 request_passes_request.route,request_passes_request.route_source,
 request_passes_session.agent,request_passes_session.session_id,request_passes_session.path,request_passes_request.ts,
 request_passes_pass.uncached_input_tokens AS input,request_passes_pass.cache_read_tokens AS cache_read,
 request_passes_pass.cache_write_tokens AS cache_write,request_passes_pass.cache_write_5m_tokens AS cache_write_5m,
 request_passes_pass.cache_write_1h_tokens AS cache_write_1h,request_passes_pass.output_tokens AS output,NULL AS reasoning,
 request_passes_request.transcript_id AS file_id
 FROM request_rows request_passes_request
 JOIN pass_rows request_passes_pass ON request_passes_pass.request_id=request_passes_request.id
 JOIN transcripts request_passes_session ON request_passes_session.id=request_passes_request.transcript_id
 WHERE request_passes_request.canonical=1
 UNION ALL
 SELECT request_passes_request.id,0,NULL,request_passes_request.model,
 request_passes_request.route,request_passes_request.route_source,
 request_passes_session.agent,request_passes_session.session_id,request_passes_session.path,request_passes_request.ts,
 request_passes_request.uncached_input_tokens,request_passes_request.cache_read_tokens,request_passes_request.cache_write_tokens,
 request_passes_request.cache_write_5m_tokens,request_passes_request.cache_write_1h_tokens,request_passes_request.output_tokens,
 request_passes_request.reasoning_tokens,request_passes_request.transcript_id
 FROM request_rows request_passes_request
 JOIN transcripts request_passes_session ON request_passes_session.id=request_passes_request.transcript_id
 WHERE request_passes_request.canonical=1
 AND NOT EXISTS (SELECT 1 FROM pass_rows request_passes_pass WHERE request_passes_pass.request_id=request_passes_request.id);
-- One row per compaction, from its first copy, read from the compactions outward, with
-- the `requests` row of the request that wrote it. Rules: docs/formats.md `usage_count_work`,
-- `codex_compaction_request`.
CREATE VIEW IF NOT EXISTS compactions AS
 SELECT compactions_session.agent,compactions_session.session_id,compactions_session.path,
 compactions_row.line_no,compactions_row.ts,compactions_row.model,compactions_row.trigger,
 compactions_row.tokens_before AS pre_tokens,compactions_row.tokens_after AS post_tokens,
 (SELECT compactions_request.id FROM request_rows compactions_request
  WHERE compactions_request.native_id=compactions_row.request_native_id AND compactions_request.canonical=1) AS request_id,
 compactions_row.transcript_id AS file_id
 FROM compaction_rows compactions_row CROSS JOIN transcripts compactions_session ON compactions_session.id=compactions_row.transcript_id
 WHERE compactions_row.canonical=1;
-- One row per first copy of a record stating that a request failed, read from its rows
-- outward. Rule: docs/formats.md `request_errors`.
CREATE VIEW IF NOT EXISTS request_errors AS
 SELECT request_errors_session.agent,request_errors_session.session_id,request_errors_session.path,
 request_errors_row.line_no,request_errors_row.ts,request_errors_row.model,
 request_errors_row.source,request_errors_row.http_status AS status,request_errors_row.code,request_errors_row.retry_attempt,
 request_errors_row.route,request_errors_row.route_source,request_errors_row.transcript_id AS file_id
 FROM error_rows request_errors_row
 CROSS JOIN transcripts request_errors_session ON request_errors_session.id=request_errors_row.transcript_id
 WHERE request_errors_row.canonical=1;
CREATE VIEW IF NOT EXISTS typed_commands AS
 SELECT typed_commands_row.line_no,typed_commands_row.day,typed_commands_row.command,typed_commands_row.subcommand,
 typed_commands_row.exit_code,typed_commands_row.dir FROM typed_rows typed_commands_row;
PRAGMA user_version=18;
