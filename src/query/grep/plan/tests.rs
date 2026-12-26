use super::*;

// Rules: grep_index_steps
#[test]
fn the_chunks_of_a_compressed_log_grow_up_to_the_largest() {
    const MIB: u64 = 1024 * 1024;
    let largest = (16_384, 128 * MIB);
    assert_eq!(
        [1, 2, 3, 9].map(growing),
        [(1_024, 8 * MIB), (4_096, 32 * MIB), largest, largest]
    );
}
