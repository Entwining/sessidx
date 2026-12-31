//! Logs whose originals are gone and that a pack of the archive holds.
//! Rules: docs/formats.md `packed_log`, `packed_moved`, `pack_trouble`.

use crate::common::{ROOM, follow, framed, more, records, serial, sessidx, snapshot, stream, text};
use serde_json::{Value, json};
use sessidx::{
    adapters::{AGY, CLAUDE, CODEX, COPILOT, PI},
    archive,
    discovery::{Root, RootKind},
    query::{self, Filters},
    store::{ArchiveDir, Refresh, Store},
};
use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

const SESSION: &str = "00000000-0000-4000-8000-000000000001";
const CLAUDE_LOG: &str = ".claude/projects/-work/00000000-0000-4000-8000-000000000001.jsonl";
const PI_LOG: &str = ".pi/agent/sessions/--work--/t_p1.jsonl";
const COPILOT_LOG: &str = ".copilot/session-state/g1/events.jsonl";
const ROLLOUT: &str = "rollout-2026-09-01T00-00-00-c1.jsonl";

/// A home with old logs of each agent whose packs hold rollouts and values
/// left empty, and an archive in it.
struct Home {
    dir: tempfile::TempDir,
    roots: Vec<Root>,
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

/// `signature` is emptied, the text and its own signature stay.
fn claude(word: &str, signature: &str) -> Value {
    json!({"type":"assistant","uuid":word,"sessionId":SESSION,"cwd":"/work","timestamp":"2026-09-01T00:00:00Z",
        "message":{"id":word,"role":"assistant","model":"m","usage":{"input_tokens":1,"output_tokens":2},"content":[
            {"type":"thinking","thinking":"plan","signature":signature},
            {"type":"text","text":word},
            {"type":"tool_use","id":format!("call-{word}"),"name":"Bash","input":{"command":"rg word src"}}]}})
}

fn rollout() -> String {
    lines(&[
        json!({"type":"session_meta","timestamp":"2026-09-01T00:00:00Z","payload":{"id":"c1","cwd":"/work","source":"cli"}}),
        json!({"type":"response_item","timestamp":"2026-09-01T00:00:01Z","payload":{"type":"reasoning","summary":[],"encrypted_content":"Zm9v"}}),
        json!({"type":"response_item","timestamp":"2026-09-01T00:00:02Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"codexword"}]}}),
    ])
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let roots = [
            (&CLAUDE, ".claude/projects"),
            (&CODEX, ".codex/sessions"),
            (&CODEX, ".codex/archived_sessions"),
            (&PI, ".pi/agent/sessions"),
            (&COPILOT, ".copilot/session-state"),
        ]
        .map(|(agent, path)| {
            let path = dir.path().join(path);
            fs::create_dir_all(&path).unwrap();
            Root {
                source: RootKind::Agent(agent),
                path,
            }
        });
        Self {
            dir,
            roots: roots.into(),
        }
    }

    /// With a session of each agent, whose files a pack holds.
    fn packed() -> Self {
        let home = Self::new();
        home.write(
            CLAUDE_LOG,
            lines(&[claude("one", "Zm9v"), claude("two", "YmFy")]),
        );
        home.write(
            &format!(".claude/projects/-work/{SESSION}/subagents/agent-a1.jsonl"),
            lines(&[json!({"type":"user","uuid":"s1","sessionId":SESSION,"agentId":"a1","isSidechain":true,"message":{"role":"user","content":format!("subword{}"," long".repeat(4_000))}})]),
        );
        let codex = zstd::encode_all(rollout().as_bytes(), 3).unwrap();
        home.write(&format!(".codex/sessions/2026/09/01/{ROLLOUT}.zst"), codex);
        home.write(
            PI_LOG,
            lines(&[
                json!({"type":"session","id":"p1","cwd":"/work"}),
                // A record too long to be read, until its signature is gone.
                json!({"type":"message","id":"m1","timestamp":"2026-09-01T00:00:00Z","message":{"role":"assistant","content":[
                    {"type":"thinking","thinking":"plan","thinkingSignature":"x".repeat(16 << 20)},{"type":"text","text":"longword"}]}}),
                json!({"type":"message","id":"m2","timestamp":"2026-09-01T00:00:01Z","message":{"role":"user","content":"piword"}}),
            ]),
        );
        home.write(
            COPILOT_LOG,
            lines(&[
                json!({"type":"session.start","id":"g1a","timestamp":"2026-09-01T00:00:00Z","data":{"sessionId":"g1","context":{"cwd":"/work"}}}),
                json!({"type":"assistant.message","id":"g1b","timestamp":"2026-09-01T00:00:01Z","data":{"content":"copilotword","reasoningText":"plan","reasoningOpaque":"Zm9v"}}),
                json!({"type":"user.message","id":"g1c","timestamp":"2026-09-01T00:00:02Z","data":{"content":"thanks"}}),
            ]),
        );
        home.pack();
        home
    }

    fn path(&self, below: &str) -> PathBuf {
        self.dir.path().join(below)
    }

    /// Writes a log last changed long ago.
    fn write(&self, below: &str, data: impl AsRef<[u8]>) {
        let path = self.path(below);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        let old = SystemTime::now() - Duration::from_secs(100 * 24 * 60 * 60);
        File::open(&path).unwrap().set_modified(old).unwrap();
    }

    fn archive(&self) -> PathBuf {
        self.path("archive")
    }

    fn pack(&self) -> PathBuf {
        let (pack, _) = archive::pack(&self.archive(), &self.roots, true, archive::FRAME).unwrap();
        pack.unwrap().pack
    }

    /// Deletes every original.
    fn delete(&self) {
        for root in &self.roots {
            fs::remove_dir_all(&root.path).unwrap();
            fs::create_dir(&root.path).unwrap();
        }
    }

    fn store(&self, name: &str, archive: bool) -> Store {
        let mut store = Store::open(&self.path(name)).unwrap();
        store.archive = archive.then(|| ArchiveDir {
            path: self.archive(),
            given: true,
        });
        store
    }

    fn refresh(&self, store: &mut Store) -> Refresh {
        store.refresh(&self.roots, false, None).unwrap()
    }

    #[track_caller]
    fn settle(&self, store: &mut Store) -> Refresh {
        let report = self.refresh(store);
        assert!(!report.stale, "{report:?}");
        report
    }

    /// The refreshed `store` holds what an index built from nothing does.
    #[track_caller]
    fn assert_fresh(&self, store: &Store) {
        let mut fresh = self.store("fresh.db", true);
        self.settle(&mut fresh);
        assert_eq!(snapshot(store), snapshot(&fresh));
        drop(fresh);
        fs::remove_file(self.path("fresh.db")).unwrap();
    }
}

/// Each log's path below the home, and whether its rows are a pack's.
fn logs(home: &Home, store: &Store) -> Vec<(String, bool)> {
    store
        .db
        .prepare("SELECT path,pack_id IS NOT NULL FROM files ORDER BY path")
        .unwrap()
        .query_map([], |r| {
            let path: String = r.get(0)?;
            let below = path.strip_prefix(home.dir.path().to_str().unwrap());
            Ok((below.unwrap()[1..].to_owned(), r.get(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn event_ids(store: &Store, log: &str) -> Vec<i64> {
    store
        .db
        .prepare("SELECT e.id FROM event_rows e JOIN transcripts t ON t.id=e.transcript_id WHERE t.path LIKE '%'||? ORDER BY e.id")
        .unwrap()
        .query_map([log], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// What `show` prints of every record of a session, as JSON text.
fn shown(store: &Store, session: &str) -> Vec<String> {
    let (records, coverage) = records(&store.db, session, 0).unwrap();
    assert!(!coverage.incomplete, "{coverage:?}");
    records.into_iter().map(|record| record.text).collect()
}

fn grep(store: &mut Store, pattern: &str) -> (Vec<String>, usize) {
    let (refs, coverage) = scan(store, pattern);
    (refs, coverage.unavailable_ranges)
}

fn scan(store: &mut Store, pattern: &str) -> (Vec<String>, query::Coverage) {
    let filters = Filters {
        agent: vec![&CLAUDE, &CODEX, &PI, &COPILOT],
        ..Filters::default()
    };
    let (hits, coverage) = query::scan(
        &mut store.db,
        pattern,
        &filters,
        100,
        None,
        ROOM,
        Duration::from_secs(60),
    )
    .unwrap();
    let refs = hits.into_iter().map(|hit| hit.reference).collect();
    (refs, coverage)
}

// Rules: packed_log
#[test]
fn a_log_is_read_from_its_pack_once_its_file_is_gone() {
    let home = Home::packed();
    let mut plain = home.store("plain.db", false);
    home.settle(&mut plain);
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    // While the files are there, the pack changes nothing.
    assert_eq!(snapshot(&store), snapshot(&plain));
    assert!(logs(&home, &store).iter().all(|(_, packed)| !packed));

    let kept = [CLAUDE_LOG, "agent-a1.jsonl", ROLLOUT, COPILOT_LOG];
    let ids = |store: &Store| kept.map(|log| event_ids(store, log));
    let before = ids(&store);
    assert!(before.iter().all(|ids| !ids.is_empty()));
    let words = "oneword|codexword|copilotword|subword|piword|\"two\"";
    let found = grep(&mut store, words);
    assert_eq!(found.1, 0);
    let codex = shown(&store, "c1");
    home.delete();
    let report = home.settle(&mut store);
    // Only the record that now fits sends its log through the parser again.
    assert_eq!((report.files_changed, report.records), (5, 2));
    assert!(logs(&home, &store).iter().all(|(_, packed)| *packed));
    home.assert_fresh(&store);
    assert_eq!(ids(&store), before);

    // The same records under the same references, but for the values left out.
    assert_eq!(grep(&mut store, words), found);
    assert_eq!(shown(&store, "a1").len(), 1);
    let now = shown(&store, "c1");
    assert_eq!((&now[0], &now[2]), (&codex[0], &codex[2]));
    assert!(now[1].contains("\"encrypted_content\":\"\""));
    // All that events say is as before, but for the record that now fits.
    let events = |store: &Store| -> Vec<String> {
        let places = ["[\"records\"", "[\"files\""];
        (snapshot(store).into_iter())
            .filter(|row| !places.iter().any(|place| row.starts_with(place)))
            .filter(|row| !row.contains("t_p1.jsonl"))
            .collect()
    };
    assert_eq!(events(&store), events(&plain));
    assert_eq!(grep(&mut store, "longword").0.len(), 1);
    assert_eq!(home.settle(&mut plain).parse_errors, 0);
    assert_eq!(logs(&home, &plain), [], "no archive was given");

    let again = home.settle(&mut store);
    assert_eq!((again.files_changed, again.records), (0, 0));
    // The pack holds them wherever the archive is moved to.
    fs::rename(home.archive(), home.path("moved")).unwrap();
    store.archive = Some(ArchiveDir {
        path: home.path("moved"),
        given: true,
    });
    assert_eq!(home.settle(&mut store).files_changed, 0);
    assert_eq!(grep(&mut store, words), found);
    // An index that has read an archive goes on with it.
    store.archive = None;
    assert_eq!(home.settle(&mut store).files_changed, 0);
    assert_eq!(grep(&mut store, words), found);
}

// Rules: packed_log, agent_identity
#[test]
fn changing_the_agent_of_a_root_does_not_let_an_older_pack_win() {
    let log = ".claude/projects/work/rollout-a.jsonl";
    for (first, second) in [(&CLAUDE, &CODEX), (&CODEX, &CLAUDE)] {
        let mut home = Home::new();
        home.roots[0].source = RootKind::Agent(first);
        home.write(log, rollout());
        home.pack();

        home.roots[0].source = RootKind::Agent(second);
        let mut store = home.store("index.db", true);
        let mut check = |source: &str, packed: bool| {
            home.settle(&mut store);
            let row: (String, bool) = store
                .db
                .query_row("SELECT source,pack_id IS NOT NULL FROM files", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!((row.0.as_str(), row.1), (source, packed));
        };
        check(second.name, false);
        home.delete();
        check(first.name, true);
        home.write(log, rollout());
        home.pack();
        home.delete();
        check(second.name, true);
        home.assert_fresh(&store);
    }
}

// Rules: packed_log
#[test]
fn a_log_that_is_back_shorter_than_its_packed_copy_keeps_no_more_rows() {
    let home = Home::new();
    let log = [claude("one", ""), claude("two", "")];
    home.write(CLAUDE_LOG, lines(&log));
    home.pack();
    home.delete();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    home.write(CLAUDE_LOG, lines(&log[..1]));
    home.settle(&mut store);
    home.assert_fresh(&store);
}

// Rules: packed_places
#[test]
fn a_log_that_is_not_the_one_packed_is_read_again_whole() {
    let home = Home::new();
    let log = |first: &str, signature: &str| {
        let plain = json!({"type":"user","uuid":"u","sessionId":SESSION,"message":{"role":"user","content":first}});
        lines(&[plain, claude("two", signature)])
    };
    let path = home.path(CLAUDE_LOG);
    let modified = || fs::metadata(&path).unwrap().modified().unwrap();
    home.write(CLAUDE_LOG, log("one", "Zm9v"));
    let packed = modified();
    home.pack();
    // Each differs from the packed one only in what is named.
    let others = [
        (
            "time",
            log("one", "YmFy"),
            packed + Duration::from_nanos(1000),
        ),
        ("length", log("one", "Zm9vYmFy"), packed),
        ("record", log("six", "Zm9v"), packed),
    ];
    for (what, data, time) in others {
        home.write(CLAUDE_LOG, data);
        (File::open(&path).unwrap()).set_modified(time).unwrap();
        let mut store = home.store(&format!("{what}.db"), true);
        home.settle(&mut store);
        fs::remove_file(&path).unwrap();
        assert!(home.settle(&mut store).records > 0, "{what}");
        home.assert_fresh(&store);
    }
}

// Rules: packed_places
#[test]
fn places_change_only_together_with_the_source_of_the_log() {
    let home = Home::packed();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    let before = snapshot(&store);
    home.delete();
    // It fails after the records of the first log were written.
    let fail = "CREATE TEMP TRIGGER cut BEFORE UPDATE OF pack_id ON files BEGIN SELECT RAISE(ABORT,'cut'); END";
    store.db.execute_batch(fail).unwrap();
    assert!(store.refresh(&home.roots, false, None).is_err());
    assert_eq!(snapshot(&store), before);
    store.db.execute_batch("DROP TRIGGER cut").unwrap();
    home.settle(&mut store);
    home.assert_fresh(&store);
}

// Rules: archive_side_files, claude_workflow_journal, copilot_session_log
#[test]
fn side_files_are_never_logs_even_when_an_earlier_pack_says_they_are() {
    let home = Home::new();
    let tree = format!(".claude/projects/-work/{SESSION}");
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    home.write(&format!("{tree}/tool-results/b.jsonl"), "{}\n");
    home.write(".copilot/session-state/g1/files/events.jsonl", "{}\n");
    let old = home.pack();
    edit_manifest(&old, &[(r#""transcript":false"#, r#""transcript":true "#)]);
    home.write(
        &format!("{tree}/subagents/workflows/run/journal.jsonl.zst"),
        zstd::encode_all(&b"{}\n"[..], 3).unwrap(),
    );
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    assert_eq!(logs(&home, &store), [(CLAUDE_LOG.to_owned(), false)]);

    let newer = home.pack();
    home.delete();
    let aside = home.path("aside");
    fs::rename(&newer, &aside).unwrap();
    home.settle(&mut store);
    assert_eq!(logs(&home, &store), [(CLAUDE_LOG.to_owned(), true)]);
    fs::rename(aside, newer).unwrap();
    home.assert_fresh(&store);
}

// Rules: pack_trouble
#[test]
fn the_agents_file_wins_over_every_pack_and_the_last_pack_over_the_others() {
    let home = Home::new();
    let log = |words: &[&str]| {
        let records: Vec<_> = words.iter().map(|word| claude(word, "Zm9v")).collect();
        lines(&records)
    };
    home.write(CLAUDE_LOG, log(&["one"]));
    let first = home.pack();
    let mut store = home.store("index.db", true);
    let mut late = home.store("late.db", true);
    home.settle(&mut store);
    home.settle(&mut late);
    let words = |store: &mut Store| grep(store, "\"text\":\"").0.len();

    // Continued after it was packed, and packed again.
    home.write(CLAUDE_LOG, log(&["one", "two"]));
    home.settle(&mut store);
    assert_eq!(words(&mut store), 2);
    home.pack();
    // Continued once more, and deleted: what no pack holds is gone.
    home.write(CLAUDE_LOG, log(&["one", "two", "three"]));
    home.settle(&mut store);
    assert_eq!(words(&mut store), 3);
    home.delete();
    home.settle(&mut store);
    assert_eq!(words(&mut store), 2);
    home.assert_fresh(&store);
    // The second pack comes in the refresh that misses the file.
    home.settle(&mut late);
    home.assert_fresh(&late);

    // A pack sealed later replaces a copy that was read from an earlier one.
    let aside = home.path("aside");
    let second = home.archive().join("0000-01-001.tar.zst");
    let packs = [first, second.clone()].map(|path| path.file_name().unwrap().to_owned());
    let listed = || {
        let mut names: Vec<_> = (fs::read_dir(home.archive()).unwrap())
            .map(|entry| entry.unwrap().path())
            .collect();
        names.sort();
        names
    };
    let last = listed().pop().unwrap();
    fs::rename(&last, &aside).unwrap();
    let mut store = home.store("order.db", true);
    home.settle(&mut store);
    assert_eq!(words(&mut store), 1);
    // Its name, which sorts before the other, says nothing of when it was sealed.
    fs::rename(&aside, &second).unwrap();
    assert_eq!(home.settle(&mut store).files_changed, 1);
    assert_eq!(words(&mut store), 2);
    home.assert_fresh(&store);
    assert_eq!(listed().len(), packs.len());

    // The upgrade kept the rows but has not read either manifest yet.
    let ids = event_ids(&store, CLAUDE_LOG);
    crate::schema::as_v19(&store);
    crate::schema::stopped(&store.path, &home.roots, false, "journal_mode=WAL");
    fs::rename(&second, &aside).unwrap();
    assert!(home.refresh(&mut store).stale);
    assert_eq!(event_ids(&store, CLAUDE_LOG), ids);
    fs::rename(&aside, &second).unwrap();
    home.settle(&mut store);
    home.assert_fresh(&store);

    // The file is back, as it was, and then goes on.
    home.write(CLAUDE_LOG, log(&["one", "two"]));
    home.settle(&mut store);
    assert_eq!(logs(&home, &store), [(CLAUDE_LOG.to_owned(), false)]);
    home.assert_fresh(&store);
    home.write(CLAUDE_LOG, log(&["one", "two", "four"]));
    home.settle(&mut store);
    home.assert_fresh(&store);
}

// Rules: packed_moved, agent_identity, refresh_budget
#[test]
fn a_rollout_that_moved_after_it_was_packed_is_one_transcript() {
    let mut home = Home::new();
    let live = format!(".codex/sessions/2026/09/01/{ROLLOUT}");
    let archived = format!(".codex/archived_sessions/{ROLLOUT}");
    // The same name says nothing about two sessions of another agent.
    let sub = |main: u8| {
        format!(
            ".claude/projects/-work/00000000-0000-4000-8000-00000000000{main}/subagents/agent-a1.jsonl"
        )
    };
    home.write(&live, rollout());
    home.write(&sub(1), lines(&[claude("one", "")]));
    home.pack();
    // Longer, so that the next pack holds the rollout at another offset.
    home.write(&sub(2), lines(&[claude("two", ""), claude("three", "")]));
    fs::remove_file(home.path(&sub(1))).unwrap();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    let subs = [(sub(1), true), (sub(2), false)];
    let with = |log: (&String, bool)| {
        let mut logs = subs.to_vec();
        logs.push((log.0.clone(), log.1));
        logs.sort();
        logs
    };
    assert_eq!(logs(&home, &store), with((&live, false)));

    fs::rename(home.path(&live), home.path(&archived)).unwrap();
    home.settle(&mut store);
    assert_eq!(logs(&home, &store), with((&archived, false)));
    home.assert_fresh(&store);
    // Only a Codex root at the new path supersedes the packed rollout.
    for agent in [&CLAUDE, &CODEX] {
        home.roots[2].source = RootKind::Agent(agent);
        home.settle(&mut store);
        home.assert_fresh(&store);
    }
    // Deleted there before that place was packed.
    let mut deleted = home.store("deleted.db", true);
    home.settle(&mut deleted);
    let aside = home.path("aside");
    fs::rename(home.path(&archived), &aside).unwrap();
    let spent = deleted
        .refresh(&home.roots, false, Some(Duration::ZERO))
        .unwrap();
    assert!(spent.stale && spent.continuation.is_some());
    assert_eq!(logs(&home, &deleted), with((&archived, false)));
    home.settle(&mut deleted);
    assert_eq!(logs(&home, &deleted), with((&live, true)));
    home.assert_fresh(&deleted);
    let mut packed = home.store("packed.db", true);
    home.settle(&mut packed);
    // Back at the other place, as when one walk met it at neither.
    fs::rename(&aside, home.path(&archived)).unwrap();
    home.settle(&mut deleted);
    assert_eq!(logs(&home, &deleted), with((&archived, false)));
    home.assert_fresh(&deleted);

    // Packed at both places, the later one counts.
    home.pack();
    fs::remove_file(home.path(&archived)).unwrap();
    home.settle(&mut packed);
    assert_eq!(logs(&home, &packed), with((&archived, true)));
    home.assert_fresh(&packed);
    home.settle(&mut store);
    assert_eq!(logs(&home, &store), with((&archived, true)));
    home.assert_fresh(&store);
    // One query reads from both packs.
    let (refs, unavailable) = grep(&mut store, "\"text\":\"(one|codexword)\"");
    assert_eq!((refs.len(), unavailable), (2, 0));
}

/// The archived path sorts first. The live copy must take over the call count.
// Rules: packed_moved
#[test]
fn a_rollout_that_is_back_from_the_archived_ones_counts_as_its_packed_copy_did() {
    let home = Home::new();
    let archived = format!(".codex/archived_sessions/{ROLLOUT}");
    let call = json!({"type":"response_item","timestamp":"2026-09-01T00:00:03Z","payload":{"type":"function_call","call_id":"c","name":"shell","arguments":"{}"}});
    home.write(&archived, rollout() + &lines(&[call]));
    home.pack();
    let aside = home.path("aside");
    fs::rename(home.path(&archived), &aside).unwrap();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    fs::rename(&aside, home.path(&format!(".codex/sessions/{ROLLOUT}"))).unwrap();
    home.settle(&mut store);
    home.assert_fresh(&store);
}

/// A walk that lists a log at another place, or cannot list that place, says
/// nothing of whether it is read there.
#[test]
fn a_rollout_has_moved_only_when_it_is_read_at_the_other_place() {
    let live = format!(".codex/sessions/2026/09/01/{ROLLOUT}");
    let archived = format!(".codex/archived_sessions/{ROLLOUT}");
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };

    // It cannot be read there, and is gone before it can.
    for read_from_pack in [true, false] {
        let home = Home::new();
        home.write(&live, rollout());
        home.pack();
        let mut store = home.store("index.db", true);
        home.settle(&mut store);
        let aside = home.path("aside");
        fs::rename(home.path(&live), &aside).unwrap();
        if read_from_pack {
            home.settle(&mut store);
        }
        let other = home.path(&archived);
        fs::rename(&aside, &other).unwrap();
        mode(&other, 0o000);
        assert!(home.refresh(&mut store).stale);
        assert_eq!(logs(&home, &store), [(live.clone(), true)]);
        fs::remove_file(&other).unwrap();
        home.settle(&mut store);
        assert_eq!(logs(&home, &store), [(live.clone(), true)]);
        home.assert_fresh(&store);
        // It is read there at last.
        home.write(&archived, rollout());
        home.settle(&mut store);
        assert_eq!(logs(&home, &store), [(archived.clone(), false)]);
        home.assert_fresh(&store);
    }

    // It was read there, and that place cannot be when the pack is.
    let home = Home::new();
    home.write(&live, rollout());
    let pack = home.pack();
    let aside = home.path("aside");
    fs::rename(&pack, &aside).unwrap();
    fs::rename(home.path(&live), home.path(&archived)).unwrap();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    fs::rename(&aside, &pack).unwrap();
    let place = home.path(".codex/archived_sessions");
    mode(&place, 0o000);
    let report = home.refresh(&mut store);
    mode(&place, 0o755);
    assert!(report.stale);
    assert_eq!(logs(&home, &store), [(archived.clone(), false)]);
    home.settle(&mut store);
    home.assert_fresh(&store);
}

// Rules: source_read, pack_replaced
#[test]
fn a_different_pack_at_the_indexed_path_calls_for_the_original() {
    let home = Home::new();
    let long = claude(&"x".repeat(8_000), "");
    home.write(CLAUDE_LOG, lines(&[claude("one", ""), long]));
    let path = home.pack();
    home.delete();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    home.write(CLAUDE_LOG, lines(&[claude("two", "")]));
    fs::rename(home.pack(), path).unwrap();
    home.delete();

    // The first record differs. The second runs past the replacement's end.
    for n in [1, 2] {
        let error = records(&store.db, &format!("{SESSION}:{n}"), 0).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("another pack has its name"), "{message}");
        assert!(
            message.contains("put it back") && !message.contains("--full"),
            "{message}"
        );
    }
    let guard = serial();
    let db = home.path("index.db");
    let out = sessidx(&guard, &db, &home.roots, &["grep", "two"])
        .output()
        .unwrap();
    let end = stream(&out, 1).pop().unwrap();
    assert_eq!(end["complete"], false);
    assert_eq!(end["stale"], true);
    assert_eq!(end["refresh"]["sources"][0]["status"], "missing");
}

// Rules: pack_trouble
#[test]
fn a_link_to_a_pack_can_be_read_but_a_fifo_needs_no_writer() {
    let guard = serial();
    let home = Home::new();
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    let pack = home.pack();
    home.delete();
    let target = home.path("target");
    fs::rename(&pack, &target).unwrap();
    std::os::unix::fs::symlink(&target, &pack).unwrap();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    assert_eq!(grep(&mut store, "one").0.len(), 1);

    fs::remove_file(&target).unwrap();
    assert!(
        crate::common::shell(&guard, r#"mkfifo "$1""#)
            .arg("sh")
            .arg(&target)
            .status()
            .unwrap()
            .success()
    );
    let (_, coverage) = scan(&mut store, "one");
    let reason = coverage.unavailable_reason.unwrap();
    assert!(reason.contains("not a regular file"), "{reason}");
}

// Rules: pack_trouble
#[test]
fn a_pack_that_is_gone_or_damaged_leaves_answers_incomplete_and_is_named() {
    let home = Home::packed();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    let pack = fs::read_dir(home.archive()).unwrap().next().unwrap();
    let pack = pack.unwrap().path();
    let trouble = |report: &Refresh| {
        assert!(report.stale && report.incomplete());
        let [trouble] = &report.sources[..] else {
            panic!("{:?}", report.sources);
        };
        assert_eq!(trouble.source, "archive");
        (json!(trouble.status), trouble.reason.clone())
    };
    let name = pack.to_str().unwrap();
    let aside = home.path("aside");
    home.delete();
    fs::rename(&pack, &aside).unwrap();
    let (status, reason) = trouble(&home.refresh(&mut store));
    assert_eq!(status, "missing");
    assert!(!reason.contains("2 packs"), "{reason}");
    fs::rename(&aside, &pack).unwrap();
    home.settle(&mut store);
    let rows = snapshot(&store);

    // Gone alone, and then with its directory.
    fs::rename(&pack, &aside).unwrap();
    let (status, reason) = trouble(&home.refresh(&mut store));
    assert_eq!(status, "missing");
    assert!(reason.contains(name) && reason.contains("put back"));
    assert_eq!(snapshot(&store), rows);
    let (hits, coverage) = records(&store.db, "c1", 0).unwrap();
    assert_eq!((hits.len(), coverage.unavailable_ranges), (3, 3));
    let (refs, searched) = scan(&mut store, "word");
    assert_eq!((refs.len(), searched.unavailable_ranges), (0, 12));
    for coverage in [coverage, searched] {
        let reason = coverage.unavailable_reason.unwrap();
        assert!(
            reason.contains(name) && reason.contains("put it back"),
            "{reason}"
        );
    }
    let first = hits[0].reference.clone();
    let error = records(&store.db, &first, 0).unwrap_err();
    assert!(format!("{error:#}").contains(name), "{error:#}");
    // A log that no pack is known to hold may be in the one that is gone.
    let mut other = home.store("other.db", true);
    home.write(CLAUDE_LOG, lines(&[claude("three", "")]));
    home.settle(&mut other);
    fs::remove_file(home.path(CLAUDE_LOG)).unwrap();
    fs::write(&pack, "no pack").unwrap();
    let (status, reason) = trouble(&home.refresh(&mut other));
    assert_eq!(status, "unreadable");
    assert!(reason.contains(name) && reason.contains("archive verify"));
    assert_eq!(logs(&home, &other), [(CLAUDE_LOG.to_owned(), false)]);
    fs::remove_file(&pack).unwrap();
    let empty = home.path("empty");
    fs::rename(home.archive(), &empty).unwrap();
    let (status, reason) = trouble(&home.refresh(&mut store));
    assert_eq!(status, "missing");
    assert!(reason.contains("mount it"));

    // A rebuild would forget them, unless the caller names what remains.
    store.archive = Some(ArchiveDir {
        path: home.archive(),
        given: false,
    });
    let refused = |store: &mut Store| {
        let error = store.refresh(&home.roots, true, None).unwrap_err();
        assert_eq!(snapshot(store), rows);
        error.to_string()
    };
    assert!(refused(&mut store).contains("restore or mount it"));
    fs::rename(&empty, home.archive()).unwrap();
    assert!(refused(&mut store).contains("put it back"));
    fs::rename(&aside, &pack).unwrap();
    assert_eq!(home.settle(&mut store).files_changed, 0);
    assert_eq!(shown(&store, "c1").len(), 3);
    home.settle(&mut other);
    home.assert_fresh(&other);

    // One frame that does not decode costs what is in it, and is said.
    let mut bytes = fs::read(&pack).unwrap();
    bytes[20] ^= 1;
    fs::write(&pack, &bytes).unwrap();
    home.settle(&mut store);
    let error = records(&store.db, &first, 0).unwrap_err();
    assert!(format!("{error:#}").contains("damaged"), "{error:#}");
    let (refs, unavailable) = grep(&mut store, "word");
    assert_eq!((refs.len(), unavailable), (0, 12));
    let mut fresh = home.store("fresh.db", true);
    let (status, reason) = trouble(&home.refresh(&mut fresh));
    assert_eq!(status, "unreadable");
    assert!(reason.contains(name));
    assert_eq!(logs(&home, &fresh), []);
    let other = home.archive().join("0000.tar.zst");
    fs::write(&other, "no pack").unwrap();
    let (_, reason) = trouble(&home.refresh(&mut fresh));
    assert!(reason.contains("0000.tar.zst") && reason.contains("2 packs"));
    fs::remove_file(&other).unwrap();

    fs::remove_file(&pack).unwrap();
    store.archive.as_mut().unwrap().given = true;
    assert!(!store.refresh(&home.roots, true, None).unwrap().stale);
    assert_eq!(snapshot(&store), Vec::<String>::new());
}

/// A rebuild drops the last copy of what a pack no longer gives, so it reads
/// each known pack first.
#[test]
fn a_rebuild_refuses_while_a_known_pack_is_damaged() {
    let home = Home::packed();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    home.delete();
    home.settle(&mut store);
    let rows = snapshot(&store);
    let pack = fs::read_dir(home.archive()).unwrap().next().unwrap();
    let pack = pack.unwrap().path();
    let sound = fs::read(&pack).unwrap();
    // In a frame of the logs, and in the table of the frames.
    for at in [20, sound.len() - 5] {
        let mut bytes = sound.clone();
        bytes[at] ^= 1;
        fs::write(&pack, &bytes).unwrap();
        for given in [true, false] {
            store.archive.as_mut().unwrap().given = given;
            let error = store.refresh(&home.roots, true, None).unwrap_err();
            let error = error.to_string();
            assert!(error.contains(pack.to_str().unwrap()), "{error}");
            assert!(error.contains("sound copy"), "{error}");
            assert_eq!(snapshot(&store), rows);
        }
    }
    // The same for an index of an earlier schema.
    store.db.execute_batch("PRAGMA user_version=18").unwrap();
    assert!(store.refresh(&home.roots, false, None).is_err());
    fs::write(&pack, &sound).unwrap();
    assert!(!store.refresh(&home.roots, false, None).unwrap().stale);
    assert_eq!(snapshot(&store), rows);
}

/// A caller who names other roots than the default need not name the archive
/// that the index reads, also when a rebuild was cut off before it read any.
#[test]
fn a_rebuild_that_is_cut_off_still_knows_its_archive() {
    let home = Home::packed();
    home.delete();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    let rows = snapshot(&store);
    store.archive = None;
    let report = store.refresh(&home.roots, true, Some(Duration::ZERO));
    assert!(report.unwrap().stale);
    assert_eq!(snapshot(&store), Vec::<String>::new());
    drop(store);
    let aside = home.path("aside");
    fs::rename(home.archive(), &aside).unwrap();
    let mut store = home.store("index.db", false);
    assert!(home.refresh(&mut store).stale);
    fs::rename(&aside, home.archive()).unwrap();
    home.settle(&mut store);
    assert_eq!(snapshot(&store), rows);

    fs::write(home.archive().join("0000.tar.zst"), "no pack").unwrap();
    let reason = home.refresh(&mut store).sources.remove(0).reason;
    let verify = format!("archive verify --archive {}", home.archive().display());
    assert!(reason.contains(&verify), "{reason}");
}

/// What only a pack held that was moved out stays missing, whatever is packed
/// after it.
// Rules: archive_name
#[test]
fn a_later_pack_does_not_stand_for_one_that_is_gone() {
    let home = Home::packed();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    home.delete();
    home.settle(&mut store);
    let pack = fs::read_dir(home.archive()).unwrap().next().unwrap();
    let pack = pack.unwrap().path();
    fs::rename(&pack, home.path("aside")).unwrap();
    home.write(
        ".claude/projects/-work/late.jsonl",
        lines(&[claude("late", "")]),
    );
    home.pack();
    home.delete();
    let report = home.refresh(&mut store);
    assert!(report.stale);
    let reason = &report.sources[0].reason;
    assert!(reason.contains(pack.to_str().unwrap()), "{reason}");
    fs::rename(home.path("aside"), &pack).unwrap();
    home.settle(&mut store);
    home.assert_fresh(&store);
}

// Rules: packed_log
#[test]
fn the_last_pack_wins_even_within_one_second() {
    for earlier in [".00000Z", ".70790Z"] {
        let home = Home::new();
        fs::create_dir(home.archive()).unwrap();
        let last = home.archive().join("a.tar.zst");
        let first = home.archive().join("b.tar.zst");
        fs::write(&last, include_bytes!("../fixtures/pack-0.0.29.tar.zst")).unwrap();
        fs::copy(&last, &first).unwrap();
        edit_manifest(&first, &[(".70796Z", earlier)]);
        let mut store = home.store("index.db", true);
        home.settle(&mut store);
        let sql = "SELECT count(*) FROM files WHERE pack_id=(SELECT id FROM packs WHERE path=?)";
        let files: i64 = (store.db)
            .query_row(sql, [last.to_string_lossy()], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 2, "{earlier}");
    }
}

/// Keep the original filename and seal time to exercise the v19 catalog.
// Rules: archive_earlier, pack_replaced, schema_replacement, pack_trouble
#[test]
fn a_pack_of_an_earlier_release_is_known_read_restored_and_added_to() {
    let home = Home::new();
    fs::create_dir(home.archive()).unwrap();
    let pack = home.archive().join("2026-12-26T032122.019Z.tar.zst");
    fs::write(&pack, include_bytes!("../fixtures/pack-0.0.29.tar.zst")).unwrap();
    let verified = archive::verify(&home.archive()).unwrap();
    assert_eq!((verified[0].members, &verified[0].error), (2, &None));

    home.write(PI_LOG, lines(&[json!({"type":"session","id":"p1"})]));
    let later = home.pack();
    let mut store = home.store("index.db", false);
    home.settle(&mut store);
    crate::schema::as_v19(&store);
    let known = "INSERT INTO packs(path,dev,inode,size,stamp,sealed_at) VALUES (?,0,0,0,'','2026-12-26T03:21:36.70796Z')";
    store.db.execute(known, [pack.to_string_lossy()]).unwrap();
    let aside = home.path("aside");
    fs::rename(&pack, &aside).unwrap();
    fs::copy(later, &pack).unwrap();
    let refused = store.refresh(&home.roots, false, None).unwrap_err();
    assert!(refused.to_string().contains("another pack has its name"));
    fs::rename(&aside, &pack).unwrap();
    // No file referred to the old pack yet, so the live Pi log stays indexed.
    assert_eq!(home.settle(&mut store).files_changed, 2);
    assert_eq!(shown(&store, SESSION).len(), 3);
    let (hits, unavailable) = grep(&mut store, "lock");
    assert_eq!((hits.len(), unavailable), (3, 0));

    let to = home.path("restored");
    let restored = archive::restore(&home.archive(), SESSION, &to, &home.roots).unwrap();
    assert_eq!((restored.len(), restored[0].members), (1, 2));

    // The live log stays put. Only the two packed logs need comparing.
    let rows = snapshot(&store);
    crate::schema::as_v19(&store);
    let report = home.settle(&mut store);
    assert_eq!((report.files_changed, report.records), (2, 0));
    assert_eq!(snapshot(&store), rows);
    assert_eq!(home.settle(&mut store).files_changed, 0);

    crate::schema::as_v19(&store);
    crate::schema::stopped(&store.path, &home.roots, false, "journal_mode=WAL");
    fs::rename(&pack, &aside).unwrap();
    assert!(home.refresh(&mut store).stale);
    assert_eq!(records(&store.db, SESSION, 0).unwrap().0.len(), 3);
    fs::rename(aside, pack).unwrap();
    assert_eq!(home.settle(&mut store).records, 0);
    assert_eq!(snapshot(&store), rows);
}

// Rules: deferred_tail
#[test]
fn a_last_line_without_an_end_is_counted_in_a_pack_too() {
    let home = Home::new();
    let whole = lines(&[claude("one", "")]);
    home.write(CLAUDE_LOG, whole.clone() + "{\"type\":\"user\"");
    home.pack();
    let mut store = home.store("index.db", true);
    assert_eq!(home.settle(&mut store).deferred_tails, 1);
    home.delete();
    // Taken over from the pack, and then with nothing to do.
    for _ in 0..2 {
        assert_eq!(home.settle(&mut store).deferred_tails, 1);
        assert_eq!(logs(&home, &store), [(CLAUDE_LOG.to_owned(), true)]);
    }
    let lock = store.lock(None).unwrap().unwrap();
    let busy = store.refresh(&home.roots, false, Some(Duration::ZERO));
    let busy = busy.unwrap();
    assert_eq!((busy.writer_busy, busy.deferred_tails), (true, 1));
    drop(lock);
    home.write(CLAUDE_LOG, whole);
    assert_eq!(home.settle(&mut store).deferred_tails, 0);
}

#[test]
fn packs_are_read_within_the_budget_and_again_by_another_parser() {
    let home = Home::packed();
    let mut store = home.store("index.db", true);
    let spent = Some(Duration::ZERO);
    home.settle(&mut store);
    let live = snapshot(&store);
    home.delete();
    let report = store.refresh(&home.roots, false, spent).unwrap();
    assert!(report.stale && report.continuation.is_some());
    assert_eq!(snapshot(&store), live);
    home.settle(&mut store);
    home.assert_fresh(&store);

    let mut new = home.store("new.db", true);
    let report = new.refresh(&home.roots, false, spent).unwrap();
    assert!(report.continuation.unwrap().ends_with(".tar.zst"));
    home.settle(&mut new);

    // As an earlier release left them.
    let wrong = "UPDATE files SET parser=1; UPDATE packs SET settled=1; DELETE FROM event_rows;";
    store.db.execute_batch(wrong).unwrap();
    let report = store.refresh(&home.roots, false, spent).unwrap();
    assert!(report.stale && report.continuation.is_some());
    assert_eq!(home.settle(&mut store).files_changed, 5);
    home.assert_fresh(&store);
    // Any parser that changes comes back to every pack.
    let settled: i64 = (store.db)
        .query_row("SELECT settled FROM packs", [], |r| r.get(0))
        .unwrap();
    let parsers = [&CLAUDE, &CODEX, &PI, &COPILOT].map(|agent| RootKind::Agent(agent).version());
    assert_eq!(settled, parsers.iter().sum::<i64>());
}

#[test]
fn a_long_log_in_a_pack_goes_on_where_the_refresh_before_it_ended() {
    let home = Home::new();
    let log: Vec<_> = (0..3_000)
        .map(|i| claude(&format!("w{i}"), "Zm9v"))
        .collect();
    home.write(CLAUDE_LOG, lines(&log));
    home.pack();
    home.delete();
    let mut store = home.store("index.db", true);
    let budget = Some(Duration::from_millis(100));
    let mut rounds = 0;
    while store.refresh(&home.roots, false, budget).unwrap().stale {
        rounds += 1;
        assert!(rounds < 1000, "no refresh gets on");
    }
    assert!(rounds > 1);
    home.assert_fresh(&store);
}

/// What goes on while the packs are not all there, for logs that are in none.
#[test]
fn a_log_in_no_known_pack_is_kept_only_while_a_pack_is_not_known() {
    let mut home = Home::packed();
    home.roots.push(Root {
        source: RootKind::Agent(&AGY),
        path: home.path(".gemini/antigravity-cli"),
    });
    let other = ".gemini/antigravity-cli/brain/s1/.system_generated/logs/transcript_full.jsonl";
    let log = ".claude/projects/-work/late.jsonl";
    let kept = |store: &Store| {
        let logs = logs(&home, store).into_iter().map(|(path, _)| path);
        let mut left = vec![];
        left.extend(logs.filter(|path| [other, log].contains(&path.as_str())));
        left
    };
    let write = || {
        let start = json!({"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>\nword\n</USER_REQUEST>"});
        home.write(".gemini/antigravity-cli/conversations/s1.db", "");
        home.write(other, lines(&[start]));
        home.write(log, lines(&[claude("late", "")]));
    };
    let gone = || {
        fs::remove_file(home.path(other)).unwrap();
        fs::remove_file(home.path(log)).unwrap();
    };
    write();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    assert_eq!(kept(&store), [log, other]);

    // The one that cannot be in a pack goes in any case.
    let pack = fs::read_dir(home.archive()).unwrap().next().unwrap();
    let (pack, aside) = (pack.unwrap().path(), home.path("aside"));
    fs::rename(&pack, &aside).unwrap();
    gone();
    assert!(home.refresh(&mut store).stale);
    assert_eq!(kept(&store), [log]);
    fs::rename(&aside, &pack).unwrap();
    home.settle(&mut store);
    assert_eq!(kept(&store), Vec::<String>::new());
    home.assert_fresh(&store);

    // An archive that cannot be listed says nothing of what it holds.
    write();
    let mut new = home.store("new.db", false);
    home.settle(&mut new);
    new.archive = home.store("index.db", true).archive;
    let mode = |mode| fs::set_permissions(home.archive(), fs::Permissions::from_mode(mode));
    mode(0o000).unwrap();
    gone();
    let report = home.refresh(&mut new);
    let refused = new.refresh(&home.roots, true, None).unwrap_err();
    mode(0o700).unwrap();
    assert!(report.sources[0].reason.contains("cannot read"));
    assert!(refused.to_string().contains("cannot be checked"));
    assert_eq!(kept(&new), [log]);
}

/// An archive that was never there keeps nothing from being rebuilt, unless
/// the caller says that it is there.
#[test]
fn an_archive_never_made_stops_a_rebuild_only_when_it_is_named() {
    let home = Home::new();
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    let mut store = home.store("index.db", true);
    let error = store.refresh(&home.roots, true, None).unwrap_err();
    assert!(error.to_string().contains("given as --archive"));
    store.archive.as_mut().unwrap().given = false;
    let report = store.refresh(&home.roots, true, None).unwrap();
    assert!(!report.stale && report.files_changed == 1, "{report:?}");
}

/// A later release can pack the logs of more agents, or write another
/// manifest. Nothing is damaged then, and only an upgrade helps.
#[test]
fn a_pack_of_a_newer_release_is_named_as_one() {
    for newer in [
        [("claude/projects", "future/projects"), ("", "")],
        [
            ("\"version\":1", "\"version\":2"),
            ("\"members\"", "\"entries\""),
        ],
    ] {
        a_newer_pack(newer);
    }
}

fn a_newer_pack(newer: [(&str, &str); 2]) {
    let home = Home::packed();
    let pack = fs::read_dir(home.archive()).unwrap().next().unwrap();
    edit_manifest(&pack.unwrap().path(), &newer);

    let mut store = home.store("index.db", true);
    let report = home.refresh(&mut store);
    assert!(report.stale && report.incomplete());
    let reason = &report.sources[0].reason;
    assert!(
        reason.contains("a newer Sessidx wrote it") && reason.ends_with("update Sessidx"),
        "{reason}"
    );
    // The logs that are still there are indexed.
    assert_eq!(logs(&home, &store).len(), 5);
}

// Rules: pack_trouble
#[test]
fn a_newer_manifest_never_calls_for_a_replacement_pack() {
    let home = Home::new();
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    let pack = home.pack();
    let mut store = home.store("index.db", true);
    home.settle(&mut store);
    edit_manifest(&pack, &[("\"version\":1", "\"version\":2")]);

    let (archive, roots) = (home.archive(), &home.roots);
    for error in [
        archive::pack(&archive, roots, true, archive::FRAME).unwrap_err(),
        archive::restore(&archive, SESSION, &home.path("out"), roots).unwrap_err(),
        store.refresh(roots, true, None).unwrap_err(),
    ] {
        let reason = format!("{error:#}");
        assert!(reason.contains(pack.to_str().unwrap()), "{reason}");
        assert!(reason.ends_with("update Sessidx"), "{reason}");
        assert!(!reason.contains("out of the archive"), "{reason}");
    }
}

/// Replaces texts of a pack's manifest by others of the same length.
fn edit_manifest(pack: &Path, changes: &[(&str, &str)]) {
    // The manifest is the last frame, before a table of eight bytes a frame.
    let bytes = fs::read(pack).unwrap();
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let table = bytes.len() - 9 - 8 * word(bytes.len() - 9);
    let last = bytes.len() - 9 - 8;
    let start = table - 8 - word(last);
    let manifest = zstd::decode_all(&bytes[start..table - 8]).unwrap();
    let manifest = String::from_utf8(manifest).unwrap();
    let changed =
        (changes.iter()).fold(manifest.clone(), |text, (old, new)| text.replace(old, new));
    assert_ne!(changed, manifest);
    let manifest = changed;
    let manifest = zstd::bulk::compress(manifest.as_bytes(), 3).unwrap();
    let length = u32::try_from(manifest.len()).unwrap().to_le_bytes();
    let parts = [
        &bytes[..start],
        &manifest,
        &bytes[table - 8..last],
        &length,
        &bytes[last + 4..],
    ];
    fs::write(pack, parts.concat()).unwrap();
}

/// Nothing that a refresh does without a change grows with the packed logs, and
/// it opens no pack: here the packs could not be opened.
#[test]
fn a_refresh_without_a_change_does_no_work_for_packed_logs() {
    let steps = |sessions: usize| {
        let home = Home::new();
        for i in 0..sessions {
            let log = json!({"type":"user","sessionId":i.to_string(),"message":{"role":"user","content":"word"}});
            home.write(&format!(".claude/projects/-work/{i}.jsonl"), lines(&[log]));
        }
        let pack = home.pack();
        home.delete();
        home.write(CLAUDE_LOG, lines(&[claude("live", "")]));
        let mut store = home.store("index.db", true);
        assert_eq!(home.settle(&mut store).files_changed, sessions + 1);

        fs::set_permissions(&pack, fs::Permissions::from_mode(0o000)).unwrap();
        // What a long history leaves the planner to choose by.
        store.db.execute_batch("ANALYZE").unwrap();
        // One refresh for the page cache of the connection.
        home.settle(&mut store);
        let count = Arc::new(AtomicUsize::new(0));
        let counter = count.clone();
        let handler = move || {
            counter.fetch_add(1, Ordering::Relaxed);
            false
        };
        store.db.progress_handler(1, Some(handler)).unwrap();
        let budget = Some(Duration::from_secs(60));
        let report = store.refresh(&home.roots, false, budget).unwrap();
        assert!(!report.stale && report.files_changed == 0, "{report:?}");
        let idle = count.swap(0, Ordering::Relaxed);
        // The same while another process writes.
        let _lock = store.lock(None).unwrap().unwrap();
        let report = store.refresh(&home.roots, false, Some(Duration::ZERO));
        assert!(report.unwrap().writer_busy);
        (idle, count.load(Ordering::Relaxed))
    };
    assert_eq!(steps(5), steps(400));
}

/// Roots of the caller's own replace the default archive too, and only an
/// answer about an agent whose logs are packed rests on one.
#[test]
fn the_default_archive_is_read_with_the_default_roots() {
    let serial = serial();
    let home = Home::packed();
    let default = home.path(".local/share/sessidx/archive");
    fs::create_dir_all(default.parent().unwrap()).unwrap();
    fs::rename(home.archive(), &default).unwrap();
    home.delete();
    let run = |db: &str, roots: &[Root], args: &[&str], exit| {
        let out = sessidx(&serial, &home.path(db), roots, args).output();
        stream(&out.unwrap(), exit)
    };
    let query = ["grep", "codexword", "--agent", "codex"];
    assert_eq!(run("index.db", &[], &query, 0).len(), 2);
    // The archive is searched for an agent that has no directory here, too.
    fs::remove_dir_all(home.path(".pi")).unwrap();
    let found = run("index.db", &[], &["grep", "piword", "--agent", "pi"], 0);
    let sources = found[1]["refresh"]["sources"].as_array().unwrap();
    assert_eq!((found.len(), sources.len()), (2, 1));
    assert_eq!(sources[0]["status"], "missing");
    let reason = sources[0]["reason"].as_str().unwrap();
    assert!(reason.contains("no log was read there"), "{reason}");
    fs::create_dir_all(home.path(".pi/agent/sessions")).unwrap();
    let none = run("roots.db", &home.roots, &query, 1);
    assert_eq!(none[0]["complete"], true);
    let archive = default.to_str().unwrap();
    let named = [&query[..], &["--archive", archive]].concat();
    assert_eq!(run("roots.db", &home.roots, &named, 0).len(), 2);

    let entry = |db: &str, exit| {
        let doctor = run(db, &[], &["doctor"], exit).remove(0);
        let sources = doctor["sources"].as_array().unwrap().clone();
        let of = |source: &str| {
            let mut entries = sources.iter().filter(|s| s["source"] == source);
            let entry = entries.next().unwrap();
            json!([entry["status"], entry["files"], entry["sessions"]])
        };
        (of("archive"), of("claude"))
    };
    let expected = (json!(["ok", 1, 5]), json!(["ok", 0, 0]));
    assert_eq!(entry("index.db", 0), expected);

    fs::rename(&default, home.path("aside")).unwrap();
    let status = |agent| {
        let query = ["search", "word", "--agent", agent];
        run("index.db", &[], &query, 1).pop().unwrap()["complete"].clone()
    };
    // No pack holds a log of Antigravity CLI.
    fs::create_dir_all(home.path(".gemini/antigravity-cli")).unwrap();
    assert_eq!((status("agy"), status("pi")), (json!(true), json!(false)));
    assert_eq!(entry("index.db", 0).0, json!(["missing", 1, 5]));
    let missing = home.path("nowhere");
    let missing = ["doctor", "--archive", missing.to_str().unwrap()];
    let end = run("new.db", &[], &missing, 0).pop().unwrap();
    let reason = end["refresh"]["sources"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("given as --archive"), "{reason}");
}

// Rules: source_read, session_archived
#[test]
fn an_archived_session_is_said_to_be_one_and_every_command_reads_it() {
    let guard = serial();
    let home = Home::packed();
    let db = home.path("index.db");
    let archive = home.archive();
    let archive = archive.to_str().unwrap();
    let read = |args: &[&str]| {
        let args = [args, &["--archive", archive]].concat();
        text(&guard, &db, &home.roots, &args).0
    };
    let json = |args: &[&str]| {
        let args = [args, &["--archive", archive]].concat();
        let out = sessidx(&guard, &db, &home.roots, &args).output().unwrap();
        stream(&out, 0)
    };
    let archived = |args: &[&str]| json(args)[0].get("archived").cloned();
    let sql = ["sql", "SELECT DISTINCT archived FROM sessions"];
    let asked = [
        &["show", "c1"][..],
        &["show", "c1:3"],
        &["search", "codexword"],
        &["search", "--session", "c1"],
    ];
    assert_eq!(archived(&sql), Some(json!(0)));
    assert!(asked.iter().all(|args| archived(args).is_none()));
    assert!(!read(&["show", "c1"]).contains("archived:"));
    home.delete();
    assert_eq!(archived(&sql), Some(json!(1)));
    assert!(asked.iter().all(|args| archived(args) == Some(json!(true))));
    assert!(read(&["show", "c1"]).contains(&format!("{ROLLOUT} (archived: ")));

    // What a page tells the caller to run reads the same archive, also over a
    // new index.
    let hint = |page: &str, before: &str| {
        let line = page.lines().find(|line| line.contains(before)).unwrap();
        line.split_once(before).unwrap().1.to_owned()
    };
    let new = |command: &str| command.replace("index.db", "new.db");
    let page = read(&["grep", "word", "--limit", "1"]);
    let command = more(framed(&page).0).unwrap().to_owned();
    assert!(
        follow(&guard, &db, &command)
            .0
            .contains("1 matching record ")
    );
    let grep = hint(&read(&["search", "encrypted_content"]), "grep does: ");
    let page = follow(&guard, &db, &new(&grep)).0;
    assert!(page.contains("1 matching record "), "{page}");
    let show = hint(&read(&["search", "c1"]), "is a session ID: ");
    let page = follow(&guard, &db, &new(&show)).0;
    assert!(page.contains("codexword"), "{page}");

    // One cause for one thing, each with what to do.
    let pack = fs::read_dir(archive).unwrap().next().unwrap();
    let pack = pack.unwrap().path();
    let mut bytes = fs::read(&pack).unwrap();
    bytes[20] ^= 1;
    fs::write(&pack, &bytes).unwrap();
    let page = read(&["show", "c1:1-3", "--raw"]);
    let status = framed(&page).0;
    assert_eq!(status.matches(" | ").count(), 0, "{status}");
    assert!(status.contains("INCOMPLETE: 3 records"), "{status}");
    assert!(status.contains("put a sound copy in its place"), "{status}");
    // A program reads it of the archive, also where every target failed.
    for (args, exit) in [
        (&["show", "c1:1-3", "--raw"][..], 0),
        (&["show", "c1:1", "c1:3", "--raw"][..], 2),
        (&["grep", "codexword"][..], 1),
    ] {
        let args = [args, &["--archive", archive]].concat();
        let out = sessidx(&guard, &db, &home.roots, &args).output().unwrap();
        let end = stream(&out, exit).pop().unwrap();
        assert_eq!(
            (&end["complete"], &end["stale"]),
            (&json!(false), &json!(true))
        );
        let sources = end["refresh"]["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 1, "{end}");
        assert_eq!(sources[0]["source"], "archive");
        assert_eq!(sources[0]["status"], "unreadable");
        let reason = sources[0]["reason"].as_str().unwrap();
        assert!(reason.contains(pack.to_str().unwrap()), "{reason}");
    }

    // Trouble that the refresh had found in another pack is a cause of its own.
    fs::write(home.archive().join("0000.tar.zst"), "no pack").unwrap();
    let page = read(&["show", "c1:1-3", "--raw"]);
    let status = framed(&page).0;
    let damaged = format!("cannot read the pack {}", pack.display());
    assert!(status.contains(&damaged), "{status}");
    assert!(status.contains("cannot read 2 packs"), "{status}");
}

/// Sessions of another directory in the default archive would be searched with
/// the user's own.
// Rules: archive_root_given, archive_name
#[test]
fn packing_other_roots_needs_an_archive_of_its_own() {
    let serial = serial();
    let home = Home::new();
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    home.write(PI_LOG, lines(&[json!({"type":"session","id":"p1"})]));
    let db = home.path("index.db");
    let run = |args: &[&str], exit| {
        let out = sessidx(&serial, &db, &home.roots, args).output().unwrap();
        stream(&out, exit)
    };
    let error = run(&["archive", "pack"], 2).remove(0);
    assert!(error["error"].as_str().unwrap().contains("--archive"));
    assert!(!home.path(".local").exists());
    let own = home.archive();
    let packed = run(&["archive", "pack", "--archive", own.to_str().unwrap()], 0);
    assert_eq!(packed.len(), 2);
    assert_eq!(packed[0]["sessions"], 2);
    let file = packed[0]["pack"].as_str().unwrap();
    assert!(Path::new(file).starts_with(own));
    assert!(file.ends_with("Z.tar.zst"));
}

// Rules: archive_root_given
#[test]
fn a_root_too_deep_to_pack_whole_sessions_stops_the_run() {
    let serial = serial();
    let home = Home::new();
    home.write(".copilot/session-state/g1/files/notes", "notes");
    let archive = home.archive();
    let args = ["archive", "pack", "--archive", archive.to_str().unwrap()];
    let run = |agent, path, exit| {
        let roots = [Root {
            source: RootKind::Agent(agent),
            path,
        }];
        let out = sessidx(&serial, &home.path("index.db"), &roots, &args)
            .output()
            .unwrap();
        stream(&out, exit).remove(0)
    };
    let refuse = |agent, path| {
        let error = run(agent, path, 2);
        let error = error["error"].as_str().unwrap();
        assert!(error.contains("--root") && error.ends_with(agent.roots[0]));
    };
    for (agent, log) in [(&CLAUDE, CLAUDE_LOG), (&COPILOT, COPILOT_LOG)] {
        home.write(log, "{}\n");
        refuse(agent, home.path(log).parent().unwrap().to_owned());
    }
    let log = format!(".codex/sessions/{ROLLOUT}");
    home.write(&log, rollout());
    let link = home.path("linked.jsonl");
    std::os::unix::fs::symlink(home.path(&log), &link).unwrap();
    refuse(&CODEX, home.path(&log));
    refuse(&CODEX, link);
    assert_eq!(fs::read_dir(&archive).unwrap().count(), 0);

    let directory = home.path("sessions");
    std::os::unix::fs::symlink(home.path(".codex/sessions"), &directory).unwrap();
    assert_eq!(run(&CODEX, directory, 0)["members"], 1);
}

// Rules: root_absolute, archive_root_given
#[test]
fn a_log_packed_by_a_relative_path_is_the_one_an_absolute_path_finds() {
    let serial = serial();
    let home = Home::new();
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    let db = home.path("index.db");
    let root = |path| {
        [Root {
            source: RootKind::Agent(&CLAUDE),
            path,
        }]
    };
    // As a process finds its directory, without links.
    let directory = fs::canonicalize(home.dir.path()).unwrap();
    let relative = root(".claude/projects".into());
    let absolute = root(directory.join(".claude/projects"));
    let run = |roots: &[Root], args: &[&str]| {
        let mut command = sessidx(&serial, &db, roots, args);
        let out = command.current_dir(home.dir.path()).output().unwrap();
        stream(&out, 0)
    };
    let up = root(".codex/../.claude/projects".into());
    run(&up, &["archive", "pack", "--archive", "archive"]);
    let query = [
        "sql",
        "SELECT path,archived FROM sessions",
        "--archive",
        "archive",
    ];
    let rows = run(&absolute, &query);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["path"], json!(directory.join(CLAUDE_LOG)));
    assert_eq!(run(&relative, &query)[0], rows[0]);
    assert_eq!(run(&up, &query)[0], rows[0]);
    let doubled = format!("/{}", absolute[0].path.display());
    let doubled = run(&root(doubled.into()), &query);
    assert_eq!((doubled.len(), &doubled[0]), (2, &rows[0]));

    // A link stays in the path, as in the indexes there are.
    std::os::unix::fs::symlink(directory.join(".claude"), directory.join("link")).unwrap();
    let linked = root(directory.join("link/projects"));
    let db = home.path("linked.db");
    let out = sessidx(&serial, &db, &linked, &query[..2])
        .output()
        .unwrap();
    let below = CLAUDE_LOG.strip_prefix(".claude").unwrap();
    let path = format!("{}/link{below}", directory.display());
    assert_eq!(stream(&out, 0)[0]["path"], json!(path));
}

/// Sessidx writes to no source.
// Rules: archive_outside, archive_root_given
#[test]
fn an_archive_inside_an_agents_directory_is_refused() {
    let serial = serial();
    let home = Home::new();
    home.write(CLAUDE_LOG, lines(&[claude("one", "")]));
    std::os::unix::fs::symlink(&home.roots[0].path, home.path("link")).unwrap();
    for archive in [".claude/projects/packs", "link/packs"] {
        let archive = home.path(archive);
        let args = ["archive", "pack", "--archive", archive.to_str().unwrap()];
        let db = home.path("index.db");
        let out = sessidx(&serial, &db, &home.roots, &args).output().unwrap();
        let error = stream(&out, 2).remove(0);
        let error = error["error"].as_str().unwrap();
        assert!(error.contains("inside an agent's"), "{error}");
        assert!(!archive.exists());
    }
}

// Rules: archive_outside
#[test]
fn a_default_source_is_protected_even_when_another_root_is_given() {
    let serial = serial();
    let home = Home::new();
    home.write("archive/unsealed", "typed\n");
    let log = home.path(".local/state/zsh/commands.tsv");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(home.path("archive/unsealed"), &log).unwrap();
    let archive = home.archive();
    let args = ["archive", "pack", "--archive", archive.to_str().unwrap()];
    let out = sessidx(&serial, &home.path("index.db"), &home.roots, &args)
        .output()
        .unwrap();
    let error = stream(&out, 2).remove(0);
    assert!(error["error"].as_str().unwrap().contains("--archive"));
    assert_eq!(fs::read(log).unwrap(), b"typed\n");
}
