//! Segment uploads built from a file and its tree: the bytes the 0G SDK's uploader
//! sends, with proofs a storage node accepts.

mod common;

use common::sample;
use proofs_zg::{
    Error, MerkleTree, SECTOR_SIZE, SEGMENT_SIZE, SegmentWithProof, data_segments, segment_range,
};

/// Sizes that hit every cut: under a sector, one sector, one segment, one segment and a
/// byte, multi-segment sizes that aren't powers of two, and one whose padding adds a
/// segment with no data.
const SIZES: [usize; 8] = [
    1,
    SECTOR_SIZE,
    SECTOR_SIZE + 1,
    SEGMENT_SIZE,
    SEGMENT_SIZE + 1,
    3 * SEGMENT_SIZE + 1000,
    16 * SEGMENT_SIZE + 1,
    25 * SEGMENT_SIZE + 1000,
];

fn segments(file: &[u8], tree: &MerkleTree) -> Vec<SegmentWithProof> {
    (0..data_segments(file.len()))
        .map(|i| SegmentWithProof::new(file, tree, i).unwrap())
        .collect()
}

#[test]
fn every_data_segment_is_the_files_bytes_cut_to_whole_sectors() {
    for size in SIZES {
        let file = sample(size);
        let tree = MerkleTree::new(&file).unwrap();
        for segment in segments(&file, &tree) {
            let start = segment.index * SEGMENT_SIZE;
            let end = (start + SEGMENT_SIZE).min(size);
            let mut expected = file[start..end].to_vec();
            expected.resize(expected.len().div_ceil(SECTOR_SIZE) * SECTOR_SIZE, 0);
            assert_eq!(
                segment.data, expected,
                "size {size} segment {}",
                segment.index
            );
            assert_eq!(segment.root, tree.root());
            assert_eq!(segment.file_size, size);
            assert_eq!(segment.proof, tree.proof(segment.index).unwrap());
        }
    }
}

#[test]
fn only_the_last_segment_is_short() {
    let size = 25 * SEGMENT_SIZE + 1000;
    let file = sample(size);
    let tree = MerkleTree::new(&file).unwrap();
    let segments = segments(&file, &tree);
    assert_eq!(segments.len(), 26);
    assert!(segments[..25].iter().all(|s| s.data.len() == SEGMENT_SIZE));
    // 1000 bytes are 4 sectors.
    assert_eq!(segments[25].data.len(), 4 * SECTOR_SIZE);
    assert!(segments[25].data[1000..].iter().all(|&b| b == 0));
}

#[test]
fn every_segment_carries_a_proof_a_storage_node_accepts() {
    for size in SIZES {
        let file = sample(size);
        let tree = MerkleTree::new(&file).unwrap();
        for segment in segments(&file, &tree) {
            segment
                .validate()
                .unwrap_or_else(|e| panic!("size {size}: {e}"));
        }
    }
}

#[test]
fn padding_only_segments_are_never_built() {
    // 16 segments and a byte pad to 18 segments, but only 17 hold data.
    let file = sample(16 * SEGMENT_SIZE + 1);
    let tree = MerkleTree::new(&file).unwrap();
    assert_eq!(tree.num_segments(), 18);
    assert_eq!(data_segments(file.len()), 17);
    assert!(tree.proof(17).is_ok());
    assert!(matches!(
        SegmentWithProof::new(&file, &tree, 17),
        Err(Error::SegmentOutOfRange {
            index: 17,
            segments: 17
        })
    ));
    // The last data segment is one sector, and the node pads the rest of it.
    let last = SegmentWithProof::new(&file, &tree, 16).unwrap();
    assert_eq!(last.data.len(), SECTOR_SIZE);
    last.validate().unwrap();
}

#[test]
fn an_empty_file_has_no_segments() {
    let tree = MerkleTree::new(&[1]).unwrap();
    assert!(matches!(
        SegmentWithProof::new(&[], &tree, 0),
        Err(Error::EmptyData)
    ));
    assert_eq!(data_segments(0), 0);
}

#[test]
fn a_node_turns_down_a_segment_whose_data_or_proof_was_changed() {
    let file = sample(3 * SEGMENT_SIZE + 1000);
    let tree = MerkleTree::new(&file).unwrap();
    let good = SegmentWithProof::new(&file, &tree, 1).unwrap();
    let rejected = |segment: SegmentWithProof| {
        assert!(
            matches!(
                segment.validate(),
                Err(Error::InvalidSegment { index: _, .. })
            ),
            "{:?}",
            segment.validate()
        );
    };

    let mut flipped = good.clone();
    flipped.data[7] ^= 1;
    rejected(flipped);

    let mut cut = good.clone();
    cut.data.truncate(SEGMENT_SIZE - SECTOR_SIZE);
    rejected(cut);

    let mut moved = good.clone();
    moved.index = 2;
    rejected(moved);

    let mut other_root = good.clone();
    other_root.root[0] ^= 1;
    rejected(other_root);

    let mut wrong_turn = good.clone();
    wrong_turn.proof.path[0] = !wrong_turn.proof.path[0];
    rejected(wrong_turn);

    let mut short_lemma = good.clone();
    short_lemma.proof.lemma.pop();
    rejected(short_lemma);

    // A one-segment proof must name the file's root too.
    let small = sample(10);
    let small_tree = MerkleTree::new(&small).unwrap();
    let mut forged = SegmentWithProof::new(&small, &small_tree, 0).unwrap();
    forged.validate().unwrap();
    forged.root[0] ^= 1;
    rejected(forged);
}

#[test]
fn a_segment_past_the_file_is_out_of_range() {
    let file = sample(1000);
    let tree = MerkleTree::new(&file).unwrap();
    let mut segment = SegmentWithProof::new(&file, &tree, 0).unwrap();
    segment.index = 1;
    assert!(matches!(
        segment.validate(),
        Err(Error::SegmentOutOfRange {
            index: 1,
            segments: 1
        })
    ));
}

#[test]
fn segment_range_is_the_flow_segments_a_file_spans() {
    // The SDK's `segment_range` gives the same first segment and `end - 1` as its last.
    assert_eq!(
        segment_range(3 * 1024, 25 * SEGMENT_SIZE as u64 + 1000),
        3..29
    );
    assert_eq!(segment_range(3 * 1024, SEGMENT_SIZE as u64), 3..4);
    assert_eq!(segment_range(1000, 100), 0..1);
    // Two sectors either side of a segment boundary.
    assert_eq!(segment_range(1023, 512), 0..2);
    assert_eq!(segment_range(2048, 0), 2..2);
}

#[test]
fn a_storage_nodes_impossible_placement_does_not_overflow() {
    let range = segment_range(u64::MAX, u64::MAX);
    assert_eq!(range.end, u64::MAX / 1024 + 1);
}
