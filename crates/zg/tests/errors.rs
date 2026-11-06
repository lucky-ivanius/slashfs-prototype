//! What `MerkleTree` refuses.

use slashfs_zg::{Error, MerkleTree, SEGMENT_SIZE};

#[test]
fn empty_data_has_no_tree() {
    assert!(matches!(MerkleTree::new(&[]), Err(Error::EmptyData)));
}

#[test]
fn a_proof_past_the_last_segment_is_an_error() {
    // One segment and one byte pad to two segments.
    let tree = MerkleTree::new(&vec![7; SEGMENT_SIZE + 1]).unwrap();
    assert!(tree.proof(1).is_ok());
    assert!(matches!(
        tree.proof(2),
        Err(Error::SegmentOutOfRange {
            index: 2,
            segments: 2
        })
    ));
}
