use super::*;
use std::{
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

fn member(path: &str, offset: u64, data: &[u8]) -> Member {
    Member {
        path: path.into(),
        session: "s".into(),
        transcript: true,
        offset,
        digest: digest(data).unwrap(),
        modified: Timestamp::UNIX_EPOCH,
        emptied: None,
    }
}

fn manifest(members: Vec<Member>) -> Manifest {
    Manifest {
        version: crate::archive::VERSION,
        sealed_at: Timestamp::UNIX_EPOCH,
        rules: String::new(),
        roots: Default::default(),
        members,
        links: Default::default(),
    }
}

fn append(writer: &mut Writer<File>, path: &str, data: &[u8]) -> Member {
    let length = data.len() as u64;
    let offset = writer
        .append(path, length, Timestamp::UNIX_EPOCH, data)
        .unwrap();
    member(path, offset, data)
}

fn table(path: &Path) -> Result<Table> {
    Table::read(&File::open(path).unwrap())
}

fn reader(path: &Path) -> Reader {
    table(path).unwrap().reader(File::open(path).unwrap())
}

/// Rule: docs/formats.md `archive_member`.
#[test]
fn a_member_across_a_frame_boundary_is_read_from_its_frames_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096);
    let long: Vec<u8> = (0..10_000u32).flat_map(u32::to_le_bytes).collect();
    let members = vec![
        append(&mut writer, "a", b"first"),
        append(&mut writer, "b", &long),
        append(&mut writer, "c", b""),
        append(&mut writer, "d", b"last"),
    ];
    writer.finish(&manifest(members)).unwrap();

    let pack = Pack::open(&path).unwrap();
    pack.check().unwrap();
    let [a, b, _, d] = &pack.manifest.members[..] else {
        panic!("four members");
    };
    let mut reader = pack.reader();
    let mut read = |member| {
        let mut data = Vec::new();
        reader.member(member).read_to_end(&mut data).map(|_| data)
    };
    assert_eq!(read(d).unwrap(), b"last");
    assert_eq!(read(b).unwrap(), long);

    // Each frame gives its part of a range that lies in several. Rule:
    // docs/formats.md `packed_frames`.
    let table = table(&path).unwrap();
    let mut reader = self::reader(&path);
    let range = b.offset..b.offset + long.len() as u64;
    assert!(reader.held(range.clone()).is_err());
    let mut joined = Vec::new();
    for frame in table.frame(range.start)..=table.frame(range.end - 1) {
        reader.hold(table.range(frame).start);
        joined.extend_from_slice(reader.held(range.clone()).unwrap());
    }
    assert_eq!(joined, long);
    assert!(reader.held(a.offset..a.offset + 1).is_err());
    let end = pack.frames.last().unwrap().end();
    assert_eq!(
        (table.frame(end), table.range(table.frame(end))),
        (pack.frames.len(), 0..0)
    );

    // With the first frame gone, only what lies in it is.
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(
        bytes[4] & 4 != 0,
        "a checksum, by which `zstd` finds damage"
    );
    bytes[..pack.frames[0].compressed as usize].fill(0);
    std::fs::write(&path, bytes).unwrap();
    // It is said to be damaged, not to end too early.
    assert_eq!(read(a).unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(read(d).unwrap(), b"last");
}

/// Rule: docs/formats.md `archive_offset`.
///
/// 65 frames of 64 MiB of zeros take a few KiB on disk, since each is the
/// same compressed bytes.
#[test]
fn an_offset_above_4_gib_is_written_and_read() {
    const ZEROS: usize = 64 << 20;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096);
    let Done { frame, .. } = compress(compressor().unwrap(), vec![0; ZEROS]).unwrap();
    let frames = writer.tar.get_mut();
    for _ in 0..65 {
        frames.put(&frame, ZEROS).unwrap();
        frames.position += ZEROS as u64;
    }
    let far = append(&mut writer, "far", b"beyond");
    assert!(far.offset > 1 << 32);
    writer.finish(&manifest(vec![far])).unwrap();

    let pack = Pack::open(&path).unwrap();
    let far = &pack.manifest.members[0];
    let mut data = Vec::new();
    let mut reader = pack.reader();
    reader.member(far).read_to_end(&mut data).unwrap();
    assert_eq!(data, b"beyond");
}

/// A size that the 11 octal digits of a `tar` header cannot hold.
#[test]
fn a_member_above_8_gib_states_its_size() {
    const LENGTH: u64 = 9 << 30;
    let mut writer = Writer::new(Vec::new(), 4096);
    // The data is left out: only the headers are read here.
    writer
        .append("large", LENGTH, Timestamp::UNIX_EPOCH, io::empty())
        .unwrap();
    let pack = writer.tar.into_inner().unwrap().finish().unwrap();
    let headers = zstd::decode_all(pack.as_slice()).unwrap();
    let mut tar = tar::Archive::new(headers.as_slice());
    let mut entry = tar.entries().unwrap().next().unwrap().unwrap();
    assert_eq!(entry.size(), LENGTH);
    let pax = entry.pax_extensions().unwrap().unwrap();
    let sizes: Vec<_> = (pax.map(Result::unwrap))
        .filter(|pair| pair.key_bytes() == b"size")
        .map(|pair| pair.value().unwrap().to_owned())
        .collect();
    assert_eq!(sizes, [LENGTH.to_string()]);
}

/// The frames of such a pack are sound, so only the comparison of members
/// tells it from one that holds what its manifest says.
#[test]
fn check_compares_each_member_with_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    type Change = fn(&mut Vec<Member>);
    let changes: [(Change, bool); 6] = [
        (|_| {}, true),
        (|m| m[1].digest = m[0].digest.clone(), false),
        (|m| m[1].path = "other".into(), false),
        (|m| m[1].offset += 1, false),
        (|m| drop(m.pop()), false),
        (|m| m.push(m[1].clone()), false),
    ];
    for (change, sound) in changes {
        let mut writer = Writer::new(File::create(&path).unwrap(), 4096);
        let mut members = vec![
            append(&mut writer, "a", b"first"),
            append(&mut writer, "b", b"other"),
        ];
        change(&mut members);
        writer.finish(&manifest(members)).unwrap();
        assert_eq!(Pack::open(&path).unwrap().check().is_ok(), sound);
    }
}

/// Each frame that is not written yet is held in memory.
#[test]
fn no_more_frames_are_held_than_threads_are_allowed() {
    let mut frames = Frames::new(Vec::new(), 1);
    frames.threads = 1;
    frames.write_all(b"0123456789").unwrap();
    assert_eq!(frames.running.0.len(), 1);
}

/// The first frame is compressed only once the second is done.
#[test]
fn frames_are_written_in_order_whichever_is_done_first() {
    let mut frames = Frames::new(Vec::new(), 4096);
    let (done, second) = mpsc::channel();
    frames.running.0.push_back(thread::spawn(move || {
        second.recv().unwrap();
        compress(compressor()?, b"first ".into())
    }));
    frames.running.0.push_back(thread::spawn(move || {
        let frame = compress(compressor()?, b"second ".into());
        done.send(()).unwrap();
        frame
    }));
    frames.write_all(b"third").unwrap();
    let pack = frames.finish().unwrap();
    assert_eq!(zstd::decode_all(&*pack).unwrap(), b"first second third");
}

/// A full disk.
struct Full(#[expect(dead_code, reason = "its drop is what the test sees")] mpsc::Sender<()>);

impl Write for Full {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::StorageFull.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failure_ends_the_run_and_its_threads() {
    let mut frames = Frames::new(Vec::new(), 4096);
    (frames.running.0).push_back(thread::spawn(|| panic!("in a thread that compresses")));
    assert!(frames.finish().is_err());

    // The second thread still runs when the first one's frame cannot be
    // written: it waits for the output to be dropped.
    let (sender, dropped) = mpsc::channel();
    let mut frames = Frames::new(Full(sender), 4096);
    let running = Arc::new(());
    let held = running.clone();
    let threads = &mut frames.running.0;
    threads.push_back(thread::spawn(|| compress(compressor()?, b"first".into())));
    threads.push_back(thread::spawn(move || {
        let _held = held;
        let ended = dropped.recv_timeout(Duration::from_secs(10));
        assert_eq!(ended, Err(RecvTimeoutError::Disconnected));
        compress(compressor()?, vec![0; 16 << 20])
    }));
    let error = frames.finish().err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert_eq!(Arc::strong_count(&running), 1);
}

/// Rule: docs/formats.md `packed_log`.
#[test]
fn a_range_is_read_from_the_frame_table_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096);
    let long: Vec<u8> = (0..10_000u32).flat_map(u32::to_le_bytes).collect();
    let long_member = append(&mut writer, "a", &long);
    writer.finish(&manifest(vec![long_member.clone()])).unwrap();

    // With the manifest's frame gone the pack no longer opens, but a caller
    // that knows where to read does not need it.
    let last = Pack::open(&path).unwrap().frames.last().unwrap().at as usize;
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[last..last + 16].fill(0);
    std::fs::write(&path, bytes).unwrap();
    assert!(Pack::open(&path).is_err());

    let mut reader = reader(&path);
    let mut data = Vec::new();
    (reader.range(long_member.offset + 4000, 9000))
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, long[4000..13_000]);
}

/// Rule: docs/formats.md `packed_log`.
#[test]
fn a_frame_too_large_to_hold_is_refused_before_it_is_decoded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    for (decoded, read) in [(LARGEST as usize, true), (LARGEST as usize + 1, false)] {
        let mut frames = Frames::new(File::create(&path).unwrap(), 4096);
        frames.put(b"not zstd", decoded).unwrap();
        frames.finish().unwrap();
        assert_eq!(table(&path).is_ok(), read);
    }
}
