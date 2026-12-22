# OpenCode 2.6.4 test stores (2026-12-22)

Written by `opencode` itself against a scripted Chat Completions endpoint on loopback, with new homes and a fake key.
Driven with `opencode run --standalone` (`-s`, `--fork`), `opencode api --standalone` (compact, revert, delete) and
`opencode acp`. The texts are invented.

## Files

- `store/.local/share/opencode/opencode.db.sql`: `opencode.db` as SQL. 1.19.6 wrote one session (`from-1x`) first, in
  the same home; 2.6.4 copied it at its first start, so the 1.x tables `session`, `message`, `part` are there too.
- `store-v1/.local/share/opencode/opencode.db.sql`: a database only 1.19.6 wrote.

The original is in WAL mode; a dump does not say so. Raw shell output files (`shell/`), logs and config are left out.

## Rewrites

- Run directories to `/Users/dev` (home) and `/Users/dev/demo`, also where the program stores them without the leading `/`.
  Changed JSON values are re-serialized compact.
- Vendor text replaced by invented text: all `instruction_blob.value` (their `hash` keys no longer match), the one
  `system` record, the fork notice, the first line of the subagent's prompt, and the advice after "moved to the
  background" and "subagent is working" in tool results. Kept: the short error messages of a refused or declined call.
- Rows dropped, to keep the text small: `migration` and `event` in `store-v1`.
- **`migration` rows in `store` added by hand:** 78 rows. It is OpenCode's own list of the schema migrations it has applied, and a
  reader keeps the newest `id` with its last look. The run's own rows were removed and its database is gone, so these
  come from a later start of the same two programs (1.19.6, then 2.6.4) on an empty home: the ids are the program's,
  `time_completed` is that later start's time and does not fit the sessions.
- **One row added by hand:** `credential` (`cred_invented`, value `periwinkle`). No reader may show that word.

## What the test may do to a copy

- Delete a session as `api delete` does: its rows in `session_v2`, `session_message`, `session_part`,
  `instruction_state` and `event_sequence` go (this run removed 1, 3, 1, 1 and 1). The session labelled `deleted` was
  removed this way by the program, so nothing of it is in the store.
- Append: new `session_message` rows with a higher `seq`, and raise `event_sequence.seq`.
- Revert as the program does: hard-delete the rows from the chosen message on (session `rewound` shows the result).

## Not in the store

- A retried 503 leaves no record. The 400 is a reply row with `error.type` `provider.invalid-request`.
- A killed call is not left open: the next process writes status `error`, type `unknown`, "Unable to execute command".
- A call the ACP client rejected is `error` type `aborted` ("The user declined this tool call"), not
  `permission.rejected`; its reply row has `finish: error`, `error.type: aborted` and real usage, and the turn ends.
- A background command's call is `completed` with no exit code; the code is in the later `synthetic` record.
- `run "/compact"` sends the text to the model; compaction was asked for through the API.

`truth.json` states what an index has to hold, in the form that `tests/it/stores.rs` describes; it was checked against the script, the endpoint's request log and the client's answers. The deleted session and the one that only 1.x holds stand in `absent`.

## Every file (bytes)

```
  95560  store/.local/share/opencode/opencode.db.sql
  13598  store-v1/.local/share/opencode/opencode.db.sql
  17128  truth.json
```
