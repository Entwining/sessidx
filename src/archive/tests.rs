use super::*;
use crate::{
    adapters::{CLAUDE, CODEX, COPILOT, PI},
    discovery::RootKind,
};
use serde_json::json;
use std::{io::Write, os::unix::fs::PermissionsExt, sync::Barrier};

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

    fn choose(&self) -> (Writing, Batch) {
        let writing = Writing::begin(&self.archive()).unwrap();
        let batch = writing.choose(&self.roots, true, self.now).unwrap();
        (writing, batch)
    }

    fn pack(&self) -> (Option<Summary>, Report) {
        let (writing, mut batch) = self.choose();
        let pack = self.seal(&writing, &mut batch);
        (pack, batch.report)
    }

    fn seal(&self, writing: &Writing, batch: &mut Batch) -> Option<Summary> {
        // One second for each run before, as a pack is named by its time.
        let runs = sealed(&writing.archive).unwrap().len();
        let now = SEALED_AT.parse::<Timestamp>().unwrap() + Duration::from_secs(runs as u64);
        writing.seal(batch, now).unwrap()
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

/// Rule: docs/formats.md `archive_tree`.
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
        (format!("{project}/cafe/notes.md"), 200),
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
        (
            format!("claude/projects/-work/{MAIN}/tool-results/b.txt"),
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
        ("copilot/session-state/g1/files/a.jsonl".into(), "g1"),
        ("copilot/session-state/g1/session.db".into(), "g1"),
        ("pi/sessions/--work--/t_p2.jsonl".into(), "t_p2"),
        ("pi/sessions/--work--/t_p1.jsonl".into(), "p1"),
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

/// So that a search narrowed by either decodes few frames. Rule:
/// docs/formats.md `archive_order`.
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
            &format!(".claude/projects/-a/{MAIN}/tool-results/b.txt"),
            "side".into(),
            august,
        ),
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
        (".copilot/session-state/g1/plan.md", "plan".into(), august),
    ];
    for (path, data, days) in &files {
        home.write(path, data, *days);
    }
    let members = home.members(&home.pack().0.unwrap());
    let paths = members.iter().map(|(path, _)| format!(".{path}"));
    assert_eq!(Vec::from_iter(paths), files.map(|(path, ..)| path));
}

/// Rule: docs/formats.md `archive_increment`.
#[test]
fn a_run_takes_only_files_whose_bytes_the_archive_lacks() {
    let home = Home::new();
    let path = format!(".claude/projects/-work/{MAIN}.jsonl");
    home.write(&path, "one\n", 100);
    let side = format!(".claude/projects/-work/{MAIN}/tool-results/b.txt");
    home.write(&side, "side", 100);
    let first = home.pack().0.unwrap();
    assert_eq!(first.members, 2);

    // A new time with the same bytes is no change.
    home.write(&path, "one\n", 95);
    let (pack, report) = home.pack();
    assert!(pack.is_none());
    assert_eq!(report.archived_files, 2);

    home.write(&path, "one\ntwo\n", 91);
    // Rule: docs/formats.md `archive_name`.
    let written = fs::read(&first.pack).unwrap();
    let (writing, mut batch) = home.choose();
    let error = writing.seal(&mut batch, SEALED_AT.parse().unwrap());
    assert!(error.unwrap_err().to_string().contains("exists already"));
    assert_eq!(fs::read(&first.pack).unwrap(), written);
    drop(writing);
    let second = home.pack().0.unwrap();
    assert!(second.pack > first.pack);
    assert_eq!(second.members, 1);

    // Few people use every agent: only a directory that was named must exist.
    fs::remove_dir(&home.roots[3].path).unwrap();
    assert!(trees::find(&home.roots, false).is_ok());
    assert!(trees::find(&home.roots, true).is_err());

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

fn thinking(signature: &str) -> String {
    let block = json!({"type":"thinking","thinking":"plan","signature":signature});
    let record = json!({"type":"assistant","message":{"content":[block]}});
    format!("{record}\n")
}

/// Rule: docs/formats.md `archive_digests`.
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

/// Rule: docs/formats.md `archive_proof`.
#[test]
fn a_pack_that_differs_from_the_originals_is_not_sealed() {
    let home = Home::new();
    let path = format!(".claude/projects/-work/{MAIN}.jsonl");
    home.write(&path, thinking("Zm9v"), 100);
    let (_writing, batch) = home.choose();
    let chosen = &batch.chosen[0];
    let ((), stored) = chosen
        .store(|data| io::copy(data, &mut io::sink()).map(drop))
        .unwrap();
    let mut member = Member {
        path: chosen.file.member.clone(),
        session: MAIN.into(),
        transcript: true,
        offset: 0,
        digest: stored.digest,
        modified: Timestamp::UNIX_EPOCH,
        emptied: Some(Emptied {
            count: Count {
                values: 1,
                bytes: 4,
            },
            original: stored.original,
        }),
    };
    let check = |member: &Member, stored: &str| chosen.check(member, stored.as_bytes());
    assert!(check(&member, &thinking("")).unwrap());
    assert!(check(&member, &thinking("").replace("plan", "plot")).is_err());
    // Not emptied, though the manifest says so.
    assert!(check(&member, &thinking("Zm9v")).is_err());
    member.emptied.as_mut().unwrap().count.values = 2;
    assert!(check(&member, &thinking("")).is_err());

    // One that the agent changed or removed meanwhile is no error.
    home.write(&path, thinking("YmFy"), 0);
    assert!(!check(&member, &thinking("")).unwrap());
    fs::remove_file(home.dir.path().join(&path)).unwrap();
    assert!(!check(&member, &thinking("")).unwrap());
}

fn measured(batch: &Batch) -> Vec<Stored> {
    measure(batch).unwrap().expect("nothing changed")
}

/// Rule: docs/formats.md `archive_changed_original`.
#[test]
fn an_original_that_changes_leaves_its_tree_for_the_next_run() {
    let home = Home::new();
    let changing = format!(".claude/projects/-work/{MAIN}.jsonl");
    home.write(&changing, "one\n", 100);
    let side = format!(".claude/projects/-work/{MAIN}/tool-results/b.txt");
    home.write(&side, "side", 100);
    let other = format!(".claude/projects/-work/{OTHER}.jsonl");
    home.write(&other, "kept\n", 100);
    for later in ["one\ntwo\n", "eno\n"] {
        let (writing, mut batch) = home.choose();
        // Seen by the comparison after the pack is written, and by the writing.
        let now = Timestamp::UNIX_EPOCH;
        let unsealed = home.archive().join(UNSEALED);
        assert!(
            write(&unsealed, &batch, measured(&batch), now)
                .unwrap()
                .is_ok()
        );
        home.write(&changing, later, 0);
        assert_eq!(compare(&unsealed, &batch).unwrap().len(), 1);

        let pack = home.seal(&writing, &mut batch).unwrap();
        let kept = format!("claude/projects/-work/{OTHER}.jsonl");
        assert_eq!(home.members(&pack), [(kept, OTHER.to_owned())]);
        let [left] = &batch.report.left[..] else {
            panic!("one file is left");
        };
        assert!(left.path.ends_with(format!("{MAIN}.jsonl")));
        fs::remove_file(pack.pack).unwrap();
        home.write(&changing, "one\n", 100);
    }

    // Codex moves a log between its length being taken and its data. Any other
    // error ends the run, since it can be one of the output.
    let (writing, mut batch) = home.choose();
    let unsealed = home.archive().join(UNSEALED);
    let original = home.dir.path().join(&changing);
    let [first, second] = [measured(&batch), measured(&batch)];
    let write = |stored| write(&unsealed, &batch, stored, Timestamp::UNIX_EPOCH);
    fs::set_permissions(&original, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(write(first).is_err());
    fs::remove_file(original).unwrap();
    assert_eq!(write(second).unwrap().err().unwrap().0.1, MAIN);
    // Every session with a change is named at once, and once.
    home.write(&side, "edis", 0);
    home.write(&other, "tpek\n", 0);
    let changed = measure(&batch).unwrap().err().unwrap();
    let sessions = changed.iter().map(|(tree, _)| &*tree.1);
    assert_eq!(Vec::from_iter(sessions), [MAIN, OTHER]);

    // With nothing else to archive, no pack is sealed.
    batch.chosen.retain(|c| c.tree.1 == MAIN);
    assert!(home.seal(&writing, &mut batch).is_none());
    assert_eq!(fs::read_dir(home.archive()).unwrap().count(), 0);
}

/// Two items at a time, so that no thread makes all that follow one another.
#[test]
fn each_keeps_the_order_and_turns_a_panic_into_an_error() {
    let together = Barrier::new(threads().min(2));
    let same = |n: u32| {
        together.wait();
        n
    };
    assert_eq!(each(0..40, same).unwrap(), Vec::from_iter(0..40));
    assert!(each(0..40, |_| panic!("in every thread")).is_err());
}

/// Rule: docs/formats.md `archive_left`.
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

/// Rule: docs/formats.md `archive_link`.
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

/// Rule: docs/formats.md `archive_gone`.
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
    let found = trees::find_with(&home.roots, true, |root| {
        let listed: Vec<_> = walkdir::WalkDir::new(root).into_iter().collect();
        if plain.exists() && listed.iter().flatten().any(|e| e.path() == plain) {
            fs::rename(&plain, &compressed).unwrap();
        }
        listed
    });
    fs::remove_file(main).unwrap();
    let writing = Writing::begin(&home.archive()).unwrap();
    let batch = writing.take(found.unwrap(), home.now).unwrap();
    assert!(batch.report.left.is_empty());
    let [chosen] = &batch.chosen[..] else {
        panic!("one file is there");
    };
    assert_eq!(chosen.tree.1, OTHER);
}

/// Rule: docs/formats.md `archive_seal`.
#[test]
fn an_interrupted_run_leaves_no_pack_and_the_next_one_starts_clean() {
    let home = Home::new();
    home.write(
        &format!(".claude/projects/-work/{MAIN}.jsonl"),
        "one\n",
        100,
    );
    let (writing, batch) = home.choose();
    let unsealed = home.archive().join(UNSEALED);
    let _ = write(&unsealed, &batch, measured(&batch), Timestamp::UNIX_EPOCH).unwrap();
    // A longer file than the next run writes: none of it may stay.
    let mut cut_off = OpenOptions::new().append(true).open(&unsealed).unwrap();
    cut_off.write_all(&[7; 100_000]).unwrap();
    assert!(
        Writing::begin(&home.archive()).is_err(),
        "one run at a time"
    );
    drop(writing);
    assert!(verify(&home.archive()).unwrap().is_empty());

    let pack = home.pack().0.unwrap();
    assert!(!unsealed.exists());
    assert_eq!(home.members(&pack).len(), 1);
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

/// Rule: docs/formats.md `archive_verify`.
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
    let writing = Writing::begin(&home.archive()).unwrap();
    assert!(writing.choose(&home.roots, true, home.now).is_err());
}

/// Rule: docs/formats.md `archive_restore`.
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
            digest: container::digest(io::empty()).unwrap(),
            modified: Timestamp::UNIX_EPOCH,
            emptied: None,
        };
        assert!(extract(io::empty(), &member, &to).is_err(), "{path}");
    }
}
