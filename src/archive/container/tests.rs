use super::*;
use crate::archive::Member;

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

fn append<W: Write + Seek>(writer: &mut Writer<W>, path: &str, data: &[u8]) -> Member {
    let mut lines = data.split_inclusive(|b| *b == b'\n');
    let next = |line: &mut Vec<u8>| {
        line.clear();
        line.extend_from_slice(lines.next().unwrap_or_default());
        !line.is_empty()
    };
    let (offset, length) = writer.append(path, Timestamp::UNIX_EPOCH, next).unwrap();
    assert_eq!(length, data.len() as u64);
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

fn read(reader: &mut Reader, member: &Member) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut log = reader.at(member.offset, member.digest.length);
    log.read_to_end(&mut data).map(|_| data)
}

// Rules: archive_member
#[test]
fn a_file_is_cut_only_behind_a_line_and_only_when_it_is_too_large_for_a_frame() {
    const FRAME: usize = 8192;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let text = |lines: usize, length: usize| -> Vec<u8> {
        let line = |i| format!("{i:0length$}\n").into_bytes();
        (0..lines).flat_map(line).collect()
    };
    let data = [
        b"first".to_vec(),
        text(10, 200),
        // Fits in a frame, but not in the one that is open.
        text(12, 200),
        b"beside it\n".to_vec(),
        [text(50, 200), text(1, 3 * FRAME), text(50, 200)].concat(),
        Vec::new(),
        b"last".to_vec(),
    ];
    let write = |width| {
        let mut writer = Writer::new(File::create(&path).unwrap(), FRAME, width).unwrap();
        let members: Vec<_> = (data.iter().enumerate())
            .map(|(i, data)| append(&mut writer, &i.to_string(), data))
            .collect();
        writer.finish(&manifest(members.clone())).unwrap();
        members
    };
    write(1);
    let serial = std::fs::read(&path).unwrap();
    let members = write(4);
    assert_eq!(serial, std::fs::read(&path).unwrap());
    Pack::open(&path).unwrap().check().unwrap();

    let mut reader = Reader::open(&path).unwrap();
    let ends = ends(&path).unwrap();
    let frame = |at: u64| ends.partition_point(|end| *end <= at);
    let mut held = Vec::new();
    for (member, data) in members.iter().zip(&data) {
        assert_eq!(read(&mut reader, member).unwrap(), *data);
        let (mut at, mut frames) = (member.offset, Vec::new());
        for line in data.split_inclusive(|b| *b == b'\n') {
            let range = at..at + line.len() as u64;
            assert_eq!(reader.slice(range.clone()).1.unwrap(), line);
            at = range.end;
            frames.push(frame(range.start));
        }
        frames.dedup();
        held.push(frames);
    }
    // Frame 2 holds only the large file's header.
    let large = vec![3, 4, 5, 6, 7];
    assert_eq!(
        held,
        [vec![0], vec![0], vec![1], vec![1], large, vec![], vec![8]]
    );
    let mut decoded = Vec::new();
    reader.at(0, u64::MAX).read_to_end(&mut decoded).unwrap();
    for end in [ends[3] + 1, ends[5] + 1] {
        let range = ends[3] - 1..end;
        let bytes = &decoded[range.start as usize..end as usize];
        assert_eq!(reader.slice(range).1.unwrap(), bytes);
    }
    let end = *ends.last().unwrap();
    let past = reader.slice(end - 1..end + 1).1.unwrap_err();
    assert_eq!(past.kind(), io::ErrorKind::UnexpectedEof);

    let mut bytes = std::fs::read(&path).unwrap();
    let first = &reader.frames[0];
    assert!(
        bytes[4] & 4 != 0,
        "a checksum, by which `zstd` finds damage"
    );
    bytes[..first.compressed as usize].fill(0);
    std::fs::write(&path, bytes).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    for _ in 0..2 {
        let error = read(&mut reader, &members[1]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
    }
    assert_eq!(reader.decodes, 1);
    assert_eq!(read(&mut reader, &members[2]).unwrap(), data[2]);
}

// Rules: source_read
#[test]
fn a_frame_has_to_be_as_long_as_its_table_says() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
    let log = append(&mut writer, "a", b"first");
    writer.finish(&manifest(vec![log.clone()])).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    reader.frames[0].decoded += 1;
    read(&mut reader, &log).unwrap_err();
}

// Rules: archive_seek_table, pack_replaced
#[test]
fn a_changed_length_in_a_skipped_frame_invalidates_new_and_saved_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
    let first = append(&mut writer, "a", b"one\n");
    writer.end_session().unwrap();
    let second = append(&mut writer, "b", b"two\n");
    writer
        .finish(&manifest(vec![first, second.clone()]))
        .unwrap();
    let hash = Pack::open(&path).unwrap().reader.manifest_hash().unwrap();

    let mut bytes = std::fs::read(&path).unwrap();
    // Three frames: one per log, then the manifest. Only the table changes.
    let table = bytes.len() - FOOTER - 3 * 8;
    bytes[table + 5] ^= 2; // Add one tar block to the first decoded length.
    std::fs::write(&path, bytes).unwrap();
    assert!(Pack::open(&path).is_err());
    let mut reader = Reader::open(&path).unwrap();
    assert_ne!(reader.manifest_hash().unwrap(), hash);
    // Checking just the frame at the saved offset would miss the damage.
    reader.sound(second.offset, second.digest.length).unwrap();
}

#[test]
fn a_log_that_ends_where_its_frame_does_needs_no_other_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
    // Exactly one tar block leaves no padding after the log.
    let log = append(&mut writer, "a", &[b'x'; 512]);
    writer.finish(&manifest(vec![log.clone()])).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    reader.sound(log.offset, log.digest.length).unwrap();
    assert_eq!(reader.decodes, 1);
}

/// 65 frames of 64 MiB of zeros take a few KiB on disk, since each is the same
/// compressed bytes.
// Rules: archive_offset
#[test]
fn an_offset_above_4_gib_is_written_and_read() {
    const ZEROS: usize = 64 << 20;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
    let frame = writer.compressor.compress(&vec![0; ZEROS]).unwrap();
    for _ in 0..65 {
        writer.put(&frame, ZEROS).unwrap();
    }
    let far = append(&mut writer, "far", b"beyond");
    assert!(far.offset > 1 << 32);
    writer.finish(&manifest(vec![far])).unwrap();

    let mut pack = Pack::open(&path).unwrap();
    let far = &pack.manifest.members[0];
    assert_eq!(read(&mut pack.reader, far).unwrap(), b"beyond");
}

/// The tar size field has room for only 11 octal digits.
#[test]
fn a_header_states_a_size_above_8_gib() {
    const LENGTH: u64 = 9 << 30;
    let large = header("large", Timestamp::UNIX_EPOCH, LENGTH).unwrap();
    let small = header("large", Timestamp::UNIX_EPOCH, 0).unwrap();
    assert_eq!(large.len(), small.len());
    let mut tar = tar::Archive::new(large.as_slice());
    let entry = tar.entries().unwrap().next().unwrap().unwrap();
    assert_eq!(entry.size(), LENGTH);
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
        let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
        let mut members = vec![
            append(&mut writer, "a", b"first"),
            append(&mut writer, "b", b"other"),
        ];
        change(&mut members);
        writer.finish(&manifest(members)).unwrap();
        assert_eq!(Pack::open(&path).and_then(Pack::check).is_ok(), sound);
    }
}

/// A full disk.
struct Full;

impl Seek for Full {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Ok(0)
    }
}

impl Write for Full {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::StorageFull.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Rules: archive_pack
#[test]
fn a_frame_that_is_half_full_ends_behind_a_session() {
    let mut writer = Writer::new(io::Cursor::new(Vec::new()), 16 << 10, 1).unwrap();
    let mut frame = |length| {
        append(&mut writer, "a", &vec![b'x'; length]);
        writer.end_session().unwrap();
        writer.table.len() / 8
    };
    assert_eq!(frame(1000), 0);
    assert_eq!(frame(6000), 1);
    assert_eq!(frame(1000), 1);
}

#[test]
fn a_frame_that_cannot_be_written_ends_the_run() {
    let mut writer = Writer::new(Full, 4096, 1).unwrap();
    append(&mut writer, "a", b"first");
    let error = writer.finish(&manifest(Vec::new())).err().unwrap();
    let error = error.downcast::<io::Error>().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
}

// Rules: packed_log
#[test]
fn a_log_is_read_from_the_frame_table_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
    let log = append(&mut writer, "a", b"one\ntwo\n");
    writer.finish(&manifest(vec![log.clone()])).unwrap();

    // With the manifest's frame gone the pack no longer opens, but a caller
    // that knows where to read does not need it.
    let last = Pack::open(&path).unwrap().reader.frames.pop().unwrap().at as usize;
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[last..last + 16].fill(0);
    std::fs::write(&path, bytes).unwrap();
    assert!(Pack::open(&path).is_err());
    let mut reader = Reader::open(&path).unwrap();
    assert_eq!(read(&mut reader, &log).unwrap(), b"one\ntwo\n");
}

// Rules: packed_log
#[test]
fn a_frame_too_large_to_hold_is_refused_before_it_is_decoded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack");
    for (decoded, read) in [(LARGEST as usize, true), (LARGEST as usize + 1, false)] {
        let mut writer = Writer::new(File::create(&path).unwrap(), 4096, 1).unwrap();
        writer.put(b"not zstd", decoded).unwrap();
        writer.finish(&manifest(Vec::new())).unwrap();
        assert_eq!(Reader::open(&path).is_ok(), read);
    }
}
