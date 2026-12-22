# Antigravity CLI 1.6.1 test store (2026-12-22)

Written by `agy` itself against a scripted Gemini endpoint on loopback, with a new home and a fake key (no sign-in).
Driven with `agy -p`, `agy --conversation <id> -p`, the TUI in a pty (rewind), `agy acp` and `agy conversations clean`,
and in three more homes: with a `deny` rule in `settings.json`, with a `PreToolUse` hook that denies, and with
files outside the workspace and nobody to ask.
The texts are invented.

## Files

- `brain/<id>/.system_generated/logs/transcript_full.jsonl`: as written, except the rewrites below. `transcript.jsonl`,
  `logs/chunks/`, `steps/`, `tasks/`, `messages/`, `subagents/` and `history.jsonl` are left out.
- `conversations/<id>.db`: **empty placeholders**; a reader looks only at the name. The real files are protobuf
  databases that hold the vendor's prompts. They are tracked on purpose, added past `.gitignore`'s `*.db`.
- `conversations/5d0c0e1a-….pb`: empty, made by hand (the older generation).
- `conversation_summaries.db.sql`: dump of the database, `PRAGMA user_version=3` added at the top. **Dropped:** the
  full-text table `conversations_fts` and its shadow tables, which the TUI creates and which index the old paths.

`../synthetic/` is made by hand and laid over `store/` by the test of public facts: one conversation with a cut prompt and a failed request after a reply, which the store lacks.

## Rewrites

- Run directories to `/Users/dev` (home) and `/Users/dev/demo` (work), also inside the `raw_summary` protobuf blobs
  (lengths recomputed). Changed log lines are re-serialized as compact JSON.
- Vendor sentences replaced by invented ones: the preamble of every `SYSTEM_MESSAGE`, the "[Notice] …" text, the advice
  in `<USER_SETTINGS_CHANGE>`, the advice after a denial, the note after `invoke_subagent`, the checkpoint preamble and
  its note about logs.
- The three runs about denials wrote local times; they are in UTC here, like the rest.

## What the test may do to a copy

- Delete a session the way the program does: remove `conversations/<id>.db` (with `-wal`, `-shm`), `presence/<id>.lock`
  and its row in `conversation_summaries` (and the FTS rows); a parent takes its subagents with it. `brain/<id>/` stays.
  The session labelled `deleted` was removed this way by agy itself, so its log is here without a `.db`.
- Append lines to a log, reusing no `step_index` unless it imitates a rewind.
- A rewind removes rows from the `.db` only; the log appends and uses the same `step_index` again (session `rewound`).

## Not in the store, or not possible

- The HTTP 400 that ended a turn is in no log line (only the gap in `step_index`). The retried 503 **is** there, as
  `ERROR_MESSAGE` with `error_code`.
- A fork's origin is in neither the log nor the summaries; its log starts at the first turn after the fork.
- `agy -p` without `--dangerously-skip-permissions` denies the call and ends; no further model request follows.
- Automatic compaction was not produced; `/compact` was typed. ACP offers no rewind or delete here.

`truth.json` states what an index has to hold, in the form that `tests/it/stores.rs` describes; it was checked against the script, the endpoint's request log and the client's answers. The deleted conversation, the fork without a log and the `.pb` file stand in `absent`.

## Every file (bytes)

```
    660  store/.gemini/antigravity-cli/brain/0123ce41-b928-422d-9612-858bf41bdd61/.system_generated/logs/transcript_full.jsonl
   2292  store/.gemini/antigravity-cli/brain/02d92176-239b-485c-9cb1-202353374301/.system_generated/logs/transcript_full.jsonl
   1437  store/.gemini/antigravity-cli/brain/054b9e4d-b410-4c48-b946-daa137e00551/.system_generated/logs/transcript_full.jsonl
   1359  store/.gemini/antigravity-cli/brain/1332821e-4585-4d88-bdff-e016c3a70cbf/.system_generated/logs/transcript_full.jsonl
   2573  store/.gemini/antigravity-cli/brain/19f36c86-a482-4295-99e1-12c5c8a8cc43/.system_generated/logs/transcript_full.jsonl
    533  store/.gemini/antigravity-cli/brain/300fb553-f74b-4121-bc62-256de89d3770/.system_generated/logs/transcript_full.jsonl
   1637  store/.gemini/antigravity-cli/brain/338f9283-d327-4088-a5ff-6b6569ca788e/.system_generated/logs/transcript_full.jsonl
   2525  store/.gemini/antigravity-cli/brain/648b7c83-03ae-4a0c-87ce-df3ba481c14c/.system_generated/logs/transcript_full.jsonl
   1265  store/.gemini/antigravity-cli/brain/9f98fd0a-a599-4a49-af4b-b9d2dbc22c0b/.system_generated/logs/transcript_full.jsonl
   7458  store/.gemini/antigravity-cli/brain/a4dd0d2f-35b8-49b3-be50-5c7491c09156/.system_generated/logs/transcript_full.jsonl
   1555  store/.gemini/antigravity-cli/brain/af6d3134-45d3-43c9-8f2e-127750157344/.system_generated/logs/transcript_full.jsonl
   1725  store/.gemini/antigravity-cli/brain/c2dee1e1-beed-44ed-9d5c-688fc8046f0f/.system_generated/logs/transcript_full.jsonl
   1538  store/.gemini/antigravity-cli/brain/ff86e48a-b073-43a6-b244-cc39eef07459/.system_generated/logs/transcript_full.jsonl
  14096  store/.gemini/antigravity-cli/conversation_summaries.db.sql
      0  store/.gemini/antigravity-cli/conversations/02d92176-239b-485c-9cb1-202353374301.db
      0  store/.gemini/antigravity-cli/conversations/054b9e4d-b410-4c48-b946-daa137e00551.db
      0  store/.gemini/antigravity-cli/conversations/1332821e-4585-4d88-bdff-e016c3a70cbf.db
      0  store/.gemini/antigravity-cli/conversations/19f36c86-a482-4295-99e1-12c5c8a8cc43.db
      0  store/.gemini/antigravity-cli/conversations/300fb553-f74b-4121-bc62-256de89d3770.db
      0  store/.gemini/antigravity-cli/conversations/338f9283-d327-4088-a5ff-6b6569ca788e.db
      0  store/.gemini/antigravity-cli/conversations/40f7fc91-8724-4e31-ab97-04d9a2c6bfe1.db
      0  store/.gemini/antigravity-cli/conversations/5d0c0e1a-1111-4222-8333-944455556666.pb
      0  store/.gemini/antigravity-cli/conversations/648b7c83-03ae-4a0c-87ce-df3ba481c14c.db
      0  store/.gemini/antigravity-cli/conversations/9f98fd0a-a599-4a49-af4b-b9d2dbc22c0b.db
      0  store/.gemini/antigravity-cli/conversations/a4dd0d2f-35b8-49b3-be50-5c7491c09156.db
      0  store/.gemini/antigravity-cli/conversations/af6d3134-45d3-43c9-8f2e-127750157344.db
      0  store/.gemini/antigravity-cli/conversations/c2dee1e1-beed-44ed-9d5c-688fc8046f0f.db
      0  store/.gemini/antigravity-cli/conversations/ff86e48a-b073-43a6-b244-cc39eef07459.db
  16870  truth.json
```

`truth.json` states no `cwd`: only the summary database holds it, and Sessidx does not open it.
