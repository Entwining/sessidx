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
-- The sealed packs of the archive. Only a pack with the same manifest can supply its logs.
-- `settled` is the sum of the parser versions under which every log in it was found to be read,
-- from the agent's file or from a pack, and 0 while one may not be. Rule: docs/formats.md
-- `packed_log`.
CREATE TABLE IF NOT EXISTS packs (
 id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE,
 manifest_hash BLOB NOT NULL, sealed_at TEXT NOT NULL DEFAULT '', settled INTEGER NOT NULL DEFAULT 0
) STRICT;
-- Every copy of a log that a pack holds, whether or not the agent's file is still there: its
-- original path, and where its bytes lie in the decoded pack. `modified` is when the file it was
-- made of had been written, as `files.stamp` states it, and `emptied` how many bytes the values had
-- that the pack leaves empty. Within a source, `key` matches copies by file name for agents
-- that move logs and by path for others. Rules: docs/formats.md `packed_log`, `packed_places`,
-- `packed_moved`.
CREATE TABLE IF NOT EXISTS pack_members (
 pack_id INTEGER NOT NULL REFERENCES packs(id) ON DELETE CASCADE, byte_off INTEGER NOT NULL,
 byte_len INTEGER NOT NULL, modified TEXT NOT NULL, emptied INTEGER NOT NULL,
 source TEXT NOT NULL, path TEXT NOT NULL, key TEXT NOT NULL,
 PRIMARY KEY(pack_id,byte_off)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pack_members_path ON pack_members(path);
CREATE INDEX IF NOT EXISTS pack_members_key ON pack_members(key);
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
 state_json TEXT NOT NULL DEFAULT 'null',    -- what a log's parser carries to the next record; the shell log's last line
 pack_id INTEGER REFERENCES packs(id),       -- the pack whose copy its rows describe, once the agent's file is gone
 key TEXT NOT NULL DEFAULT ''                -- matches pack_members.key within the same source
) STRICT;
-- A refresh reads the files that are not in a pack, and of all it sums the errors and counts the
-- last lines without an end.
CREATE INDEX IF NOT EXISTS files_pack ON files(pack_id);
CREATE INDEX IF NOT EXISTS files_key ON files(key);
CREATE INDEX IF NOT EXISTS files_parse_errors ON files(parse_errors) WHERE parse_errors>0;
CREATE INDEX IF NOT EXISTS files_deferred_tail ON files(status) WHERE status='deferred_tail';
-- What each directory below the session roots held when it was last read, and how it looked before
-- that: the names of the possible logs in it and of its directories, each ended by `/`. Rule:
-- docs/formats.md `stored_list`.
CREATE TABLE IF NOT EXISTS listed_directories (
 path TEXT PRIMARY KEY, logs BLOB NOT NULL, directories BLOB NOT NULL,
 dev INTEGER NOT NULL, inode INTEGER NOT NULL, size INTEGER NOT NULL, stamp TEXT NOT NULL
) STRICT, WITHOUT ROWID;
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
-- An agent's newest sessions, which every answer looks at. Rule: docs/formats.md `source_changed`.
CREATE INDEX IF NOT EXISTS transcripts_agent ON transcripts(agent,started_at);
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
-- A text of more than 8 KiB, once however many events have it. `digest`, the first 8 bytes of
-- its SHA-256, only finds the rows to compare with. Rule: docs/formats.md `long_texts`.
CREATE TABLE IF NOT EXISTS long_texts (
 id INTEGER PRIMARY KEY, digest BLOB NOT NULL CHECK(length(digest)=8), text TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS long_texts_digest ON long_texts(digest);
-- `long_id` stands before `text` so that a deletion reads it without the text.
CREATE TABLE IF NOT EXISTS event_texts (
 event_id INTEGER PRIMARY KEY REFERENCES event_rows(id) ON DELETE CASCADE,
 long_id INTEGER REFERENCES long_texts(id), truncated INTEGER NOT NULL,
 text TEXT CHECK((text IS NULL)=(long_id IS NOT NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS event_texts_long ON event_texts(long_id) WHERE long_id IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS event_texts_delete AFTER DELETE ON event_texts WHEN old.long_id IS NOT NULL
 BEGIN DELETE FROM long_texts WHERE id=old.long_id AND NOT EXISTS(SELECT 1 FROM event_texts WHERE long_id=old.long_id); END;
-- Message/input text already lives in the tables above; FTS retains tokens and positions only, and
-- none of the text an agent's program injected. Rule: docs/formats.md `search_injected_text`.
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
-- The relations `sql` reads. A view takes the place of its rows, after their own ID, from
-- `transcripts`: agent, session_id, session_kind, transcript_id, path, cwd, line_no, ts,
-- model. The body columns are subqueries so that a query that does not name them never
-- reads them. SQLite cannot flatten a join into the right side of a `LEFT JOIN`, so
-- `events`, `requests`, `commands`, and `denials` each have a private `_base` view of one
-- table, and `sql` reads that with the transcript's columns as subqueries where SQLite
-- would materialize the join. Aliases inside views start with the view's name, because
-- plans quote them. Rule: docs/formats.md `sql_join_views`.
CREATE VIEW IF NOT EXISTS sessions AS
 SELECT sessions_row.agent,sessions_row.session_id,sessions_row.parent_session_id,sessions_row.session_kind,
 sessions_row.id AS transcript_id,sessions_row.path,sessions_row.cwd,sessions_row.started_at,sessions_row.min_ts,sessions_row.max_ts,
 (SELECT sessions_file.pack_id IS NOT NULL FROM files sessions_file WHERE sessions_file.id=sessions_row.file_id) AS archived
 FROM transcripts sessions_row;
-- The text of each event that has one, wherever it is stored. The cast gives the expression
-- the type of the columns it reads.
CREATE VIEW IF NOT EXISTS events_text_base AS
 SELECT events_text.event_id,events_text.truncated,
 CAST(coalesce(events_text.text,(SELECT events_long_text.text FROM long_texts events_long_text WHERE events_long_text.id=events_text.long_id)) AS TEXT) AS text
 FROM event_texts events_text;
CREATE VIEW IF NOT EXISTS events_base AS
 SELECT events_row.id,events_row.transcript_id,events_row.line_no,events_row.ordinal,events_row.ts,events_row.model,
 events_row.role,events_row.synthetic,events_row.kind,events_row.tool,events_row.ok,events_row.ok_source,
 events_row.exit_code,events_row.call_event_id,
 (SELECT events_text.text FROM events_text_base events_text WHERE events_text.event_id=events_row.id) AS text,
 coalesce((SELECT events_text.truncated FROM event_texts events_text WHERE events_text.event_id=events_row.id),0) AS text_truncated,
 events_row.canonical
 FROM event_rows events_row;
CREATE VIEW IF NOT EXISTS events AS
 SELECT events_row.id,events_session.agent,events_session.session_id,events_session.session_kind,
 events_row.transcript_id,events_session.path,events_session.cwd,events_row.line_no,events_row.ordinal,events_row.ts,events_row.model,
 events_row.role,events_row.synthetic,events_row.kind,events_row.tool,events_row.ok,events_row.ok_source,
 events_row.exit_code,events_row.call_event_id,events_row.text,events_row.text_truncated,events_row.canonical
 FROM events_base events_row JOIN transcripts events_session ON events_session.id=events_row.transcript_id;
-- A command site and a denial carry their event's place, outcome, and first-copy flag. The
-- event is joined with `JOIN`, so that a lookup by one transcript starts there.
CREATE VIEW IF NOT EXISTS commands_base AS
 SELECT commands_row.event_id,commands_row.site,
 (SELECT commands_event.transcript_id FROM event_rows commands_event WHERE commands_event.id=commands_row.event_id) AS transcript_id,
 (SELECT commands_event.line_no FROM event_rows commands_event WHERE commands_event.id=commands_row.event_id) AS line_no,
 (SELECT commands_event.ts FROM event_rows commands_event WHERE commands_event.id=commands_row.event_id) AS ts,
 (SELECT commands_event.model FROM event_rows commands_event WHERE commands_event.id=commands_row.event_id) AS model,
 commands_row.program,commands_row.argv_json,
 (SELECT commands_event.ok FROM event_rows commands_event WHERE commands_event.id=commands_row.event_id) AS ok,
 (SELECT commands_event.canonical FROM event_rows commands_event WHERE commands_event.id=commands_row.event_id) AS canonical
 FROM command_rows commands_row;
CREATE VIEW IF NOT EXISTS commands AS
 SELECT commands_row.event_id,commands_row.site,commands_session.agent,commands_session.session_id,commands_session.session_kind,
 commands_event.transcript_id,commands_session.path,commands_session.cwd,commands_event.line_no,commands_event.ts,commands_event.model,
 commands_row.program,commands_row.argv_json,commands_event.ok,commands_event.canonical
 FROM command_rows commands_row JOIN event_rows commands_event ON commands_event.id=commands_row.event_id
 LEFT JOIN transcripts commands_session ON commands_session.id=commands_event.transcript_id;
CREATE VIEW IF NOT EXISTS denials_base AS
 SELECT denials_row.event_id,
 (SELECT denials_event.call_event_id FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS call_event_id,
 (SELECT denials_event.transcript_id FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS transcript_id,
 (SELECT denials_event.line_no FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS line_no,
 (SELECT denials_event.ts FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS ts,
 (SELECT denials_event.model FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS model,
 denials_row.source,denials_row.class,denials_row.producer,denials_row.reason_id,
 (SELECT denials_event.ok FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS ok,
 (SELECT denials_event.canonical FROM event_rows denials_event WHERE denials_event.id=denials_row.event_id) AS canonical
 FROM denial_rows denials_row;
CREATE VIEW IF NOT EXISTS denials AS
 SELECT denials_row.event_id,denials_event.call_event_id,denials_session.agent,denials_session.session_id,denials_session.session_kind,
 denials_event.transcript_id,denials_session.path,denials_session.cwd,denials_event.line_no,denials_event.ts,denials_event.model,
 denials_row.source,denials_row.class,denials_row.producer,denials_row.reason_id,denials_event.ok,denials_event.canonical
 FROM denial_rows denials_row JOIN event_rows denials_event ON denials_event.id=denials_row.event_id
 LEFT JOIN transcripts denials_session ON denials_session.id=denials_event.transcript_id;
-- One row per model request.
CREATE VIEW IF NOT EXISTS requests_base AS
 SELECT requests_row.id AS request_id,requests_row.transcript_id,requests_row.line_no,requests_row.ts,requests_row.model,
 requests_row.route,requests_row.route_source,requests_row.uncached_input_tokens,requests_row.cache_read_tokens,
 requests_row.cache_write_tokens,requests_row.cache_write_5m_tokens,requests_row.cache_write_1h_tokens,
 requests_row.output_tokens,requests_row.reasoning_tokens
 FROM request_rows requests_row WHERE requests_row.canonical=1;
CREATE VIEW IF NOT EXISTS requests AS
 SELECT requests_row.request_id,requests_session.agent,requests_session.session_id,requests_session.session_kind,
 requests_row.transcript_id,requests_session.path,requests_session.cwd,requests_row.line_no,requests_row.ts,requests_row.model,
 requests_row.route,requests_row.route_source,requests_row.uncached_input_tokens,requests_row.cache_read_tokens,
 requests_row.cache_write_tokens,requests_row.cache_write_5m_tokens,requests_row.cache_write_1h_tokens,
 requests_row.output_tokens,requests_row.reasoning_tokens
 FROM requests_base requests_row JOIN transcripts requests_session ON requests_session.id=requests_row.transcript_id;
-- One row per model pass of a request: the passes its record lists, or the request itself
-- as pass 0 of no kind when it lists none. Rule: docs/formats.md `claude_usage_passes`.
CREATE VIEW IF NOT EXISTS request_passes AS
 SELECT request_passes_request.id AS request_id,request_passes_pass.pass,request_passes_pass.kind,
 request_passes_session.agent,request_passes_session.session_id,request_passes_session.session_kind,
 request_passes_request.transcript_id,request_passes_session.path,request_passes_session.cwd,
 request_passes_request.line_no,request_passes_request.ts,request_passes_pass.model,
 request_passes_request.route,request_passes_request.route_source,
 request_passes_pass.uncached_input_tokens,request_passes_pass.cache_read_tokens,request_passes_pass.cache_write_tokens,
 request_passes_pass.cache_write_5m_tokens,request_passes_pass.cache_write_1h_tokens,request_passes_pass.output_tokens,
 NULL AS reasoning_tokens
 FROM request_rows request_passes_request
 JOIN pass_rows request_passes_pass ON request_passes_pass.request_id=request_passes_request.id
 JOIN transcripts request_passes_session ON request_passes_session.id=request_passes_request.transcript_id
 WHERE request_passes_request.canonical=1
 UNION ALL
 SELECT request_passes_request.id,0,NULL,
 request_passes_session.agent,request_passes_session.session_id,request_passes_session.session_kind,
 request_passes_request.transcript_id,request_passes_session.path,request_passes_session.cwd,
 request_passes_request.line_no,request_passes_request.ts,request_passes_request.model,
 request_passes_request.route,request_passes_request.route_source,
 request_passes_request.uncached_input_tokens,request_passes_request.cache_read_tokens,request_passes_request.cache_write_tokens,
 request_passes_request.cache_write_5m_tokens,request_passes_request.cache_write_1h_tokens,request_passes_request.output_tokens,
 request_passes_request.reasoning_tokens
 FROM request_rows request_passes_request
 JOIN transcripts request_passes_session ON request_passes_session.id=request_passes_request.transcript_id
 WHERE request_passes_request.canonical=1
 AND NOT EXISTS (SELECT 1 FROM pass_rows request_passes_pass WHERE request_passes_pass.request_id=request_passes_request.id);
-- One row per first copy of a record stating that a request failed, read from its rows
-- outward. Rule: docs/formats.md `request_errors`.
CREATE VIEW IF NOT EXISTS request_errors AS
 SELECT request_errors_session.agent,request_errors_session.session_id,request_errors_session.session_kind,
 request_errors_row.transcript_id,request_errors_session.path,request_errors_session.cwd,
 request_errors_row.line_no,request_errors_row.ts,request_errors_row.model,
 request_errors_row.source,request_errors_row.http_status,request_errors_row.code,request_errors_row.retry_attempt,
 request_errors_row.route,request_errors_row.route_source
 FROM error_rows request_errors_row
 CROSS JOIN transcripts request_errors_session ON request_errors_session.id=request_errors_row.transcript_id
 WHERE request_errors_row.canonical=1;
-- One row per compaction, from its first copy, read from the compactions outward, with
-- the `requests` row of the request that wrote it. Rules: docs/formats.md `usage_count_work`,
-- `codex_compaction_request`.
CREATE VIEW IF NOT EXISTS compactions AS
 SELECT compactions_session.agent,compactions_session.session_id,compactions_session.session_kind,
 compactions_row.transcript_id,compactions_session.path,compactions_session.cwd,
 compactions_row.line_no,compactions_row.ts,compactions_row.model,compactions_row.trigger,
 compactions_row.tokens_before,compactions_row.tokens_after,
 (SELECT compactions_request.id FROM request_rows compactions_request
  WHERE compactions_request.native_id=compactions_row.request_native_id AND compactions_request.canonical=1) AS request_id
 FROM compaction_rows compactions_row CROSS JOIN transcripts compactions_session ON compactions_session.id=compactions_row.transcript_id
 WHERE compactions_row.canonical=1;
CREATE VIEW IF NOT EXISTS typed_commands AS
 SELECT typed_commands_row.line_no,typed_commands_row.day,typed_commands_row.command,typed_commands_row.subcommand,
 typed_commands_row.exit_code,typed_commands_row.dir FROM typed_rows typed_commands_row;
PRAGMA user_version=20;
