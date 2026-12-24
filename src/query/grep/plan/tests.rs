use super::*;

/// Rule: docs/formats.md `grep_index_steps`.
#[test]
fn the_chunks_of_a_compressed_log_grow_up_to_the_largest() {
    const MIB: u64 = 1024 * 1024;
    let largest = (16_384, 128 * MIB);
    assert_eq!(
        [1, 2, 3, 9].map(growing),
        [(1_024, 8 * MIB), (4_096, 32 * MIB), largest, largest]
    );
}

/// With an end too far on, a page would read the index rows of every log that
/// lies before its frame. Rule: docs/formats.md `grep_index_steps`.
#[test]
fn a_log_takes_up_its_own_bytes_of_its_pack() {
    let file = |pack, length| {
        Arc::new(SelectedFile {
            transcript_id: 1,
            path: "log".into(),
            agent: crate::adapters::CLAUDE.name.into(),
            dev: 0,
            inode: 0,
            pack,
            length,
            last: i64::MAX,
        })
    };
    let files = [
        file(Some((2, 512)), 100),
        file(None, 0),
        file(Some((1, 2_048)), 300),
        file(Some((1, 512)), 700),
    ];
    assert_eq!(
        places(&files),
        [(1, 512..1_212, 3), (1, 2_048..2_348, 2), (2, 512..612, 0)]
    );
}
