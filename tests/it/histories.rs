//! Whatever agents do to their logs, and whenever these are archived, an index
//! refreshed after each step holds what a new one does, and its derived rows
//! equal their definitions.

use crate::{derived::assert_derived, packs::Home};
use serde_json::json;
use sessidx::{archive, source};
use std::{fs, io::Read, thread};

/// About five seconds of them.
const SEEDS: u64 = 12;
const STEPS: usize = 12;

/// The logs of Claude Code, Codex, and Pi. Codex has one of each name.
const LOGS: [&[&str]; 3] = [
    &[
        ".claude/projects/p/a.jsonl",
        ".claude/projects/p/b.jsonl",
        ".claude/projects/p/agent-x.jsonl",
        ".claude/projects/q/agent-x.jsonl",
    ],
    &[
        ".codex/sessions/a.jsonl",
        ".codex/sessions/b.jsonl",
        ".codex/sessions/c.jsonl",
    ],
    &[
        ".pi/agent/sessions/p/a.jsonl",
        ".pi/agent/sessions/p/b.jsonl",
        ".pi/agent/sessions/q/a.jsonl",
    ],
];

/// SplitMix64: a seed gives the same history every time.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// One record. IDs, sessions, and times are few, so that logs copy each other,
/// results come before their calls, and starts come late. A pack leaves
/// `sealed` empty.
fn record(agent: usize, r: &mut Random) -> String {
    let (kind, n) = (r.below(6), r.below(6));
    let (id, call) = (format!("{kind}-{n}"), format!("t{}", r.below(3)));
    let session = r.of(&["s0", "s1"]);
    let word = r.of(&["alpha", "太长 beta", "permission denied", ""]);
    let sealed = r.of(&["", "Zm9v", "Zm9vYmFy"]);
    let failed = r.of(&[true, false]);
    let stop = r.of(&[None, Some("end_turn")]);
    let command = r.of(&[
        "ls",
        "git status && rg x",
        "cd /a; cargo test | head",
        "echo 'open",
        "$X y",
    ]);
    #[rustfmt::skip]
    let mut record = match (agent, kind) {
        (0, 0) => json!({"type":"user","uuid":id,"message":{"role":"user","content":word}}),
        (0, 1) => json!({"type":"user","uuid":id,"agentId":"sub","message":{"role":"user","content":word}}),
        (0, 2) => json!({"type":"assistant","uuid":id,"message":{"role":"assistant","content":[{"type":"tool_use","id":call,"name":"Bash","input":{"command":command}}]}}),
        (0, 3) => json!({"type":"user","uuid":id,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":call,"is_error":failed,"content":word}]}}),
        (0, _) => json!({"type":"assistant","uuid":id,"message":{"id":call,"role":"assistant","model":"m","stop_reason":stop,"usage":{"input_tokens":n,"output_tokens":2},"content":[{"type":"thinking","thinking":"plan","signature":sealed},{"type":"text","text":word}]}}),
        (1, 0) => json!({"type":"session_meta","payload":{"id":session,"source":"cli"}}),
        (1, 1 | 2) => json!({"type":"response_item","payload":{"type":"function_call","call_id":call,"name":"exec_command","arguments":json!({"cmd":command}).to_string()}}),
        (1, 3) => json!({"type":"response_item","payload":{"type":"function_call_output","call_id":call,"output":format!("Process exited with code {}", u8::from(failed))}}),
        (1, 4) => json!({"type":"response_item","payload":{"type":"reasoning","summary":[],"encrypted_content":sealed}}),
        (1, _) => json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":word}]}}),
        (_, 0) => json!({"type":"session","id":session,"cwd":"/synthetic"}),
        (_, 1 | 2) => json!({"type":"message","id":id,"message":{"role":"assistant","content":[{"type":"toolCall","id":call,"name":"bash","arguments":{"command":command}}]}}),
        (_, 3) => json!({"type":"message","id":id,"message":{"role":"toolResult","toolCallId":call,"isError":failed,"content":word}}),
        (_, _) => json!({"type":"message","id":id,"message":{"role":"assistant","usage":{"input":n,"output":2},"content":[{"type":"thinking","thinking":"plan","thinkingSignature":sealed},{"type":"text","text":word}]}}),
    };
    if agent == 0 {
        record["sessionId"] = json!(session);
    }
    if r.below(6) > 0 {
        let (day, second) = (1 + r.below(2), r.below(9));
        record["timestamp"] = json!(format!("2026-10-0{day}T00:00:0{second}Z"));
    }
    format!("{record}\n")
}

/// Does one thing to one log that agents do to theirs.
fn change(home: &Home, r: &mut Random) {
    let agent = r.below(3);
    let log = r.of(LOGS[agent]);
    // Where Codex has it, and where it moves it to.
    let mut places = [
        log.to_owned(),
        log.replace("x/sessions", "x/archived_sessions"),
    ];
    if source::metadata(&home.path(&places[1])).is_ok() {
        places.reverse();
    }
    let [log, elsewhere] = places;
    let mut text = String::new();
    if let Some(source) = source::open(&home.path(&log)).unwrap() {
        let mut records = source.records_from(0).unwrap();
        records.read_to_string(&mut text).unwrap();
    }
    // A line that was left half written ends before the next one.
    let mut lines: Vec<_> = text.lines().map(|line| format!("{line}\n")).collect();
    let at = r.below(lines.len() + 1);
    let mut to = Some((log.clone(), ""));
    let what = r.below(12);
    match (what, agent) {
        (0..=4, _) => lines.extend((0..=r.below(4)).map(|_| record(agent, r))),
        (5, _) => lines.truncate(at),
        (6, _) => {
            if let Some(line) = lines.get_mut(at) {
                *line = record(agent, r);
            }
        }
        (7, _) => lines.insert(at, r.of(&["not json\n", "\n", "{}\n"]).to_owned()),
        (8, _) => {
            let whole: Vec<_> = record(agent, r).chars().collect();
            lines.push(whole[..whole.len() / 2].iter().collect());
        }
        (9, 1) => to = Some((log.clone(), ".zst")),
        (10, 1) => to = Some((elsewhere, "")),
        _ => to = None,
    }
    // A line before the end changes only in a new file: in one that also grew
    // in place it is not seen. Rule: docs/formats.md `record_comparison`.
    let in_place =
        to.as_ref() == Some(&(log.clone(), "")) && !matches!(what, 6 | 7) && r.below(2) == 0;
    let _ = fs::remove_file(home.path(&format!("{log}.zst")));
    if !in_place {
        // Kept until the next one, since Linux gives a freed inode to the next file.
        let _ = fs::rename(home.path(&log), home.path("replaced"));
    }
    if let Some((log, form)) = to {
        let mut bytes = lines.concat().into_bytes();
        if form == ".zst" {
            bytes = zstd::encode_all(&bytes[..], 3).unwrap();
        }
        // At a time of its own: rewritten to the same length at the old one,
        // a log can keep its old events when only a pack holds it. Rule:
        // docs/formats.md `packed_places`.
        home.write(&format!("{log}{form}"), bytes);
    }
}

/// Names a step when anything fails in it.
struct Step(String);

impl Drop for Step {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("failed at {}", self.0);
        }
    }
}

fn history(seed: u64) {
    let home = Home::new();
    fs::create_dir(home.archive()).unwrap();
    let mut store = home.store("index.db", true);
    let mut r = Random(seed);
    for step in 0..STEPS {
        let step = Step(format!("step {step} of seed {seed}"));
        for _ in 0..=r.below(4) {
            if r.below(5) > 0 {
                change(&home, &mut r);
            } else {
                archive::pack(&home.archive(), &home.roots, true).unwrap();
            }
        }
        home.settle(&mut store);
        assert_derived(&store, &step.0);
        home.assert_fresh(&store);
    }
}

#[test]
fn any_history_leaves_what_a_new_index_holds() {
    thread::scope(|scope| {
        for first in 0..4 {
            scope.spawn(move || (first..SEEDS).step_by(4).for_each(history));
        }
    });
}
