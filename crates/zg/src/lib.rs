//! slashfs's own minimal 0G Storage client (ADR-0007).
//!
//! It deals only in 0G concepts, and knows nothing about Packs, Drives or the Coordinator.
//!
//! - [`MerkleTree`] takes a file's bytes and returns its 0G Merkle root, the submission
//!   `nodes` the Flow contract expects, and the proof of any segment.
//! - [`SegmentWithProof`] is one segment of a file with its proof, cut the way storage
//!   nodes take uploads, and checks itself the way they do.
//! - [`ShardConfig`] says which segments a storage node holds, and [`select`] and
//!   [`check_replica`] find sets of nodes that hold every segment (SPEC §5.4).
//! - [`StorageNodeClient`] and [`IndexerClient`] are async JSON-RPC clients for storage
//!   nodes and the indexer. They run on the caller's async runtime and sign nothing: the
//!   client needs no wallet and no EVM RPC endpoint.
//!
//! The wire format and the tree follow the pinned 0G Rust SDK exactly, without depending
//! on it or on any EVM library; `tests/golden.rs` checks the tree against vectors the SDK
//! wrote.
//!
//! ```
//! use slashfs_zg::{MerkleTree, SegmentWithProof};
//!
//! let file = b"hello, 0G";
//! let tree = MerkleTree::new(file)?;
//! // What the Flow contract's `Submission` lists, and the root it derives from them.
//! let nodes = tree.submission_nodes();
//! assert_eq!(nodes.len(), 1);
//! assert_eq!(nodes[0].root, tree.root());
//! // What a storage node checks before it accepts segment 0.
//! let proof = tree.proof(0)?;
//! assert_eq!(proof.lemma, [tree.root()]);
//! // The upload of segment 0: the file's one sector, zero-padded.
//! let segment = SegmentWithProof::new(file, &tree, 0)?;
//! assert_eq!(segment.data.len(), 256);
//! segment.validate()?;
//! # Ok::<(), slashfs_zg::Error>(())
//! ```

pub mod error;
pub mod indexer;
pub mod merkle;
pub mod node;
pub mod segment;
pub mod shard;

mod encoding;
mod rpc;
mod util;

pub use error::{Error, Result};
pub use indexer::IndexerClient;
pub use merkle::{
    Hash, MerkleTree, Proof, SECTOR_SIZE, SECTORS_PER_SEGMENT, SEGMENT_SIZE, SubmissionNode,
};
pub use node::{FileInfo, StorageNodeClient, Transaction};
pub use rpc::DEFAULT_TIMEOUT;
pub use segment::{SegmentWithProof, data_segments, segment_range};
pub use shard::{ShardConfig, ShardedNode, ShardedNodes, check_replica, select};
