//! Prints golden vectors for `slashfs-zg`'s 0G Merkle tree, computed by the pinned 0G Rust
//! SDK, as JSON on stdout (ADR-0007). See README.md.
//!
//! For each sample size it records the file's Merkle root, the Flow submission `nodes`, and
//! the proof of every segment. Before printing, it checks each data segment's proof the way
//! a storage node does, so a fixture can't record a proof that 0G would reject.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use ethers::types::{Address, H256};
use serde_json::{Value, json};
use zg_storage_client::core::dataflow::{
    DEFAULT_CHUNK_SIZE, DEFAULT_SEGMENT_SIZE, IterableData, merkle_tree, padded_segment_root,
    read_at,
};
use zg_storage_client::core::flow::Flow;
use zg_storage_client::core::in_mem::DataInMemory;

const SEGMENT: usize = DEFAULT_SEGMENT_SIZE;

/// The sample sizes, in bytes. Keep in step with ADR-0007's list, and add a case here
/// rather than editing the fixtures by hand.
const CASES: &[(&str, usize)] = &[
    ("one byte", 1),
    ("one sector", 256),
    ("three sectors and one byte", 3 * 256 + 1),
    ("seventeen sectors", 17 * 256),
    ("one segment", SEGMENT),
    ("one segment and one byte", SEGMENT + 1),
    ("two segments", 2 * SEGMENT),
    ("three segments and 1000 bytes", 3 * SEGMENT + 1000),
    // 16385 sectors pad to 18 segments, so the tree has a segment with no data in it.
    ("sixteen segments and one byte", 16 * SEGMENT + 1),
    ("twenty-five segments and 1000 bytes", 25 * SEGMENT + 1000),
];

/// The sample bytes for a case: byte `i` is the low byte of SplitMix64 of `i`. Every
/// sector differs, so a tree that mixes up sectors or segments gets a different root.
/// `slashfs-zg`'s tests generate the same bytes.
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

/// How many sample bytes each case records, so `golden.rs` can tell a sample that drifted
/// from a tree that did.
const SAMPLE_HEAD: usize = 16;

/// A 32-byte hash as `0x`-prefixed hex.
fn hash_hex(hash: &[u8; 32]) -> String {
    format!("0x{}", hex::encode(hash))
}

async fn case(name: &str, size: usize) -> Result<Value> {
    let bytes = sample(size);
    let sample_head = hex::encode(&bytes[..size.min(SAMPLE_HEAD)]);
    let data = Arc::new(DataInMemory::new(bytes)?);
    let tree = merkle_tree(Arc::clone(&data) as Arc<dyn IterableData>).await?;
    let submission = Flow::new(Arc::clone(&data) as Arc<dyn IterableData>, Vec::new())
        .create_submission(Address::zero())
        .await?;

    let nodes: Vec<Value> = submission
        .data
        .nodes
        .iter()
        .map(|n| json!({ "root": hash_hex(&n.root), "height": n.height.as_u64() }))
        .collect();

    let segments = tree.leaf_nodes.len();
    let data_segments = size.div_ceil(SEGMENT);
    let mut proofs = Vec::with_capacity(segments);
    for index in 0..segments {
        let proof = tree.proof_at(index);
        if index < data_segments {
            check_like_a_storage_node(&data, tree.root(), index, &proof)
                .with_context(|| format!("{name}: segment {index}"))?;
        }
        proofs.push(json!({
            "segment": index,
            "lemma": proof.lemma.iter().map(|h| hash_hex(h.as_fixed_bytes())).collect::<Vec<_>>(),
            "path": proof.path,
        }));
    }

    Ok(json!({
        "name": name,
        "size": size,
        "sample_head": sample_head,
        "root": hash_hex(tree.root().as_fixed_bytes()),
        "segments": segments,
        "nodes": nodes,
        "proofs": proofs,
    }))
}

/// Checks a segment's proof as a storage node does before it accepts the segment: the
/// segment as uploaded (cut to its whole sectors), padded the way the Flow pads it.
fn check_like_a_storage_node(
    data: &DataInMemory,
    root: H256,
    index: usize,
    proof: &zg_storage_client::core::merkle::proof::Proof,
) -> Result<()> {
    let size = data.size() as usize;
    let mut bytes = read_at(data, SEGMENT, (index * SEGMENT) as i64, data.padded_size())?;
    let sectors = size.div_ceil(DEFAULT_CHUNK_SIZE);
    let first = index * (SEGMENT / DEFAULT_CHUNK_SIZE);
    bytes.truncate(DEFAULT_CHUNK_SIZE * (sectors - first).min(SEGMENT / DEFAULT_CHUNK_SIZE));
    let (segment_root, segments) = padded_segment_root(index as u64, &bytes, size as u64);
    proof.validate_hash(root, segment_root, index as u64, segments)?;
    ensure!(
        proof.lemma[0] == segment_root,
        "proof does not start at the segment root"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut cases = Vec::with_capacity(CASES.len());
    for &(name, size) in CASES {
        cases.push(case(name, size).await?);
    }
    let out = json!({
        "generator": "tools/zg-golden",
        "sdk": "0g-storage-sdk-rust @ 660268e4",
        "data": "byte i is the low byte of SplitMix64(i)",
        "cases": cases,
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
