use super::*;
use crate::{
    archive::{self, Pack},
    discovery::{Root, RootKind},
};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    time::Duration,
};

/// A pack with one log of the bytes `onetwo`: its path, where the log starts in
/// it, and a page to read it.
fn packed(dir: &Path) -> (PathBuf, u64, Shared) {
    let root = dir.join("logs");
    let log = root.join("-work/00000000-0000-4000-8000-000000000001.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, b"onetwo").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(100 * 24 * 60 * 60);
    fs::File::open(&log).unwrap().set_modified(old).unwrap();
    let source = RootKind::Agent(&adapters::CLAUDE);
    let roots = [Root { source, path: root }];
    let (packed, _) = archive::pack(&dir.join("archive"), &roots, true, archive::FRAME).unwrap();
    let path = packed.unwrap().pack;
    let pack = Pack::open(&path).unwrap();
    let start = pack.manifest.members[0].offset;
    let hash = pack.reader.manifest_hash().unwrap();
    let shared = Shared {
        index: String::new(),
        deadline: Instant::now(),
        opened: HashMap::new(),
        packs: HashMap::from([(1, (path.clone(), hash))]),
        held: None,
    };
    (path, start, shared)
}

// Rules: packed_log
#[test]
fn records_of_a_pack_are_read_from_the_frame_decoded_last() {
    let dir = tempfile::tempdir().unwrap();
    let (path, start, mut shared) = packed(dir.path());
    let mut read = |offset, text: &[u8]| {
        let read = shared.read_packed((1, start), offset, 3, sha256(text));
        assert_eq!(read.unwrap(), text);
    };
    read(0, b"one");
    // Only the decoded frame still has the rest.
    let zeros = vec![0; fs::metadata(&path).unwrap().len() as usize];
    fs::write(&path, zeros).unwrap();
    read(3, b"two");
}

// Rules: grep_source_check, source_links
#[test]
fn an_open_log_cannot_vouch_for_another_name_of_the_same_file() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("a.jsonl");
    let second = dir.path().join("b.jsonl");
    fs::write(&first, b"one").unwrap();
    fs::hard_link(&first, &second).unwrap();
    let meta = second.metadata().unwrap();
    let mut log = Log {
        roots: &[],
        path: first.to_str().unwrap(),
        expected: (meta.dev(), meta.ino()),
        source: &mut None,
    };
    log.check().unwrap();
    fs::remove_file(&second).unwrap();
    std::os::unix::fs::symlink(&first, &second).unwrap();
    log.path = second.to_str().unwrap();
    assert!(log.check().is_err());
}

// Rules: grep_source_check, source_links
#[test]
fn records_read_while_their_file_changed_are_read_again_one_by_one() {
    type Change = fn(&Path);
    let changes: [(&str, Change, [bool; 2]); 6] = [
        ("nothing", |_| {}, [true, true]),
        (
            "appended",
            |path| {
                let mut file = OpenOptions::new().append(true).open(path).unwrap();
                file.write_all(b"three").unwrap();
            },
            [true, true],
        ),
        (
            "rewritten",
            |path| fs::write(path, b"oneTWO").unwrap(),
            [true, false],
        ),
        (
            "cut",
            |path| {
                let file = OpenOptions::new().write(true).open(path).unwrap();
                file.set_len(3).unwrap();
            },
            [true, false],
        ),
        (
            "replaced",
            |path| {
                fs::write(path.with_extension("new"), b"onetwo").unwrap();
                fs::rename(path.with_extension("new"), path).unwrap();
            },
            [false, false],
        ),
        (
            "link to the same inode",
            |path| {
                let moved = path.with_extension("moved");
                fs::rename(path, &moved).unwrap();
                std::os::unix::fs::symlink(moved, path).unwrap();
            },
            [false, false],
        ),
    ];
    for (what, change, left) in changes {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        fs::write(&path, b"onetwo").unwrap();
        let meta = fs::metadata(&path).unwrap();
        let mut log = Log {
            roots: &[Root {
                source: RootKind::Agent(&adapters::CODEX),
                path: dir.path().to_owned(),
            }],
            path: path.to_str().unwrap(),
            expected: (meta.dev(), meta.ino()),
            source: &mut None,
        };
        let mut passes = Vec::new();
        let read = log.steady(|log, checks| {
            passes.push(checks);
            let mut buf = Vec::new();
            [(0, b"one"), (3, b"two")].map(|(offset, text)| {
                if checks == Checks::Each && log.check().is_err() {
                    return false;
                }
                let read = log.read(offset, 3, sha256(text), &mut buf);
                if checks == Checks::Around && offset == 0 {
                    change(&path);
                }
                read.is_ok()
            })
        });
        assert_eq!(read, left, "{what}");
        let again = passes == [Checks::Around, Checks::Each];
        assert_eq!(again, what != "nothing", "{what}");
    }
}
