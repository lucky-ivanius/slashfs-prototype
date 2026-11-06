//! Golden vectors: `slashfs-zg`'s tree against the pinned 0G Rust SDK's.
//!
//! Storage nodes reject any segment whose proof doesn't match the root the Flow contract
//! recorded, so our tree must match 0G's exactly (ADR-0007). `fixtures/merkle.json` is
//! written by `tools/zg-golden`, which runs the SDK; see its README to regenerate it.

use serde::Deserialize;
use slashfs_zg::{Hash, MerkleTree};

const FIXTURES: &str = include_str!("fixtures/merkle.json");

/// How many sample bytes each fixture records, to tell a sample mismatch from a tree one.
const SAMPLE_HEAD: usize = 16;

#[derive(Deserialize)]
struct Fixtures {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    size: usize,
    root: String,
    /// The first bytes of the sample the generator hashed.
    sample_head: String,
    nodes: Vec<FixtureNode>,
    segments: usize,
    proofs: Vec<FixtureProof>,
}

#[derive(Deserialize)]
struct FixtureProof {
    segment: usize,
    lemma: Vec<String>,
    path: Vec<bool>,
}

#[derive(Deserialize)]
struct FixtureNode {
    root: String,
    height: u32,
}

fn cases() -> Vec<Case> {
    serde_json::from_str::<Fixtures>(FIXTURES)
        .expect("fixtures/merkle.json is malformed")
        .cases
}

/// The bytes the generator hashed: byte `i` is the low byte of SplitMix64 of `i`.
fn sample(len: usize) -> Vec<u8> {
    (0..len as u64)
        .map(|i| {
            let mut z = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) as u8
        })
        .collect()
}

fn hash_hex(hash: &Hash) -> String {
    format!("0x{}", hex::encode(hash))
}

fn tree(case: &Case) -> MerkleTree {
    MerkleTree::new(&sample(case.size)).unwrap_or_else(|e| panic!("{}: {e}", case.name))
}

/// If this fails, `sample` here and in `tools/zg-golden` have drifted apart, and the other
/// failures are about the sample, not the tree.
#[test]
fn every_fixture_hashed_the_same_sample_bytes() {
    for case in cases() {
        let head = &sample(case.size)[..case.size.min(SAMPLE_HEAD)];
        assert_eq!(hex::encode(head), case.sample_head, "{}", case.name);
    }
}

#[test]
fn every_fixture_has_the_sdks_root() {
    for case in cases() {
        assert_eq!(hash_hex(&tree(&case).root()), case.root, "{}", case.name);
    }
}

#[test]
fn every_fixture_has_the_sdks_submission_nodes() {
    for case in cases() {
        let ours: Vec<(String, u32)> = tree(&case)
            .submission_nodes()
            .iter()
            .map(|n| (hash_hex(&n.root), n.height))
            .collect();
        let sdk: Vec<(String, u32)> = case
            .nodes
            .iter()
            .map(|n| (n.root.clone(), n.height))
            .collect();
        assert_eq!(ours, sdk, "{}", case.name);
    }
}

#[test]
fn every_segment_has_the_sdks_proof() {
    for case in cases() {
        let tree = tree(&case);
        assert_eq!(tree.num_segments(), case.segments, "{}", case.name);
        for sdk in &case.proofs {
            let ours = tree
                .proof(sdk.segment)
                .unwrap_or_else(|e| panic!("{} segment {}: {e}", case.name, sdk.segment));
            let lemma: Vec<String> = ours.lemma.iter().map(hash_hex).collect();
            assert_eq!(lemma, sdk.lemma, "{} segment {}", case.name, sdk.segment);
            assert_eq!(ours.path, sdk.path, "{} segment {}", case.name, sdk.segment);
        }
    }
}

#[test]
fn the_fixtures_cover_adr_0007s_sizes_with_a_proof_for_every_segment() {
    let cases = cases();
    let segment = slashfs_zg::SEGMENT_SIZE;
    // 1 byte, 256 bytes, one segment, one segment and one byte, and multi-segment sizes
    // that aren't powers of two.
    for size in [
        1,
        256,
        segment,
        segment + 1,
        3 * segment + 1000,
        16 * segment + 1,
    ] {
        assert!(
            cases.iter().any(|c| c.size == size),
            "no fixture of {size} bytes"
        );
    }
    for case in &cases {
        let segments: Vec<usize> = case.proofs.iter().map(|p| p.segment).collect();
        assert_eq!(
            segments,
            (0..case.segments).collect::<Vec<_>>(),
            "{}",
            case.name
        );
    }
}
