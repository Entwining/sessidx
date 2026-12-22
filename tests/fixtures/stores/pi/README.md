# Pi store

Pi 1.10.0 through `pi-acp` 0.0.36. One session.
Turns: shell success, exit 3 and `read` in one reply, `edit`; a call whose process group was killed.

Made 2026-12-22 against a scripted model on loopback (fake key, new HOME).
Paths were rewritten to `/Users/dev` and `/Users/dev/demo`, also inside directory names. `truth.json` states what an index has to hold, in the form that `tests/it/stores.rs` describes; it was checked against the script, the endpoint's request log and the client's answers.
Lines not named below are byte for byte what the program wrote, apart from the paths. The named lines were parsed and serialized again.

Line 4 (the `system` message) was changed: every prompt section but `cwd` and every tool description is invented, and tool parameter schemas are `{"type":"object"}`.
Pi has no permission prompt, so no call is declined. Over `pi-acp` the prompt result carries no usage; the usage is on the `assistant` records, with `input` excluding `cacheRead`.
The program put nothing into the user's role. `pi-acp`'s `session-map.json` was left out.

## Every file (bytes)

```
   7201  store/.pi/agent/sessions/--Users-dev-demo--/2026-12-22T09-03-12-295Z_01a29cfd-8da6-703b-9365-5afe25bbbf7d.jsonl
   2567  truth.json
```
