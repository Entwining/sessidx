use super::*;
use crate::{
    adapters::{CLAUDE, CODEX, COPILOT, PI},
    discovery::RootKind,
};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

const MAIN: &str = "00000000-0000-4000-8000-000000000001";
const OTHER: &str = "00000000-0000-4000-8000-000000000002";
/// 90 to 100 days before it, all files are of one month.
const SEALED_AT: &str = "2026-12-24T00:00:00Z";

struct Home {
    dir: tempfile::TempDir,
    roots: Vec<Root>,
    now: SystemTime,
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
            now: SEALED_AT.parse::<Timestamp>().unwrap().try_into().unwrap(),
        }
    }

    /// Writes a file last changed `days` ago.
    fn write(&self, path: &str, data: impl AsRef<[u8]>, days: u64) -> PathBuf {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(&path).unwrap();
        file.write_all(data.as_ref()).unwrap();
        let age = Duration::from_secs(days * 24 * 60 * 60);
        file.set_modified(self.now - age).unwrap();
        path
    }

    fn archive(&self) -> PathBuf {
        self.dir.path().join("archive")
    }

    fn pack(&self) -> (Option<Summary>, Report) {
        // Give successive packs distinct timestamps for chronological sorting.
        let runs = sealed(&self.archive())
            .unwrap()
            .map_or(0, |packs| packs.len());
        let now = self.now + Duration::from_secs(runs as u64);
        pack_at(&self.archive(), &self.roots, true, FRAME, now).unwrap()
    }

    fn write_pack(&self, found: &mut trees::Found, sessions: &[Session]) -> Option<Summary> {
        let archive = self.archive();
        write_pack(
            &archive,
            &lock(&archive).unwrap(),
            found,
            sessions,
            self.now.try_into().unwrap(),
            FRAME,
        )
        .unwrap()
    }

    fn members(&self, pack: &Summary) -> Vec<(String, String)> {
        let members = Pack::open(&pack.pack).unwrap().manifest.members;
        members.into_iter().map(|m| (m.path, m.session)).collect()
    }

    fn restore(&self, target: &str, to: &str) -> Result<PathBuf> {
        let to = self.dir.path().join(to);
        restore(&self.archive(), target, &to, &self.roots)?;
        Ok(to)
    }
}

fn rollout(id: &str, parent: Option<&str>) -> String {
    let source = match parent {
        Some(parent) => json!({"subagent":{"thread_spawn":{"parent_thread_id":parent}}}),
        None => json!("cli"),
    };
    format!(
        "{}\n",
        json!({"type":"session_meta","payload":{"id":id,"cwd":"/work","source":source}})
    )
}

// Rules: archive_tree
#[test]
fn a_session_tree_is_archived_whole_once_all_of_it_is_old() {
    let home = Home::new();
    let project = ".claude/projects/-work";
    for (path, days) in [
        (format!("{project}/{MAIN}.jsonl"), 100),
        (format!("{project}/{MAIN}/subagents/agent-a1.jsonl"), 95),
        (format!("{project}/{MAIN}/tool-results/b.txt"), 91),
        // Sorted by project, not by session.
        (".claude/projects/-other/s9.jsonl".into(), 100),
        // Not old enough: its subagent wrote a day too late.
        (format!("{project}/{OTHER}.jsonl"), 100),
        (format!("{project}/{OTHER}/subagents/agent-a2.jsonl"), 89),
        // Not session history.
        (format!("{project}/memory/MEMORY.md"), 200),
        (format!("{project}/sessions-index.json"), 200),
        (format!("{project}/cafe/notes.jsonl"), 200),
    ] {
        home.write(&path, &path, days);
    }
    // A subagent of a subagent belongs to the main thread, in another root too.
    let codex = ".codex/sessions/2026/09/01/rollout-2026-09-01T00-00-00";
    home.write(&format!("{codex}-c1.jsonl"), rollout("c1", None), 100);
    let child = zstd::encode_all(rollout("c2", Some("c1")).as_bytes(), 3).unwrap();
    home.write(&format!("{codex}-c2.jsonl.zst"), child, 100);
    home.write(
        ".codex/archived_sessions/rollout-2026-09-02T00-00-00-c3.jsonl",
        rollout("c3", Some("c2")),
        100,
    );
    // A session of its own, sorted behind all of the first one's files.
    home.write(
        ".codex/archived_sessions/rollout-2026-09-01T00-00-00-c5.jsonl",
        rollout("c5", None),
        100,
    );
    // Codex is replacing this one with its compressed form.
    home.write(&format!("{codex}-c2.jsonl"), rollout("c2", Some("c1")), 100);
    home.write(&format!("{codex}-c4.jsonl.tmp"), "x", 100);
    let pi = "{\"type\":\"session\",\"id\":\"p1\",\"cwd\":\"/work\"}\n";
    home.write(".pi/agent/sessions/--work--/t_p1.jsonl", pi, 90);
    // Without a header it can read, a transcript is named by its file.
    home.write(".pi/agent/sessions/--work--/t_p2.jsonl", "{\"ty", 90);
    // Copilot CLI's directory names the session, whatever its log says.
    let copilot = ".copilot/session-state";
    home.write(&format!("{copilot}/g1/events.jsonl"), "{\"ty", 100);
    home.write(&format!("{copilot}/g1/files/a.jsonl"), "{}\n", 95);
    home.write(&format!("{copilot}/g1/session.db"), "db", 95);
    home.write(&format!("{copilot}/g2/events.jsonl"), "{}\n", 100);
    home.write(&format!("{copilot}/g2/plan.md"), "plan", 89);
    let lock = format!("{copilot}/.session-operation-locks/g1.lock");
    home.write(&lock, "", 100);
    home.write(&format!("{copilot}/notes.md"), "no session", 100);

    let (pack, report) = home.pack();
    let pack = pack.unwrap();
    let dir = "codex/sessions/2026/09/01/rollout-2026-09-01T00-00-00";
    let archived = "codex/archived_sessions/rollout-2026-09-02T00-00-00-c3.jsonl";
    let expected = [
        ("claude/projects/-other/s9.jsonl".into(), "s9"),
        (format!("claude/projects/-work/{MAIN}.jsonl"), MAIN),
        (
            format!("claude/projects/-work/{MAIN}/subagents/agent-a1.jsonl"),
            MAIN,
        ),
        (archived.into(), "c1"),
        (format!("{dir}-c1.jsonl"), "c1"),
        (format!("{dir}-c2.jsonl"), "c1"),
        (
            "codex/archived_sessions/rollout-2026-09-01T00-00-00-c5.jsonl".into(),
            "c5",
        ),
        ("copilot/session-state/g1/events.jsonl".into(), "g1"),
        ("pi/sessions/--work--/t_p2.jsonl".into(), "t_p2"),
        ("pi/sessions/--work--/t_p1.jsonl".into(), "p1"),
        (
            format!("claude/projects/-work/{MAIN}/tool-results/b.txt"),
            MAIN,
        ),
        ("copilot/session-state/g1/files/a.jsonl".into(), "g1"),
        ("copilot/session-state/g1/session.db".into(), "g1"),
    ]
    .map(|(path, session)| (path, session.to_owned()));
    assert_eq!(home.members(&pack), expected);
    assert_eq!((pack.sessions, pack.members), (7, 13));
    assert_eq!(report.recent_sessions, 2);
    assert!(report.left.is_empty());

    // The compressed rollout is stored decoded, and its original path names
    // the whole tree.
    let original = home.dir.path().join(format!("{codex}-c2.jsonl.zst"));
    let to = home.restore(original.to_str().unwrap(), "out").unwrap();
    let restored = fs::read_to_string(to.join(format!("{dir}-c2.jsonl"))).unwrap();
    assert_eq!(restored, rollout("c2", Some("c1")));
    assert!(to.join(archived).exists());
    assert!(!to.join(PI.name).exists());
}

// Rules: archive_side_files, archive_restore, archive_changed_original
#[test]
fn side_files_keep_their_names_and_bytes_even_beside_a_jsonl_file() {
    let home = Home::new();
    let files = "copilot/session-state/one/files";
    let tools = format!("claude/projects/-work/{MAIN}/tool-results");
    let compressed = zstd::encode_all(&b"other"[..], 3).unwrap();
    let event = br#"{"type":"assistant.message","data":{"reasoningOpaque":"a"}}"#;
    let plain = home.write(&format!(".{files}/notes.jsonl"), "plain", 100);
    home.write(&format!(".{files}/notes.jsonl.zst"), &compressed, 100);
    home.write(&format!(".{files}/events.jsonl"), event, 100);
    let tar = home.write(&format!(".{files}/data.tar.zst"), &compressed, 100);
    let solo = home.write(&format!(".{tools}/solo.jsonl.zst"), &compressed, 100);

    let pack = home.pack().0.unwrap();
    assert_eq!(pack.members, 5);
    let out = home.restore(solo.to_str().unwrap(), CLAUDE.name).unwrap();
    assert_eq!(
        fs::read(out.join(format!("{tools}/solo.jsonl.zst"))).unwrap(),
        compressed
    );
    let out = home
        .restore(tar.to_str().unwrap(), COPILOT.name)
        .unwrap()
        .join(files);
    assert_eq!(fs::read(out.join("notes.jsonl")).unwrap(), b"plain");
    assert_eq!(fs::read(out.join("notes.jsonl.zst")).unwrap(), compressed);
    assert_eq!(fs::read(out.join("events.jsonl")).unwrap(), event);
    assert_eq!(home.pack().1.archived_files, 5);

    // The compressed sibling cannot stand in for the file that disappeared.
    let missing = plain.with_file_name("events.jsonl.zst");
    assert!(home.restore(missing.to_str().unwrap(), "missing").is_err());
    let found = trees::find(&home.roots, true, &home.archive()).unwrap();
    let files = &found.trees[&(COPILOT.name, "one".into())];
    let file = files.iter().find(|f| f.path == plain).unwrap();
    fs::remove_file(plain).unwrap();
    assert!(file.open().is_err());
    assert!(!file.is_still(compressed.len() as u64));
}

// Rules: archive_increment, archive_side_files
#[test]
fn an_earlier_pack_could_have_emptied_a_side_file_as_a_transcript() {
    let home = Home::new();
    let member = format!("claude/projects/-work/{MAIN}/tool-results/b.jsonl");
    let original = thinking("Zm9v");
    let path = home.write(&format!(".{member}"), &original, 100);
    let mut found = trees::find(&home.roots, true, &home.archive()).unwrap();
    let mut sessions = idle(&mut found, home.now).unwrap();
    sessions[0].files[0].transcript = true;
    let earlier = home.write_pack(&mut found, &sessions).unwrap();
    assert!(earlier.emptied.is_some());
    let alias = path.with_extension("jsonl.zst");
    assert!(home.restore(alias.to_str().unwrap(), "missing").is_err());
    let out = home.restore(MAIN, "earlier").unwrap();
    assert!(out.join(&member).exists());
    home.pack();
    let out = home.restore(MAIN, "out").unwrap();
    assert_eq!(fs::read_to_string(out.join(member)).unwrap(), original);
}

/// So that a search narrowed by either decodes few frames.
// Rules: archive_order
#[test]
fn a_pack_is_sorted_by_the_month_and_the_project_of_whole_trees() {
    let home = Home::new();
    let (august, september) = (120, 95);
    let codex = |id, parent, cwd| rollout(id, parent).replace("/work", cwd);
    let copilot = |cwd| {
        let start = json!({"type":"session.start","data":{"context":{"cwd":cwd}}});
        format!("{start}\n")
    };
    // In the order of the pack.
    let files = [
        (".claude/projects/-b/s2.jsonl", "s2".into(), august),
        (".claude/projects/-a/s3.jsonl", "s3".into(), september),
        // Its last write and both of its projects count for all of it.
        (
            &format!(".claude/projects/-a/{MAIN}.jsonl"),
            "main".into(),
            august,
        ),
        (
            &format!(".claude/projects/-c/{MAIN}/subagents/agent-a1.jsonl"),
            "agent".into(),
            september,
        ),
        (".claude/projects/-b/s1.jsonl", "s1".into(), september),
        (
            ".codex/sessions/r-c9.jsonl",
            codex("c9", None, "/ab"),
            september,
        ),
        // The main session's project counts, not the subagent's.
        (
            ".codex/sessions/r-c1.jsonl",
            codex("c1", None, "/b"),
            august,
        ),
        (
            ".codex/sessions/r-c2.jsonl",
            codex("c2", Some("c1"), "/a"),
            september,
        ),
        (
            ".copilot/session-state/g2/events.jsonl",
            copilot("/a"),
            august,
        ),
        (
            ".copilot/session-state/g1/events.jsonl",
            copilot("/b"),
            august,
        ),
        (
            &format!(".claude/projects/-a/{MAIN}/tool-results/b.txt"),
            "side".into(),
            august,
        ),
        (".copilot/session-state/g1/plan.md", "plan".into(), august),
    ];
    for (path, data, days) in &files {
        home.write(path, data, *days);
    }
    let members = home.members(&home.pack().0.unwrap());
    let paths = members.iter().map(|(path, _)| format!(".{path}"));
    assert_eq!(Vec::from_iter(paths), files.map(|(path, ..)| path));
}

// Rules: archive_increment, archive_name
#[test]
fn a_run_takes_only_files_whose_bytes_the_archive_lacks() {
    let home = Home::new();
    let path = format!(".claude/projects/-work/{MAIN}.jsonl");
    home.write(&path, "one\n", 100);
    let side = format!(".claude/projects/-work/{MAIN}/tool-results/b.txt");
    home.write(&side, "side", 100);
    let first = home.pack().0.unwrap();
    assert_eq!(first.members, 2);
    assert!(first.pack.ends_with("2026-12-24T000000.000Z.tar.zst"));

    // A new time with the same bytes is no change.
    home.write(&path, "one\n", 95);
    let (pack, report) = home.pack();
    assert!(pack.is_none());
    assert_eq!(report.archived_files, 2);

    home.write(&path, "one\ntwo\n", 91);
    assert!(pack_at(&home.archive(), &home.roots, true, FRAME, home.now).is_err());
    let second = home.pack().0.unwrap();
    assert!(second.pack > first.pack);
    assert_eq!(second.members, 1);

    // Few people use every agent: only a directory that was named must exist.
    fs::remove_dir(&home.roots[3].path).unwrap();
    assert!(trees::find(&home.roots, false, &home.archive()).is_ok());
    assert!(trees::find(&home.roots, true, &home.archive()).is_err());

    // A session has the latest copy of each file, a pack its own.
    let member = format!("claude/projects/-work/{MAIN}.jsonl");
    let read = |to: PathBuf| fs::read_to_string(to.join(&member)).unwrap();
    let session = home.restore(MAIN, "session").unwrap();
    assert!(session.join("claude/projects/-work").join(MAIN).exists());
    assert_eq!(read(session), "one\ntwo\n");
    assert_eq!(
        read(home.restore(first.pack.to_str().unwrap(), "first").unwrap()),
        "one\n"
    );
}

// Rules: archive_increment, archive_tree, archive_left, packed_moved
#[test]
fn a_parent_found_later_joins_an_unchanged_subagent_to_the_main_session() {
    let home = Home::new();
    home.write(".codex/sessions/c1.jsonl", rollout("c1", None), 100);
    let leaf = "codex/sessions/c3.jsonl";
    let original = home.write(&format!(".{leaf}"), rollout("c3", Some("c2")), 100);
    assert_eq!(home.pack().0.unwrap().sessions, 2);

    let parent = home.write(
        ".codex/archived_sessions/c2.jsonl",
        rollout("c2", Some("c1")),
        100,
    );
    // The old assignment to c2 now leads to c1 even without a readable header.
    let saved = home.dir.path().join("saved");
    fs::rename(&original, &saved).unwrap();
    let damaged = |days| home.write(&format!(".{leaf}.zst"), "not zstd", days);
    damaged(1);
    let (pack, report) = home.pack();
    assert!(pack.is_none() && report.left.is_empty());
    assert_eq!(report.recent_sessions, 1);
    let path = damaged(100);
    let (pack, report) = home.pack();
    assert!(pack.is_none());
    assert_eq!(report.left[0].path, path);
    fs::remove_file(path).unwrap();
    fs::rename(saved, &original).unwrap();

    assert_eq!(home.pack().0.unwrap().members, 2);
    assert!(home.restore("c1", "out").unwrap().join(leaf).exists());

    fs::remove_file(parent).unwrap();
    assert!(home.pack().0.is_none());

    let moved = "codex/archived_sessions/c3.jsonl";
    let path = home.dir.path().join(format!(".{moved}"));
    fs::rename(original, &path).unwrap();
    assert_eq!(home.pack().0.unwrap().members, 1);
    let out = home.restore(path.to_str().unwrap(), "moved").unwrap();
    assert!(out.join("codex/sessions/c1.jsonl").exists());
    assert!(out.join("codex/archived_sessions/c2.jsonl").exists());
    assert!(out.join(moved).exists());

    let latest = rollout("c3", Some("c2")) + "{}\n";
    home.write(&format!(".{moved}"), &latest, 95);
    home.pack();
    let out = home.restore("c1", "latest").unwrap();
    assert_eq!(fs::read_to_string(out.join(moved)).unwrap(), latest);
    assert!(!out.join(leaf).exists());
}

// Rules: archive_increment, archive_restore, packed_moved
#[test]
fn an_old_path_names_the_session_of_the_latest_copy() {
    let home = Home::new();
    let old = home.write(".codex/sessions/c3.jsonl", rollout("c3", Some("c2")), 100);
    home.pack();
    fs::remove_file(&old).unwrap();
    let moved = "codex/archived_sessions/c3.jsonl";
    let latest = rollout("c3", Some("c2")) + "{}\n";
    home.write(&format!(".{moved}"), &latest, 100);
    home.write(".codex/sessions/c2.jsonl", rollout("c2", Some("c1")), 100);
    home.write(".codex/sessions/c1.jsonl", rollout("c1", None), 100);
    home.pack();

    for (path, dest) in [
        (&old, "plain"),
        (&old.with_extension("jsonl.zst"), "compressed"),
    ] {
        let out = home.restore(path.to_str().unwrap(), dest).unwrap();
        assert!(out.join("codex/sessions/c1.jsonl").exists());
        assert_eq!(fs::read_to_string(out.join(moved)).unwrap(), latest);
        assert!(!out.join("codex/sessions/c3.jsonl").exists());
    }
    assert!(home.restore("c2", "obsolete").is_err());
    let unseen = old.with_file_name("other/c3.jsonl");
    assert!(home.restore(unseen.to_str().unwrap(), "unseen").is_err());
}

// Rules: archive_tree, archive_left, archive_increment
#[test]
fn a_missing_parent_does_not_split_a_known_tree() {
    let mut home = Home::new();
    let main = ".codex/sessions/c1.jsonl";
    let child = ".codex/archived_sessions/c3.jsonl";
    home.write(main, rollout("c1", None), 100);
    let parent = home.write(".codex/sessions/c2.jsonl", rollout("c2", Some("c1")), 100);
    let old = home.write(".codex/sessions/c3.jsonl", rollout("c3", Some("c2")), 100);
    home.pack();
    fs::remove_file(parent).unwrap();
    fs::remove_file(old).unwrap();

    // This child was first seen while c3 was absent. Its provisional
    // assignment must not override c3's own after c3 returns.
    home.write(".codex/sessions/c5.jsonl", rollout("c5", Some("c3")), 100);
    assert_eq!(home.pack().0.unwrap().members, 1);
    home.roots.swap(1, 2);
    for (main_age, child_age) in [(1, 100), (100, 1)] {
        home.write(main, rollout("c1", None) + "{}\n", main_age);
        home.write(child, rollout("c3", Some("c2")), child_age);
        let (pack, report) = home.pack();
        assert!(pack.is_none());
        assert_eq!(report.recent_sessions, 1);
    }
    let descendant = ".codex/sessions/c4.jsonl";
    home.write(child, rollout("c3", Some("c2")), 100);
    home.write(descendant, rollout("c4", Some("c3")), 1);
    assert!(home.pack().0.is_none());
    home.write(descendant, rollout("c4", Some("c3")), 100);
    let pack = home.pack().0.unwrap();
    assert_eq!((pack.sessions, pack.members), (1, 4));

    home.write(main, rollout("c1", None), 100);
    fs::remove_file(home.dir.path().join(child)).unwrap();
    let damaged = home.write(&format!("{child}.zst"), "not zstd", 100);
    let (pack, report) = home.pack();
    assert!(pack.is_none());
    assert_eq!(report.left[0].path, damaged);
}

// Rules: pack_replaced
#[test]
fn a_replacement_pack_cannot_supply_the_missing_packs_rows() {
    use crate::store::{ArchiveDir, Store};

    let home = Home::new();
    let write = |id: &str, word: &str| {
        let path = format!(".claude/projects/-work/{id}.jsonl");
        let row = json!({"type":"user","sessionId":id,"message":{"role":"user","content":word}});
        home.write(&path, format!("{row}\n"), 100)
    };
    let original = write(MAIN, "firstword");
    let first = &home.pack().0.unwrap().pack;
    write(OTHER, "otherword");
    let second = &home.pack().0.unwrap().pack;
    let mut store = Store::open(&home.dir.path().join("index.db")).unwrap();
    store.archive = Some(ArchiveDir {
        path: home.archive(),
        given: false,
    });
    let refresh = |store: &mut Store| store.refresh(&home.roots, false, None).unwrap();
    let message = |store: &Store| {
        let sql = "SELECT text,archived FROM events JOIN sessions USING(transcript_id) WHERE events.session_id=?";
        store
            .db
            .query_row(sql, [MAIN], |row| <(String, bool)>::try_from(row))
            .unwrap()
    };
    assert!(!refresh(&mut store).stale);
    fs::remove_file(original).unwrap();
    let aside = home.dir.path().join("aside");
    fs::rename(first, &aside).unwrap();
    fs::copy(second, first).unwrap();
    let report = refresh(&mut store);
    assert!(report.stale);
    let reason = &report.sources[0].reason;
    assert!(reason.contains("another pack has its name"), "{reason}");
    assert_eq!(message(&store), ("firstword".into(), false));
    let refused = store.refresh(&home.roots, true, None).unwrap_err();
    assert!(refused.to_string().contains("another pack has its name"));

    fs::copy(&aside, first).unwrap();
    assert!(!refresh(&mut store).stale);
    assert_eq!(message(&store), ("firstword".into(), true));

    store
        .refresh(&home.roots, true, Some(Duration::ZERO))
        .unwrap();
    fs::copy(second, first).unwrap();
    assert!(refresh(&mut store).stale);
    fs::copy(aside, first).unwrap();
    assert!(!refresh(&mut store).stale);
    assert_eq!(message(&store), ("firstword".into(), true));

    fs::rename(second, first).unwrap();
    store.archive.as_mut().unwrap().given = true;
    assert!(!store.refresh(&home.roots, true, None).unwrap().stale);
    let sql = "SELECT count(*) FROM sessions WHERE session_id=?";
    let left: i64 = store.db.query_row(sql, [MAIN], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

fn thinking(signature: &str) -> String {
    let block = json!({"type":"thinking","thinking":"plan","signature":signature});
    let record = json!({"type":"assistant","message":{"content":[block]}});
    format!("{record}\n")
}

// Rules: archive_digests
#[test]
fn a_pack_states_what_was_emptied_and_is_compared_by_the_original() {
    let home = Home::new();
    let path = format!(".claude/projects/-work/{MAIN}.jsonl");
    home.write(&path, thinking("Zm9v").repeat(2), 100);
    // The same record beside a transcript is not one of the agent's.
    let side = format!(".claude/projects/-work/{MAIN}/tool-results/b.txt");
    home.write(&side, thinking("Zm9v"), 100);
    let pack = home.pack().0.unwrap();
    let count = Some(Count {
        values: 2,
        bytes: 8,
    });
    assert_eq!(pack.emptied, count);
    assert_eq!(pack.notice, None);

    let digest = |text: String| container::digest(text.as_bytes()).unwrap();
    let Manifest { members, rules, .. } = Pack::open(&pack.pack).unwrap().manifest;
    assert_eq!(rules, opaque::NAME);
    let [transcript, beside] = &members[..] else {
        panic!("two files");
    };
    assert!(transcript.transcript);
    assert_eq!(transcript.digest, digest(thinking("").repeat(2)));
    assert_eq!(*transcript.original(), digest(thinking("Zm9v").repeat(2)));
    assert!(!beside.transcript && beside.emptied.is_none());
    assert_eq!(beside.digest, digest(thinking("Zm9v")));

    // Compared with the original, so nothing is new, but a changed value is.
    assert_eq!(home.pack().1.archived_files, 2);
    home.write(&path, thinking("YmFy").repeat(2), 100);
    assert_eq!(home.pack().0.unwrap().members, 1);

    let to = home.dir.path().join("out");
    let [first, second] = &restore(&home.archive(), MAIN, &to, &home.roots).unwrap()[..] else {
        panic!("two packs");
    };
    assert_eq!((first.emptied, first.notice), (None, None));
    assert_eq!((second.emptied, second.notice), (count, Some(NOTICE)));
    let restored = to.join(format!("claude/projects/-work/{MAIN}.jsonl"));
    assert_eq!(
        fs::read_to_string(restored).unwrap(),
        thinking("").repeat(2)
    );
}

// Rules: archive_changed_original
#[test]
fn changes_before_sealing_leave_out_the_whole_session() {
    let home = Home::new();
    let project = ".claude/projects/-a";
    let old = home.now - Duration::from_secs(100 * 24 * 60 * 60);
    let path = home.write(&format!("{project}/{MAIN}.jsonl"), "one\n", 100);
    home.write(&format!("{project}/{MAIN}/tool-results/b.txt"), "side", 100);
    let held = home.write(&format!("{project}/held.jsonl"), "old\n", 100);
    home.pack();
    home.write(&format!("{project}/{MAIN}.jsonl"), "two\n", 100);
    home.write(&format!("{project}/{MAIN}/tool-results/b.txt"), "new", 100);
    let large = home.write(&format!(".claude/projects/-b/{OTHER}/large"), "", 100);
    let large = OpenOptions::new().write(true).open(large).unwrap();
    large.set_len(32 << 20).unwrap();
    large.set_modified(old).unwrap();
    let (pack, report) = thread::scope(|scope| {
        let run = scope.spawn(|| {
            pack_at(
                &home.archive(),
                &home.roots,
                true,
                8192,
                home.now + Duration::from_secs(1),
            )
        });
        // The transcripts are read before the large side file starts to flush.
        let slot = home.archive().join(UNSEALED);
        while !fs::metadata(&slot).is_ok_and(|m| m.len() > 0) && !run.is_finished() {
            thread::yield_now();
        }
        // Only a digest can see this rewrite. The held file has no new digest to compare.
        fs::write(&path, "new\n").unwrap();
        File::open(&path).unwrap().set_modified(old).unwrap();
        fs::write(&held, "old\nmore\n").unwrap();
        File::open(&held).unwrap().set_modified(old).unwrap();
        assert!(!run.is_finished());
        run.join().unwrap().unwrap()
    });
    let members = home.members(&pack.unwrap());
    assert_eq!(
        members,
        [(format!("claude/projects/-b/{OTHER}/large"), OTHER.into())]
    );
    let left: BTreeSet<_> = report.left.into_iter().map(|l| l.path).collect();
    assert_eq!(left, BTreeSet::from([path, held]));
    let (pack, report) = home.pack();
    assert_eq!((pack.unwrap().members, report.left.len()), (3, 0));
}

// Rules: archive_changed_original
#[test]
fn a_run_with_no_additions_still_reports_a_changed_file() {
    let home = Home::new();
    let path = home.write(
        &format!(".claude/projects/-work/{MAIN}.jsonl"),
        "one\n",
        100,
    );
    home.pack();
    let mut found = trees::find(&home.roots, true, &home.archive()).unwrap();
    let sessions = idle(&mut found, home.now).unwrap();
    File::open(&path).unwrap().set_modified(home.now).unwrap();
    assert!(home.write_pack(&mut found, &sessions).is_none());
    assert_eq!(found.report.left[0].path, path);
}

// Rules: archive_left
#[test]
fn a_tree_with_a_file_that_cannot_be_archived_is_left_whole() {
    let home = Home::new();
    let tree = format!(".claude/projects/-work/{MAIN}");
    let main = format!("{tree}.jsonl");
    home.write(&main, "one\n", 100);
    home.write(&format!("{tree}/tool-results/b.txt"), "side", 100);
    let elsewhere = home.write("elsewhere.txt", "not below the root", 100);
    let link = home.dir.path().join(&tree).join("link");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let left = || {
        let (pack, report) = home.pack();
        assert!(pack.is_none());
        let [left] = &report.left[..] else {
            panic!("one path is left");
        };
        left.path.clone()
    };
    assert_eq!(left(), link);
    // One whose target is gone is archived with no session.
    fs::remove_file(&elsewhere).unwrap();
    assert_eq!(left(), link);
    // A session that is not old enough is not missing yet.
    home.write(&main, "one\n", 1);
    let report = home.pack().1;
    assert_eq!((report.recent_sessions, report.left.len()), (1, 0));
    home.write(&main, "one\n", 100);
    fs::remove_file(&link).unwrap();

    let directory = link.parent().unwrap();
    for closed in [directory, &directory.join("tool-results/b.txt")] {
        let mode = |mode| fs::set_permissions(closed, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o000);
        let path = left();
        mode(0o700);
        assert_eq!(path, closed);
    }
    assert_eq!(home.pack().0.unwrap().members, 2);

    // One that states its session in a record that cannot be read has an age,
    // too, and one that cannot be listed has none.
    let days = |days| {
        let name = ".codex/sessions/rollout-2026-09-01T00-00-00-c1.jsonl.zst";
        let path = home.write(name, "not zstd", days);
        (path.with_extension(""), home.pack().1)
    };
    let (_, report) = days(1);
    assert_eq!((report.recent_sessions, report.left.len()), (1, 0));
    let (_, report) = days(100);
    assert_eq!((report.recent_sessions, report.left.len()), (0, 1));
}

// Rules: archive_link
#[test]
fn a_link_to_another_sessions_files_is_noted_and_keeps_nothing_out() {
    let home = Home::new();
    let project = ".claude/projects/-work";
    let workflow = "subagents/workflows/wf_1";
    home.write(&format!("{project}/{MAIN}.jsonl"), "one\n", 100);
    home.write(&format!("{project}/{OTHER}.jsonl"), "two\n", 100);
    let file = format!("{project}/{OTHER}/{workflow}/agent-a1.jsonl");
    home.write(&file, "three\n", 100);
    let at = |session| {
        home.dir
            .path()
            .join(format!("{project}/{session}/{workflow}"))
    };
    fs::create_dir_all(at(MAIN).parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(at(OTHER), at(MAIN)).unwrap();

    let (pack, report) = home.pack();
    assert!(report.left.is_empty());
    let pack = Pack::open(&pack.unwrap().pack).unwrap();
    let member = |session| format!("claude/projects/-work/{session}/{workflow}");
    let links = &pack.manifest.links;
    assert_eq!(links.len(), 1);
    assert_eq!(links[&member(MAIN)], member(OTHER));
    let sessions = pack.manifest.members.iter().map(|m| &*m.session);
    assert_eq!(Vec::from_iter(sessions), [MAIN, OTHER, OTHER]);

    // It is noted with its own session only.
    home.write(&format!("{project}/{OTHER}.jsonl"), "four\n", 100);
    let pack = Pack::open(&home.pack().0.unwrap().pack).unwrap();
    assert!(pack.manifest.links.is_empty());
}

// Rules: archive_gone, archive_increment, archive_changed_original
#[test]
fn a_moved_log_is_written_from_the_file_opened_for_its_digest() {
    let home = Home::new();
    let path = format!(".claude/projects/-work/{MAIN}.jsonl");
    home.write(&path, "one\n", 100);
    home.pack();
    let archived = archived(&home.archive()).unwrap();
    let latest = "one\ntwo\n";
    let path = home.write(&path, latest, 95);
    let mut found = trees::find(&home.roots, true, &home.archive()).unwrap();
    let sessions = idle(&mut found, home.now).unwrap();
    let session = &sessions[0];
    let file = &session.files[0];
    assert!(archived.contains_key(&file.member));
    let source = file.open().unwrap();
    fs::rename(path, home.dir.path().join("moved")).unwrap();

    let mut pack = Writer::new(tempfile::tempfile().unwrap(), FRAME, 1).unwrap();
    let taken = session
        .write(file, &source, &archived, &mut Vec::new(), &mut pack)
        .unwrap();
    let Taken::Written(member) = taken else {
        panic!("the open file still holds the new records");
    };
    assert_eq!(member.digest, container::digest(latest.as_bytes()).unwrap());
    assert!(!file.is_still(source.meta.len()));
}

// Rules: source_links
#[test]
fn a_link_beside_a_compressed_rollout_cannot_supply_pack_bytes() {
    let home = Home::new();
    let member = "codex/sessions/rollout.jsonl";
    let outside = home.write("outside", rollout("other", None), 100);
    std::os::unix::fs::symlink(outside, home.dir.path().join(format!(".{member}"))).unwrap();
    let log = rollout("local", None);
    home.write(
        &format!(".{member}.zst"),
        zstd::encode_all(log.as_bytes(), 3).unwrap(),
        100,
    );
    let (pack, report) = home.pack();
    assert_eq!(report.left.len(), 1);
    assert_eq!(
        home.members(&pack.unwrap()),
        [(member.into(), "local".into())]
    );
    let out = home.restore("local", "out").unwrap();
    assert_eq!(fs::read_to_string(out.join(member)).unwrap(), log);
}

// Rules: archive_gone, codex_compressed_rollout
#[test]
fn a_rollout_compressed_after_discovery_is_archived_under_its_plain_path() {
    let home = Home::new();
    let member = "codex/sessions/rollout-2026-09-01T00-00-00-c1.jsonl";
    let log = rollout("c1", None);
    let plain = home.write(&format!(".{member}"), &log, 100);
    let mut found = trees::find(&home.roots, true, &home.archive()).unwrap();
    let sessions = idle(&mut found, home.now).unwrap();

    let compressed = zstd::encode_all(log.as_bytes(), 3).unwrap();
    home.write(&format!(".{member}.zst"), compressed, 100);
    fs::remove_file(plain).unwrap();
    home.write_pack(&mut found, &sessions).unwrap();
    assert!(found.report.left.is_empty());
    let out = home.restore("c1", "out").unwrap();
    assert_eq!(fs::read_to_string(out.join(member)).unwrap(), log);
}

// Rules: archive_gone
#[test]
fn a_file_that_vanished_since_it_was_listed_is_not_left() {
    let home = Home::new();
    let main = home.write(
        &format!(".claude/projects/-work/{MAIN}.jsonl"),
        "one\n",
        100,
    );
    home.write(
        &format!(".claude/projects/-work/{OTHER}.jsonl"),
        "two\n",
        100,
    );
    // Codex replaces a finished rollout with its compressed form.
    let name = ".codex/sessions/rollout-2026-09-01T00-00-00-c1.jsonl";
    let plain = home.write(name, rollout("c1", None), 100);
    let compressed = plain.with_extension("jsonl.zst");
    let found = trees::find_with(&home.roots, true, &home.archive(), |root| {
        let listed: Vec<_> = walkdir::WalkDir::new(root).into_iter().collect();
        if plain.exists() && listed.iter().flatten().any(|e| e.path() == plain) {
            fs::rename(&plain, &compressed).unwrap();
        }
        listed
    });
    fs::remove_file(main).unwrap();
    let mut found = found.unwrap();
    let sessions = idle(&mut found, home.now).unwrap();
    let pack = home.write_pack(&mut found, &sessions).unwrap();
    assert!(found.report.left.is_empty() && found.report.archived_files == 0);
    let [(_, session)] = &home.members(&pack)[..] else {
        panic!("one file is there");
    };
    assert_eq!(session, OTHER);
}

// Rules: archive_seal
#[test]
fn an_interrupted_run_leaves_no_pack_and_the_next_one_starts_clean() {
    let home = Home::new();
    home.write(
        &format!(".claude/projects/-work/{MAIN}.jsonl"),
        "one\n",
        100,
    );
    // A longer file than the next run writes: none of it may stay.
    let unsealed = home.archive().join(UNSEALED);
    fs::create_dir(home.archive()).unwrap();
    fs::write(&unsealed, [7; 100_000]).unwrap();
    let other = home.archive().join("other.unsealed");
    fs::write(&other, "").unwrap();
    let running = lock(&home.archive()).unwrap();
    assert!(lock(&home.archive()).is_err(), "one run at a time");
    drop(running);
    assert!(verify(&home.archive()).unwrap().is_empty());

    let pack = home.pack().0.unwrap();
    assert!(!unsealed.exists() && other.exists());
    assert_eq!(home.members(&pack).len(), 1);
}

// Rules: archive_outside, archive_seal
#[test]
fn a_temporary_pack_never_replaces_a_source_or_follows_a_link_to_it() {
    let mut home = Home::new();
    let original = home.write(
        &format!(".claude/projects/-work/{MAIN}.jsonl"),
        "one\n",
        100,
    );
    let archive = home.archive();
    let slot = archive.join(UNSEALED);
    let run = |roots: &[Root]| pack(&archive, roots, true, FRAME);
    fs::create_dir(&archive).unwrap();
    std::os::unix::fs::symlink(&original, &slot).unwrap();
    assert!(run(&home.roots).is_err());
    assert!(slot.is_symlink());
    assert_eq!(fs::read(&original).unwrap(), b"one\n");
    fs::remove_file(&slot).unwrap();

    home.roots.push(Root {
        source: RootKind::Shell,
        path: archive.join("UNSEALED"),
    });
    assert!(outside(&archive, &home.roots).is_err());
    home.roots.last_mut().unwrap().path = slot.clone();
    assert!(run(&home.roots).is_err());
    assert!(!slot.exists());
    fs::write(&slot, "typed\n").unwrap();
    assert!(run(&home.roots).is_err());
    assert_eq!(fs::read(&slot).unwrap(), b"typed\n");

    let log = archive.join("commands.tsv");
    fs::rename(&slot, &log).unwrap();
    home.roots.last_mut().unwrap().path = log.clone();
    run(&home.roots).unwrap();
    assert_eq!(fs::read(log).unwrap(), b"typed\n");

    let other = archive.join("UNSEALED");
    fs::write(&other, "keep").unwrap();
    let conflict = slot.exists();
    assert_eq!(run(&home.roots).is_err(), conflict);
    assert_eq!(fs::read(other).unwrap(), b"keep");
}

/// A log whose first record was cut off is named by its file until it is whole.
#[test]
fn a_path_names_the_session_that_its_latest_copy_states() {
    let home = Home::new();
    let whole = "{\"type\":\"session\",\"id\":\"p1\",\"cwd\":\"/work\"}\n";
    let path = ".pi/agent/sessions/--work--/t_p1.jsonl";
    home.write(path, &whole[..9], 100);
    home.pack();
    let original = home.write(path, whole, 100);
    home.pack();
    let to = home.restore(original.to_str().unwrap(), "out").unwrap();
    let restored = to.join("pi/sessions/--work--/t_p1.jsonl");
    assert_eq!(fs::read_to_string(restored).unwrap(), whole);
}

// Rules: archive_verify
#[test]
fn verify_names_a_damaged_pack() {
    let home = Home::new();
    let noise: String = (0..3000u32).map(|i| format!("{:x}\n", i * i)).collect();
    home.write(&format!(".claude/projects/-work/{MAIN}.jsonl"), noise, 100);
    let path = home.pack().0.unwrap().pack;
    let whole = fs::read(&path).unwrap();
    let content = zstd::decode_all(whole.as_slice()).unwrap();
    let error = || verify(&home.archive()).unwrap()[0].error.is_some();
    assert!(!error());
    for at in (0..whole.len()).step_by(97) {
        let mut bytes = whole.clone();
        bytes[at] ^= 0x10;
        fs::write(&path, &bytes).unwrap();
        // Some bits of a zstd frame can change without changing its content.
        let same = || zstd::decode_all(bytes.as_slice()).unwrap() == content;
        assert!(error() || same(), "byte {at}");
    }
    for length in [8, whole.len() / 2] {
        fs::write(&path, &whole[..length]).unwrap();
        assert!(error(), "cut to {length}");
    }
    // Another pack's sessions stay restorable by its name.
    let other = home.archive().join("2026-12-002.tar.zst");
    fs::write(&other, &whole).unwrap();
    let error = home.restore(MAIN, "none").unwrap_err();
    assert!(format!("{error:#}").contains("by its file name"));
    home.restore("2026-12-002.tar.zst", "whole").unwrap();
    // Nothing is added beside a pack whose members are unknown.
    assert!(pack(&home.archive(), &home.roots, true, FRAME).is_err());
}

// Rules: archive_restore, archive_outside
#[test]
fn restore_cannot_create_a_source_through_its_members() {
    let mut home = Home::new();
    let to = home.dir.path().join("out");
    home.roots[0].path = to.join("claude/projects");
    assert!(prepare(&to, &home.roots).is_err());
    let upper = home.dir.path().join("OUT");
    assert!(prepare(&upper, &home.roots).is_err());
    assert!(outside(&upper.join("Claude/Projects/packs"), &home.roots).is_err());
    outside(&upper.join("Claude/Projects-old"), &home.roots).unwrap();
    let link = home.dir.path().join("link");
    std::os::unix::fs::symlink("out/claude", &link).unwrap();
    home.roots[0].path = link.join("projects");
    assert!(prepare(&to, &home.roots).is_err());
    assert!(!to.exists());
    prepare(&home.dir.path().join("other"), &home.roots).unwrap();

    home.roots[0].path = home.dir.path().join("cycle");
    std::os::unix::fs::symlink("cycle", &home.roots[0].path).unwrap();
    assert!(outside(&to, &home.roots).is_err());
}

// Rules: archive_restore
#[test]
fn restore_writes_only_into_an_empty_directory_outside_the_agents_roots() {
    let home = Home::new();
    let original = home.write(
        &format!(".claude/projects/-work/{MAIN}.jsonl"),
        "one\n",
        100,
    );
    home.pack();
    let to = home.restore(MAIN, "new/out").unwrap();
    let file = to.join(format!("claude/projects/-work/{MAIN}.jsonl"));
    let meta = |path: &Path| fs::metadata(path).unwrap();
    assert_eq!(
        meta(&file).modified().unwrap(),
        meta(&original).modified().unwrap()
    );

    let refused = |to: &str| format!("{:#}", home.restore(MAIN, to).unwrap_err());
    assert!(refused("new/out").contains("not empty"));
    assert!(refused(".claude/projects/new/out").contains("inside an agent's"));
    // An agent's directory that does not exist yet is still the agent's.
    let absent = &home.roots[2].path;
    fs::remove_dir(absent).unwrap();
    assert!(refused(".codex/archived_sessions").contains("inside an agent's"));
    assert!(!absent.exists());
    assert!(refused("absent/../.claude/projects/new").contains("goes up"));
    assert!(!home.dir.path().join(".claude/projects/new").exists());
    std::os::unix::fs::symlink(&home.roots[0].path, home.dir.path().join("link")).unwrap();
    assert!(refused("link/new").contains("inside an agent's"));

    for path in ["/tmp/out", "a/../../out"] {
        let member = Member {
            path: path.into(),
            session: MAIN.into(),
            transcript: true,
            offset: 0,
            digest: container::digest(&b""[..]).unwrap(),
            modified: Timestamp::UNIX_EPOCH,
            emptied: None,
        };
        assert!(extract(&b""[..], &member, &to).is_err(), "{path}");
    }
}
