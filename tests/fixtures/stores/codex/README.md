# Codex store

Codex 0.178.0 through `codex-acp` 2.16.1. Two rollouts: the ACP session and the `guardian_review` thread that judged the escalated call and denied it.
Turns: shell success, exit 3 and `cat` in one reply, an edit by `sed`; the denied call; a call whose process group was killed.

Made 2026-12-22 against a scripted model on loopback (fake key, new HOME).
Paths were rewritten to `/Users/dev` and `/Users/dev/demo`, also inside directory names. `truth.json` states what an index has to hold, in the form that `tests/it/stores.rs` describes; it was checked against the script, the endpoint's request log and the client's answers.
Lines not named below are byte for byte what the program wrote, apart from the paths. The named lines were parsed and serialized again.

The machine it was made on has an automatic reviewer decide about escalated calls, so the client was never asked: the decline is the reviewer's, not a person's or the client's.
Main rollout lines 1, 3, 4, 11, 48, 54, 66 and reviewer lines 1, 3, 8 were changed: system prompts, developer instructions, the skills list and the reviewer's framing are invented sentences (its one-line section markers are kept); a hook's reminder is `Invented hook reminder: count the figs twice.`; the advice after a refusal (line 54) is invented, the marker before it is unchanged.
`session_index.jsonl` names only the reviewer thread.
Not here: a background command, compaction, subagent asked by the model, fork. Codex's SQLite files were left out.

## Every file (bytes)

```
    121  store/.codex/session_index.jsonl
  46379  store/.codex/sessions/2026/12/22/rollout-2026-12-22T09-06-28-01a29d00-8d55-7130-9a55-8231525dab4c.jsonl
  17269  store/.codex/sessions/2026/12/22/rollout-2026-12-22T09-06-29-01a29d00-8eb9-74f1-b904-a59d688702ba.jsonl
   5364  truth.json
```
