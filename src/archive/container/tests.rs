use super::*;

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

    // With the first frame gone, only what lies in it is.
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[..pack.frames[0].compressed as usize].fill(0);
    std::fs::write(&path, bytes).unwrap();
    assert!(read(a).is_err());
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
    let frame = compress(&vec![0; ZEROS]).unwrap();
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
    let mut frames = writer.tar.into_inner().unwrap();
    frames.cut().unwrap();
    let headers = zstd::decode_all(frames.out.as_slice()).unwrap();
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
