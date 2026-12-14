-- `written` counts the records indexed since the database was last compacted. Rule:
-- docs/formats.md `index_compaction`.
CREATE TABLE IF NOT EXISTS index_identity (
 id INTEGER PRIMARY KEY CHECK(id=1), instance TEXT NOT NULL, written INTEGER NOT NULL DEFAULT 0
);
INSERT INTO index_identity(id,instance) SELECT 1,lower(hex(randomblob(16))) WHERE NOT EXISTS(SELECT 1 FROM index_identity);
-- A replaced or deleted file invalidates only the cursors that have yet to read it.
-- Rule: docs/formats.md `cursor_invalidation`.
CREATE TABLE IF NOT EXISTS index_changes (
 id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER NOT NULL, first_event_id INTEGER NOT NULL
);
-- File IDs are never reused, so a cursor that names a file cannot resolve to its
-- replacement.
CREATE TABLE IF NOT EXISTS files (
 id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, agent TEXT NOT NULL,
 dev INTEGER NOT NULL, inode INTEGER NOT NULL, size INTEGER NOT NULL, mtime TEXT NOT NULL,
 prefix_hash TEXT NOT NULL, prefix_len INTEGER NOT NULL,
 bytes_indexed INTEGER NOT NULL DEFAULT 0, lines_indexed INTEGER NOT NULL DEFAULT 0,
 state_json TEXT NOT NULL, parse_errors INTEGER NOT NULL DEFAULT 0,
 index_status TEXT NOT NULL DEFAULT 'ready', parser INTEGER NOT NULL
);
-- ready, deferred_tail, and budget_exhausted distinguish expected live tails from staleness.
-- `parser` is the PARSER_VERSION that produced the file's rows. Rule: docs/formats.md
-- `parser_version`.
-- Each transcript file is one session, identified by its own header or name rather than
-- by history copied into it. Rule: docs/formats.md `transcript_identity`.
CREATE TABLE IF NOT EXISTS sessions (
 file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
 agent TEXT NOT NULL, session_id TEXT NOT NULL, parent_id TEXT,
 session_kind TEXT NOT NULL, session_kind_source TEXT NOT NULL,
 path TEXT NOT NULL, cwd TEXT NOT NULL, started_at TEXT,
 min_ts TEXT, max_ts TEXT
);
-- min_ts and max_ts bound the file's event timestamps, so that a time-filtered grep
-- skips transcripts outside its window. Rule: docs/formats.md `grep_traversal`.
CREATE INDEX IF NOT EXISTS sessions_id ON sessions(session_id);
CREATE UNIQUE INDEX IF NOT EXISTS sessions_path ON sessions(path);
-- Every indexed event needs a range for show/grep and identity for dedup. Source files are
-- the authority, and a range includes its record's newline. Bodies live in event_texts so
-- that scans over this metadata stay narrow.
CREATE TABLE IF NOT EXISTS event_rows (
 id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
 line_no INTEGER NOT NULL, byte_off INTEGER NOT NULL, byte_len INTEGER NOT NULL, ordinal INTEGER NOT NULL,
 raw_hash BLOB NOT NULL CHECK(length(raw_hash)=32), native_id BLOB CHECK(native_id IS NULL OR length(native_id)=32),
 ts TEXT, role TEXT NOT NULL, role_source TEXT NOT NULL, kind TEXT NOT NULL, kind_source TEXT NOT NULL,
 model TEXT, model_source TEXT NOT NULL, tool TEXT, call_id BLOB CHECK(call_id IS NULL OR length(call_id)=32),
 call_id_hex TEXT GENERATED ALWAYS AS (CASE WHEN call_id IS NULL THEN NULL ELSE lower(hex(call_id)) END) VIRTUAL,
 ok INTEGER, ok_source TEXT NOT NULL, exit_code INTEGER,
 line_role_first INTEGER NOT NULL CHECK(line_role_first IN (0,1)),
 canonical INTEGER NOT NULL CHECK(canonical IN (0,1)),
 call_ok INTEGER CHECK(call_ok IS NULL OR (kind='tool_call' AND call_ok IN (0,1))),
 call_ok_source TEXT CHECK((kind='tool_call')=(call_ok_source IS NOT NULL) AND call_ok_source IN ('flag','text','default','none')),
 call_event_id INTEGER CHECK(call_event_id IS NULL OR kind='tool_result'),
 UNIQUE(file_id,line_no,ordinal)
);
-- `canonical` (first copy of a native event) and `call_ok`/`call_ok_source` (a tool call's
-- outcome from its session's results) depend on other rows. The writer derives them in the
-- transaction that changes their inputs, so queries read stored values instead of probing.
-- `call_event_id` names a tool result's call, whose shell sites decide the program counts
-- read for the result. Rules: docs/formats.md `canonical_first_copy`, `call_outcome_evidence`,
-- `call_pairing`, `derived_facts`.
-- `line_role_first` marks the first event of its role on its source line, the one that
-- grep and show display. Rule: docs/formats.md `line_role_record`.
-- The first event of this role represents the whole source line, including
-- copied history. Rule: docs/formats.md `user_lines`.
CREATE INDEX IF NOT EXISTS events_user_lines ON event_rows(file_id,line_no)
 WHERE role='user' AND line_role_first=1;
CREATE VIEW IF NOT EXISTS user_lines AS
 SELECT user_lines_row.file_id,user_lines_row.line_no,user_lines_row.id FROM event_rows user_lines_row
 WHERE user_lines_row.role='user' AND user_lines_row.line_role_first=1;
CREATE INDEX IF NOT EXISTS events_time ON event_rows(ts);
CREATE INDEX IF NOT EXISTS events_native ON event_rows(native_id,kind) WHERE native_id IS NOT NULL;
-- Calls and results pair by call ID within a session.
CREATE INDEX IF NOT EXISTS events_call ON event_rows(call_id) WHERE call_id IS NOT NULL;
-- The views' `call_id` is `call_id_hex`: the stored call ID as lowercase hexadecimal, and NULL
-- without one, since `hex(NULL)` is ''. An equality on it searches this index, which holds
-- every row because SQLite also scans a usable partial index whole as the outer loop of a
-- join. Rule: docs/formats.md `call_id_index`.
CREATE INDEX IF NOT EXISTS events_call_hex ON event_rows(call_id_hex);
-- Tool calls join forward to their results via call_event_id as results join back by rowid.
-- Rule: docs/formats.md `call_pairing`.
CREATE INDEX IF NOT EXISTS events_call_event ON event_rows(call_event_id) WHERE call_event_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS event_texts (
 event_id INTEGER PRIMARY KEY REFERENCES event_rows(id) ON DELETE CASCADE,
 text TEXT NOT NULL, truncated INTEGER NOT NULL
);
-- The body columns are subqueries so that a query that does not name them never reads them.
-- `events`, `canonical_events`, `call_outcomes`, and `requests` take every column but the
-- session's from a `_base` view of one table, which `sql` reads with the session's columns
-- as subqueries where SQLite would materialize the join. Aliases inside views start with
-- the view's name, because plans quote them. Rule: docs/formats.md `sql_join_views`.
CREATE VIEW IF NOT EXISTS events_base AS
 SELECT events_row.id,events_row.line_no,events_row.ts,events_row.role,events_row.kind,events_row.model,events_row.tool,
 events_row.call_id_hex AS call_id,
 events_row.call_event_id,events_row.ok,events_row.exit_code,
 (SELECT events_text.text FROM event_texts events_text WHERE events_text.event_id=events_row.id) AS text,
 coalesce((SELECT events_text.truncated FROM event_texts events_text WHERE events_text.event_id=events_row.id),0) AS text_truncated,
 events_row.role_source,events_row.kind_source,events_row.model_source,events_row.ok_source,
 CASE WHEN events_row.native_id IS NULL THEN NULL ELSE lower(hex(events_row.native_id)) END AS native_id,
 events_row.file_id,events_row.byte_off,events_row.byte_len,events_row.ordinal,lower(hex(events_row.raw_hash)) AS raw_hash,
 events_row.canonical
 FROM event_rows events_row;
CREATE VIEW IF NOT EXISTS events AS
 SELECT events_row.id,events_session.agent,events_session.session_id,events_session.path,
 events_row.line_no,events_row.ts,events_row.role,events_row.kind,events_row.model,events_row.tool,
 events_row.call_id,events_row.call_event_id,events_row.ok,events_row.exit_code,events_row.text,events_row.text_truncated,
 events_row.role_source,events_row.kind_source,events_row.model_source,events_row.ok_source,events_row.native_id,
 events_row.file_id,events_row.byte_off,events_row.byte_len,events_row.ordinal,events_row.raw_hash,events_row.canonical
 FROM events_base events_row JOIN sessions events_session ON events_session.file_id=events_row.file_id;
-- Static sites are not execution counts, and a site has no outcome of its own: results
-- belong to the call.
CREATE TABLE IF NOT EXISTS commands (
 id INTEGER PRIMARY KEY, event_id INTEGER NOT NULL REFERENCES event_rows(id) ON DELETE CASCADE,
 site INTEGER NOT NULL, program TEXT, argv_json TEXT, parsed INTEGER NOT NULL
);
-- Child FK indexes avoid scanning all commands/denials when a file is replaced.
CREATE INDEX IF NOT EXISTS commands_event ON commands(event_id);
-- Keeps search and grep in-flight sessidx checks on a tiny partial index
-- instead of probing the full commands table. Rule: docs/formats.md `in_flight_lookup`.
CREATE INDEX IF NOT EXISTS commands_sessidx ON commands(event_id) WHERE program='sessidx';
CREATE TABLE IF NOT EXISTS denials (
 id INTEGER PRIMARY KEY, event_id INTEGER NOT NULL REFERENCES event_rows(id) ON DELETE CASCADE,
 source TEXT NOT NULL, class TEXT NOT NULL, producer TEXT, reason_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS denials_event ON denials(event_id);
-- What each record states about the tokens of the model request its event belongs to: a
-- Claude message written as several records, or copied into another transcript, has a row
-- per record. `finished` is whether the record states that the response ended; `selected`
-- (rule `derived_facts`) marks the one row per request that `requests` reports. `file_id`,
-- `ts` and `model` are the event row's, so that counts do not read `event_rows`. Rules:
-- docs/formats.md `usage_columns`, `usage_snapshot`, `request_route`, `request_stop_reason`.
CREATE TABLE IF NOT EXISTS usage_rows (
 event_id INTEGER PRIMARY KEY REFERENCES event_rows(id) ON DELETE CASCADE,
 file_id INTEGER NOT NULL, ts TEXT, model TEXT,
 route TEXT, route_source TEXT CHECK((route IS NULL)=(route_source IS NULL)),
 finished INTEGER NOT NULL CHECK(finished IN (0,1)), stop_reason TEXT,
 selected INTEGER NOT NULL CHECK(selected IN (0,1)),
 input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER, cache_write INTEGER,
 cache_write_5m INTEGER, cache_write_1h INTEGER, reasoning INTEGER
);
-- Rule: docs/formats.md `usage_count_work`.
CREATE INDEX IF NOT EXISTS usage_time ON usage_rows(ts);
CREATE INDEX IF NOT EXISTS usage_file ON usage_rows(file_id);
-- The model passes of a request whose record lists several, such as an advisor's. Rule:
-- docs/formats.md `claude_usage_passes`.
CREATE TABLE IF NOT EXISTS usage_passes (
 event_id INTEGER NOT NULL REFERENCES usage_rows(event_id) ON DELETE CASCADE,
 pass INTEGER NOT NULL, kind TEXT NOT NULL, model TEXT,
 input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER, cache_write INTEGER,
 cache_write_5m INTEGER, cache_write_1h INTEGER,
 PRIMARY KEY(event_id,pass)
) WITHOUT ROWID;
-- `request_native_id` is the hashed native ID of the request that wrote the compaction.
-- Rules: docs/formats.md `compaction_records`, `codex_compaction_request`.
CREATE TABLE IF NOT EXISTS compaction_rows (
 event_id INTEGER PRIMARY KEY REFERENCES event_rows(id) ON DELETE CASCADE,
 trigger TEXT NOT NULL CHECK(trigger IN ('auto','manual','unknown')), pre_tokens INTEGER, post_tokens INTEGER,
 summary_input INTEGER, summary_output INTEGER, summary_cache_read INTEGER, summary_cache_write INTEGER,
 request_native_id BLOB CHECK(request_native_id IS NULL OR length(request_native_id)=32)
);
-- Records in which the agent states that a model request failed. `model` is the session's
-- model when it failed, because a failure Claude Code reports names `<synthetic>`. Rule:
-- docs/formats.md `request_errors`.
CREATE TABLE IF NOT EXISTS error_rows (
 event_id INTEGER PRIMARY KEY REFERENCES event_rows(id) ON DELETE CASCADE,
 model TEXT, source TEXT NOT NULL CHECK(source IN ('api_error','api_error_message','stop_reason')),
 status INTEGER, code TEXT, retry_attempt INTEGER,
 route TEXT, route_source TEXT CHECK((route IS NULL)=(route_source IS NULL))
);
-- Message/input text already lives in event_texts; FTS retains tokens and positions only.
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(text, content='', contentless_delete=1, tokenize='unicode61');
CREATE TRIGGER IF NOT EXISTS events_delete AFTER DELETE ON event_rows BEGIN DELETE FROM fts WHERE rowid=old.id; END;
-- Native identity, never matching text, deduplicates inherited events for counts.
-- A message's text joins its fragments in the kept row's transcript, each repeated record
-- once. Rule: docs/formats.md `claude_fragment_text`.
CREATE VIEW IF NOT EXISTS canonical_events_base AS
 SELECT canonical_events_row.id,canonical_events_row.line_no,canonical_events_row.ts,canonical_events_row.role,
 canonical_events_row.kind,canonical_events_row.model,canonical_events_row.tool,
 canonical_events_row.call_id_hex AS call_id,
 canonical_events_row.call_event_id,canonical_events_row.ok,canonical_events_row.exit_code,
 CASE WHEN canonical_events_row.native_id IS NOT NULL AND canonical_events_row.kind='message' THEN coalesce(
  (SELECT group_concat(canonical_events_fragment_text.text,char(10) ORDER BY canonical_events_fragment.line_no,canonical_events_fragment.ordinal)
   FROM event_rows canonical_events_fragment JOIN event_texts canonical_events_fragment_text
    ON canonical_events_fragment_text.event_id=canonical_events_fragment.id
   WHERE canonical_events_fragment.native_id=canonical_events_row.native_id AND canonical_events_fragment.kind=canonical_events_row.kind
   AND canonical_events_fragment.file_id=canonical_events_row.file_id AND canonical_events_fragment_text.text<>''
   AND NOT EXISTS (SELECT 1 FROM event_rows canonical_events_repeat
    WHERE canonical_events_repeat.native_id=canonical_events_fragment.native_id AND canonical_events_repeat.kind=canonical_events_fragment.kind
    AND canonical_events_repeat.file_id=canonical_events_fragment.file_id AND canonical_events_repeat.raw_hash=canonical_events_fragment.raw_hash
    AND canonical_events_repeat.id<canonical_events_fragment.id)),
  (SELECT canonical_events_text.text FROM event_texts canonical_events_text WHERE canonical_events_text.event_id=canonical_events_row.id))
 ELSE (SELECT canonical_events_text.text FROM event_texts canonical_events_text WHERE canonical_events_text.event_id=canonical_events_row.id)
 END AS text,
 coalesce((SELECT canonical_events_text.truncated FROM event_texts canonical_events_text
  WHERE canonical_events_text.event_id=canonical_events_row.id),0) AS text_truncated,
 canonical_events_row.role_source,canonical_events_row.kind_source,canonical_events_row.model_source,canonical_events_row.ok_source,
 CASE WHEN canonical_events_row.native_id IS NULL THEN NULL ELSE lower(hex(canonical_events_row.native_id)) END AS native_id,
 canonical_events_row.file_id,canonical_events_row.byte_off,canonical_events_row.byte_len,canonical_events_row.ordinal,
 lower(hex(canonical_events_row.raw_hash)) AS raw_hash,canonical_events_row.canonical
 FROM event_rows canonical_events_row WHERE canonical_events_row.canonical=1;
CREATE VIEW IF NOT EXISTS canonical_events AS
 SELECT canonical_events_row.id,canonical_events_session.agent,canonical_events_session.session_id,canonical_events_session.path,
 canonical_events_row.line_no,canonical_events_row.ts,canonical_events_row.role,canonical_events_row.kind,canonical_events_row.model,
 canonical_events_row.tool,canonical_events_row.call_id,canonical_events_row.call_event_id,canonical_events_row.ok,
 canonical_events_row.exit_code,canonical_events_row.text,canonical_events_row.text_truncated,canonical_events_row.role_source,
 canonical_events_row.kind_source,canonical_events_row.model_source,canonical_events_row.ok_source,canonical_events_row.native_id,
 canonical_events_row.file_id,canonical_events_row.byte_off,canonical_events_row.byte_len,canonical_events_row.ordinal,
 canonical_events_row.raw_hash,canonical_events_row.canonical
 FROM canonical_events_base canonical_events_row
 JOIN sessions canonical_events_session ON canonical_events_session.file_id=canonical_events_row.file_id;
-- One row per canonical tool call, with the outcome of its results in its session, which
-- can span transcripts.
CREATE VIEW IF NOT EXISTS call_outcomes_base AS
 SELECT call_outcomes_row.id,call_outcomes_row.line_no,call_outcomes_row.ts,call_outcomes_row.role,call_outcomes_row.model,
 call_outcomes_row.tool,
 call_outcomes_row.call_id_hex AS call_id,
 call_outcomes_row.file_id,call_outcomes_row.call_ok AS ok,call_outcomes_row.call_ok_source AS ok_source
 FROM event_rows call_outcomes_row WHERE call_outcomes_row.kind='tool_call' AND call_outcomes_row.canonical=1;
CREATE VIEW IF NOT EXISTS call_outcomes AS
 SELECT call_outcomes_row.id,call_outcomes_session.agent,call_outcomes_session.session_id,call_outcomes_session.path,
 call_outcomes_row.line_no,call_outcomes_row.ts,call_outcomes_row.role,call_outcomes_row.model,call_outcomes_row.tool,
 call_outcomes_row.call_id,call_outcomes_row.file_id,call_outcomes_row.ok,call_outcomes_row.ok_source
 FROM call_outcomes_base call_outcomes_row
 JOIN sessions call_outcomes_session ON call_outcomes_session.file_id=call_outcomes_row.file_id;
-- One row per model request, from its selected record.
CREATE VIEW IF NOT EXISTS requests_base AS
 SELECT requests_row.event_id AS id,
 (SELECT requests_event.line_no FROM event_rows requests_event WHERE requests_event.id=requests_row.event_id) AS line_no,
 requests_row.ts,requests_row.model,requests_row.route,requests_row.route_source,requests_row.stop_reason,
 requests_row.input,requests_row.cache_read,requests_row.cache_write,requests_row.cache_write_5m,requests_row.cache_write_1h,
 requests_row.output,requests_row.reasoning,requests_row.finished,
 (SELECT lower(hex(requests_event.native_id)) FROM event_rows requests_event
  WHERE requests_event.id=requests_row.event_id AND requests_event.native_id IS NOT NULL) AS native_id,
 requests_row.file_id
 FROM usage_rows requests_row WHERE requests_row.selected=1;
CREATE VIEW IF NOT EXISTS requests AS
 SELECT requests_row.id,requests_session.agent,requests_session.session_id,requests_session.path,requests_row.line_no,
 requests_row.ts,requests_row.model,requests_row.route,requests_row.route_source,requests_row.stop_reason,
 requests_row.input,requests_row.cache_read,requests_row.cache_write,requests_row.cache_write_5m,requests_row.cache_write_1h,
 requests_row.output,requests_row.reasoning,requests_row.finished,requests_row.native_id,requests_row.file_id
 FROM requests_base requests_row JOIN sessions requests_session ON requests_session.file_id=requests_row.file_id;
-- One row per model pass of a request: the passes its record lists, or the request itself
-- as pass 0 of no kind when it lists none. Rule: docs/formats.md `claude_usage_passes`.
CREATE VIEW IF NOT EXISTS request_passes AS
 SELECT request_passes_request.event_id AS request_id,request_passes_pass.pass,request_passes_pass.kind,request_passes_pass.model,
 request_passes_request.route,request_passes_request.route_source,
 request_passes_session.agent,request_passes_session.session_id,request_passes_session.path,request_passes_request.ts,
 request_passes_pass.input,request_passes_pass.cache_read,request_passes_pass.cache_write,request_passes_pass.cache_write_5m,
 request_passes_pass.cache_write_1h,request_passes_pass.output,NULL AS reasoning,request_passes_request.file_id
 FROM usage_rows request_passes_request
 JOIN usage_passes request_passes_pass ON request_passes_pass.event_id=request_passes_request.event_id
 JOIN sessions request_passes_session ON request_passes_session.file_id=request_passes_request.file_id
 WHERE request_passes_request.selected=1
 UNION ALL
 SELECT request_passes_request.event_id,0,NULL,request_passes_request.model,
 request_passes_request.route,request_passes_request.route_source,
 request_passes_session.agent,request_passes_session.session_id,request_passes_session.path,request_passes_request.ts,
 request_passes_request.input,request_passes_request.cache_read,request_passes_request.cache_write,
 request_passes_request.cache_write_5m,request_passes_request.cache_write_1h,request_passes_request.output,
 request_passes_request.reasoning,request_passes_request.file_id
 FROM usage_rows request_passes_request
 JOIN sessions request_passes_session ON request_passes_session.file_id=request_passes_request.file_id
 WHERE request_passes_request.selected=1
 AND NOT EXISTS (SELECT 1 FROM usage_passes request_passes_pass WHERE request_passes_pass.event_id=request_passes_request.event_id);
-- One row per compaction, from its first copy, read from the compactions outward, with
-- the `requests` row of the request that wrote it. Rules: docs/formats.md `usage_count_work`,
-- `codex_compaction_request`.
CREATE VIEW IF NOT EXISTS compactions AS
 SELECT compactions_row.event_id AS id,compactions_session.agent,compactions_session.session_id,compactions_session.path,
 compactions_event.line_no,compactions_event.ts,compactions_event.model,compactions_row.trigger,
 compactions_row.pre_tokens,compactions_row.post_tokens,compactions_row.summary_input,compactions_row.summary_output,
 compactions_row.summary_cache_read,compactions_row.summary_cache_write,
 (SELECT compactions_request.event_id FROM event_rows compactions_request_event
  CROSS JOIN usage_rows compactions_request ON compactions_request.event_id=compactions_request_event.id
  WHERE compactions_request_event.native_id=compactions_row.request_native_id AND compactions_request_event.kind='context'
  AND compactions_request.selected=1) AS request_id,
 compactions_event.file_id
 FROM compaction_rows compactions_row CROSS JOIN event_rows compactions_event ON compactions_event.id=compactions_row.event_id
 CROSS JOIN sessions compactions_session ON compactions_session.file_id=compactions_event.file_id
 WHERE compactions_event.canonical=1;
-- One row per first copy of a record stating that a request failed, read from its rows
-- outward. Rule: docs/formats.md `request_errors`.
CREATE VIEW IF NOT EXISTS request_errors AS
 SELECT request_errors_row.event_id AS id,request_errors_session.agent,request_errors_session.session_id,
 request_errors_session.path,request_errors_event.line_no,request_errors_event.ts,request_errors_row.model,
 request_errors_row.source,request_errors_row.status,request_errors_row.code,request_errors_row.retry_attempt,
 request_errors_row.route,request_errors_row.route_source,request_errors_event.file_id
 FROM error_rows request_errors_row CROSS JOIN event_rows request_errors_event ON request_errors_event.id=request_errors_row.event_id
 CROSS JOIN sessions request_errors_session ON request_errors_session.file_id=request_errors_event.file_id
 WHERE request_errors_event.canonical=1;
-- What `count` and `doctor` sum per transcript, UTC day, and the event fields counts group
-- by, so that whole days are read here instead of event by event. The writer applies each
-- transaction's changes as deltas. Rule: docs/formats.md `daily_counts`.
CREATE TABLE IF NOT EXISTS daily_counts (
 file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
 day TEXT, kind TEXT NOT NULL, role TEXT NOT NULL, model TEXT, canonical INTEGER NOT NULL,
 events INTEGER NOT NULL, failed INTEGER NOT NULL, succeeded INTEGER NOT NULL,
 denied INTEGER NOT NULL, denied_reason_unknown INTEGER NOT NULL,
 denial_rows INTEGER NOT NULL, denial_rows_reason_unknown INTEGER NOT NULL,
 sites INTEGER NOT NULL, sites_without_program INTEGER NOT NULL,
 shell_calls INTEGER NOT NULL, unparsed_calls INTEGER NOT NULL, unresolved_program INTEGER NOT NULL
);
-- An empty blob, which no text equals, keys an absent day or model.
CREATE UNIQUE INDEX IF NOT EXISTS daily_counts_key ON daily_counts(file_id,ifnull(day,x''),kind,role,ifnull(model,x''),canonical);
CREATE INDEX IF NOT EXISTS daily_counts_empty ON daily_counts(file_id) WHERE events=0;
-- The first-copy tool calls and results of `daily_counts` once per program their call's
-- sites name, for `count --program`. Rule: docs/formats.md `daily_counts`.
CREATE TABLE IF NOT EXISTS daily_program_counts (
 file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
 day TEXT, kind TEXT NOT NULL, role TEXT NOT NULL, model TEXT, program TEXT NOT NULL,
 events INTEGER NOT NULL, failed INTEGER NOT NULL, succeeded INTEGER NOT NULL,
 denied INTEGER NOT NULL, denied_reason_unknown INTEGER NOT NULL,
 unresolved_program INTEGER NOT NULL, matching_sites INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS daily_program_counts_key ON daily_program_counts(file_id,ifnull(day,x''),kind,role,ifnull(model,x''),program);
CREATE INDEX IF NOT EXISTS daily_program_counts_program ON daily_program_counts(program,kind,day);
CREATE INDEX IF NOT EXISTS daily_program_counts_empty ON daily_program_counts(file_id) WHERE events=0;
-- One row per line of a shell log: a command a person typed in an interactive shell, with
-- no arguments. `command` is `?` for a word that names no command. An alias is its own
-- `command`, with the subcommand its definition names or, when it names only a command, the
-- word typed after it; a NULL `subcommand` means none was captured. `exit_code` is NULL for
-- every command of a line with a pipe, list, grouping, or `!`. Rule: docs/formats.md
-- `typed_commands`.
CREATE TABLE IF NOT EXISTS typed_commands (
 file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE, line_no INTEGER NOT NULL,
 day TEXT NOT NULL, command TEXT, subcommand TEXT, exit_code INTEGER, dir TEXT,
 PRIMARY KEY(file_id,line_no)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS typed_commands_day ON typed_commands(day);
PRAGMA user_version=17;
