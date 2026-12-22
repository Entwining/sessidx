# Copilot CLI store

GitHub Copilot CLI 1.0.129, 2026-12-22, no account: `COPILOT_PROVIDER_BASE_URL` to a scripted model on loopback, `COPILOT_OFFLINE=true`, a fake key, new HOME.

| Session | How | What |
| --- | --- | --- |
| `cli` | `-p`, then `--resume=<id> -p` | shell success, a made-up token in output, exit 3 and `view` in one reply, `edit`; a `task` subagent (its records carry `agentId` in this log) |
| `turns` | `-p`, `--resume`, `--headless --stdio` JSON-RPC | a turn taken back by `session.history.truncate` (12 events removed), a later turn, then `/compact` |
| `fork` | `sessions.fork` of `turns`, before its compaction | repeats the source's events with the same ids, adds `session.info` `fork`, one turn of its own |
| `acp` | `--acp` | exit 3 and `view`; `rm -r` rejected by the client (the turn ends); an `async` shell call and `read_bash`; a 503 that was retried; a 400; a call whose process group was killed |
| `denials` | `-p --deny-tool='shell(rm)'`, then `--resume=<id> -p` with a user `preToolUse` hook | `rm -r` denied by the rule beside an `echo` that ran; an `echo` denied by the hook with a reason |
| `deleted` | `-p`, then `session.delete` | not here: its directory (`events.jsonl`, `workspace.yaml`, `checkpoints/index.md`, `rewind-file-snapshots/tracking.json`, lock files) and its rows in `session-store.db` went |

`session.system.message` and `instruction.update` texts are invented (lines: cli 4, 6, 48; turns 4, 6; fork 4, 6, 29; acp 3, 5; denials 4, 6; re-serialized). All other lines are the program's, with paths rewritten to `/Users/dev` and `/Users/dev/demo`.

`session-store.db` is left out: the store holds what a reader of `events.jsonl` opens. In the run it still held the taken-back turn (`turns.user_message` "Note the quince."); deleting removed one row each from `sessions`, `turns`, `search_index` and two from `assistant_usage_events`. `checkpoints/`, `rewind-file-snapshots/` and `logs/` are left out too.

Not held: a declined call at a terminal prompt (`-p` has none); automatic compaction.
A test may truncate a copy of a log to imitate `session.history.truncate`, which rewrites the file and leaves no record.

`truth.json` states what an index has to hold, in the form that `tests/it/stores.rs` describes; it was checked against the script, the endpoint's request log and the client's answers. The subagent has no session of its own, so its events are listed in `cli`; the deleted session stands in `absent`.

## Every file (bytes)

```
  29221  store/.copilot/session-state/0a951796-88a3-47dd-91b8-6af8ab7c286f/events.jsonl
    260  store/.copilot/session-state/0a951796-88a3-47dd-91b8-6af8ab7c286f/workspace.yaml
  27386  store/.copilot/session-state/234a3143-c1fa-44d2-8156-30b553021f36/events.jsonl
    268  store/.copilot/session-state/234a3143-c1fa-44d2-8156-30b553021f36/workspace.yaml
  32030  store/.copilot/session-state/6f0bacc0-67fe-42d5-b603-b47cbb10b1fa/events.jsonl
    267  store/.copilot/session-state/6f0bacc0-67fe-42d5-b603-b47cbb10b1fa/workspace.yaml
  46385  store/.copilot/session-state/e8cb890d-8b10-4c90-bf02-11caa70cbf71/events.jsonl
    275  store/.copilot/session-state/e8cb890d-8b10-4c90-bf02-11caa70cbf71/workspace.yaml
  44825  store/.copilot/session-state/f29bfd34-5e8b-47dc-acec-86fe749baa26/events.jsonl
    275  store/.copilot/session-state/f29bfd34-5e8b-47dc-acec-86fe749baa26/workspace.yaml
  12407  truth.json
```
