# Claude Code store

Claude Code 2.1.347 through `claude-agent-acp` 0.118.1. One session: `session/new`, mode `default`, settings `deny: Bash(rm -rf:*)` and `ask: Bash(rm -r:*)`.
Turns: shell success, exit 3 and Read in one reply, Edit; a call rejected by the client; a call matching the deny rule; a call whose process group was killed.

Made 2026-12-22 against a scripted model on loopback (fake key, new HOME).
Paths were rewritten to `/Users/dev` and `/Users/dev/demo`, also inside directory names. `truth.json` states what an index has to hold, in the form that `tests/it/stores.rs` describes; it was checked against the script, the endpoint's request log and the client's answers.
Lines not named below are byte for byte what the program wrote, apart from the paths. The named lines were parsed and serialized again.

Lines 5-9, 12-17 and 27 held vendor text (attachments, request shape and blob, prompt snapshot). Each text is an invented sentence in the same outer tag; tool descriptions are invented and every tool input schema is `{"type":"object"}`.
The one-sentence system prompt prefix is replaced too (lines 15, 27).
Not here: a background command, compaction, subagent, fork. The title requests the agent made have no usage record in the transcript (`absent`).
One model reply is several `assistant` records with one `message.id`, each repeating the usage.

## Every file (bytes)

```
  53541  store/.claude/projects/-Users-dev-demo/72c33ef7-0e19-48e6-b362-06d75cec9847.jsonl
   5220  truth.json
```
