use crate::common::snapshot;
use sessidx::adapters::CODEX;
use sessidx::discovery::RootKind;
use sessidx::{
    discovery::Root,
    query::{self, Filters},
    source,
    store::Store,
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const FIXTURE: &str = include_str!("../fixtures/codex.jsonl");

fn compress(data: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(data, 3).unwrap()
}

fn codex(dir: &Path) -> (Store, Vec<Root>, PathBuf) {
    let root = dir.join("sessions");
    fs::create_dir(&root).unwrap();
    let store = Store::open(&dir.join("index.db")).unwrap();
    let plain = root.join("rollout.jsonl");
    (
        store,
        vec![Root {
            source: RootKind::Agent(&CODEX),
            path: root,
        }],
        plain,
    )
}

fn zst(plain: &Path) -> PathBuf {
    plain.with_extension("jsonl.zst")
}

fn files(store: &Store) -> Vec<String> {
    store
        .db
        .prepare("SELECT path FROM files ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// What an index holds, and `show` and `grep` print, of the same records in a
/// plain file, which is gone afterwards.
fn reference(dir: &Path, roots: &[Root], plain: &Path) -> [Vec<String>; 3] {
    fs::write(plain, FIXTURE).unwrap();
    let mut store = Store::open(&dir.join("reference.db")).unwrap();
    store.refresh(roots, false, None).unwrap();
    let read = [
        snapshot(&store),
        shown(&store, "codex-fixture"),
        grepped(&mut store, "太长"),
    ];
    fs::remove_file(plain).unwrap();
    read
}

fn grepped(store: &mut Store, pattern: &str) -> Vec<String> {
    let filters = Filters {
        agent: vec![&CODEX],
        ..Filters::default()
    };
    let (hits, coverage) = query::scan(
        &mut store.db,
        pattern,
        &filters,
        20,
        None,
        crate::common::ROOM,
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(coverage.unavailable_ranges, 0);
    hits.into_iter().map(|h| h.text).collect()
}

fn shown(store: &Store, target: &str) -> Vec<String> {
    let (hits, coverage) = crate::common::records(&store.db, target, 0).unwrap();
    assert_eq!(coverage.unavailable_ranges, 0);
    hits.into_iter().map(|h| h.text).collect()
}

// Rules: codex_compressed_rollout
#[test]
fn a_compressed_rollout_is_indexed_shown_and_grepped_under_its_plain_path() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    let [rows, records, hits] = reference(dir.path(), &roots, &plain);
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();
    let refresh = store.refresh(&roots, false, None).unwrap();
    assert_eq!(refresh.parse_errors, 0);
    assert_eq!(files(&store), [plain.to_str().unwrap()]);
    assert_eq!(snapshot(&store), rows);
    assert!(records.iter().any(|r| r.contains("太长")));
    assert_eq!(shown(&store, "codex-fixture"), records);
    assert!(!hits.is_empty());
    assert_eq!(grepped(&mut store, "太长"), hits);
    // Decoded size differs from the compressed file's size, which must not make
    // every later refresh reindex it.
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);
}

// Rules: source_links
#[test]
fn only_a_file_root_may_follow_a_link_beside_a_compressed_log() {
    use crate::common::{serial, sessidx, stream};
    use std::os::unix::fs::symlink;
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    let outside = dir.path().join("outside");
    fs::write(&outside, FIXTURE.replace("codex-fixture", "other")).unwrap();
    symlink(outside, &plain).unwrap();
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();

    // Leave the same rows as an earlier release that followed the link.
    let direct = [Root {
        source: roots[0].source,
        path: plain.clone(),
    }];
    for args in [["show", "other:1"], ["grep", "other"]] {
        let out = sessidx(&serial, &store.path, &direct, &args)
            .output()
            .unwrap();
        assert_eq!(stream(&out, 0).last().unwrap()["complete"], true);
    }
    assert!(
        crate::common::records(&store.db, "other", 0)
            .unwrap()
            .1
            .unavailable_ranges
            > 0
    );
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 1);
    assert!(!shown(&store, "codex-fixture").is_empty());
    assert!(!grepped(&mut store, "太长").is_empty());
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);

    let compressed = dir.path().join("linked.jsonl.zst");
    symlink(zst(&plain), &compressed).unwrap();
    fs::write(compressed.with_extension(""), "wrong\n").unwrap();
    let both = [
        Root {
            source: roots[0].source,
            path: compressed,
        },
        direct[0].clone(),
    ];
    let out = sessidx(
        &serial,
        &dir.path().join("direct.db"),
        &both,
        &["show", "codex-fixture:1", "other:1"],
    )
    .output()
    .unwrap();
    assert_eq!(stream(&out, 0).last().unwrap()["complete"], true);
}

// Rules: source_links
#[test]
fn a_fifo_beside_a_compressed_log_needs_no_writer() {
    use crate::common::{serial, shell};
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();
    assert!(
        shell(&serial, r#"mkfifo "$1""#)
            .arg("sh")
            .arg(&plain)
            .status()
            .unwrap()
            .success()
    );
    let report = store.refresh(&roots, false, None).unwrap();
    assert!(report.stale);
    assert!(report.problems[0].2.contains("not a regular file"));
    assert!(files(&store).is_empty());
}

// Rules: codex_rollout_form_change
#[test]
fn compression_and_materialization_keep_one_file_that_equals_a_clean_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    fs::write(&plain, FIXTURE).unwrap();
    store.refresh(&roots, false, None).unwrap();
    let before = snapshot(&store);
    // Codex publishes the compressed form before removing the plain one.
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);
    fs::remove_file(&plain).unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(files(&store), [plain.to_str().unwrap()]);
    assert_eq!(snapshot(&store), before);
    // Resuming the thread restores the plain file and appends to it.
    let appended = format!(
        "{FIXTURE}{}\n",
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"resumedneedle"}]}}"#
    );
    fs::write(&plain, &appended).unwrap();
    fs::remove_file(zst(&plain)).unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(files(&store), [plain.to_str().unwrap()]);
    let mut clean = Store::open(&dir.path().join("clean.db")).unwrap();
    clean.refresh(&roots, true, None).unwrap();
    assert_eq!(snapshot(&store), snapshot(&clean));
    assert!(
        shown(&store, "codex-fixture")
            .iter()
            .any(|r| r.contains("resumedneedle"))
    );
}

// Rules: zstd_multi_frame
#[test]
fn every_frame_of_a_multi_frame_rollout_is_indexed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    let [rows, ..] = reference(dir.path(), &roots, &plain);
    let (head, tail) = FIXTURE.split_at(FIXTURE.find("{\"type\":\"response_item\"").unwrap());
    let mut frames = compress(head.as_bytes());
    frames.extend(compress(tail.as_bytes()));
    fs::write(zst(&plain), frames).unwrap();
    store.refresh(&roots, false, None).unwrap();
    assert_eq!(snapshot(&store), rows);
}

// Rules: invalid_zstd
#[test]
fn an_undecodable_rollout_is_a_parse_error_that_does_not_stop_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    let compressed = compress(FIXTURE.as_bytes());
    fs::write(zst(&plain), b"not a zstd frame\n").unwrap();
    let truncated = plain.with_file_name("truncated.jsonl");
    fs::write(zst(&truncated), &compressed[..compressed.len() - 8]).unwrap();
    let readable = plain.with_file_name("readable.jsonl");
    fs::write(&readable, FIXTURE).unwrap();
    let refresh = store.refresh(&roots, false, None).unwrap();
    assert_eq!(refresh.parse_errors, 2);
    assert!(!refresh.stale);
    assert_eq!(files(&store).len(), 3);
    assert!(
        shown(&store, &format!("{}:5", readable.display()))[0].contains("太长"),
        "the readable rollout after the undecodable ones is indexed"
    );
    // An undecodable file is not decoded again until it changes.
    assert_eq!(store.refresh(&roots, false, None).unwrap().files_changed, 0);
}

// Rules: session_file_names
#[test]
fn only_jsonl_and_jsonl_zst_files_are_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, roots, plain) = codex(dir.path());
    let compressed = compress(FIXTURE.as_bytes());
    // Codex's in-flight temporary files and unrelated compressed files.
    for name in [
        "rollout-compress-0.tmp",
        "rollout.jsonl.decompress.1.2.tmp",
        ".rollout.jsonl.paginated.tmp",
        "notes.zst",
    ] {
        fs::write(plain.with_file_name(name), &compressed).unwrap();
    }
    store.refresh(&roots, false, None).unwrap();
    assert!(files(&store).is_empty());
}

// Rules: decoded_ranges
#[test]
fn decoded_records_resume_at_an_offset_and_ranges_reread_backwards() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("rollout.jsonl");
    assert!(source::open(&plain).unwrap().is_none());
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();
    let offset = FIXTURE.find('\n').unwrap() + 1;
    let mut rest = String::new();
    source::open(&plain)
        .unwrap()
        .unwrap()
        .records_from(offset as u64)
        .unwrap()
        .read_to_string(&mut rest)
        .unwrap();
    assert_eq!(rest, FIXTURE[offset..]);
    let mut ranges = source::open(&plain).unwrap().unwrap().ranges();
    for (start, len) in [(offset, 20), (3, 10), (offset + 40, 5)] {
        let mut bytes = vec![0; len];
        ranges.read_exact_at(&mut bytes, start as u64).unwrap();
        assert_eq!(bytes, FIXTURE.as_bytes()[start..start + len]);
    }
    let mut past_end = [0; 4];
    assert!(
        ranges
            .read_exact_at(&mut past_end, FIXTURE.len() as u64 - 2)
            .is_err()
    );
    // An offset past the decoded end means the stored progress does not belong
    // to this file, which must not read as a file with nothing left to index.
    assert!(
        source::open(&plain)
            .unwrap()
            .unwrap()
            .records_from(FIXTURE.len() as u64 + 1)
            .is_err()
    );
}

// Rules: rollout_form_race
#[test]
fn a_rollout_restored_between_two_opens_is_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("rollout.jsonl");
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();
    let mut opens = 0;
    let source = source::open_with(&plain, |path| {
        opens += 1;
        let opened = fs::File::open(path);
        if opens == 1 {
            // Codex resumes the thread after the plain file was found missing:
            // it publishes the plain file, then removes the compressed one.
            fs::write(&plain, FIXTURE).unwrap();
            fs::remove_file(zst(&plain)).unwrap();
        }
        opened
    })
    .unwrap();
    assert!(source.is_some_and(|s| !s.compressed));
}

// Rules: unreadable_source
#[test]
fn an_unreadable_plain_file_is_an_error_not_a_missing_one() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("rollout.jsonl");
    fs::write(&plain, FIXTURE).unwrap();
    fs::write(zst(&plain), compress(FIXTURE.as_bytes())).unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o000)).unwrap();
    // Falling back to the sibling or to "missing" would index or delete the
    // session on the strength of a file the agent has not removed.
    assert_eq!(
        source::open(&plain).err().map(|e| e.kind()),
        Some(std::io::ErrorKind::PermissionDenied)
    );
}
