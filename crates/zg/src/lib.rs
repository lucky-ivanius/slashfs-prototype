//! slashfs's own minimal 0G Storage client. It signs nothing and needs no wallet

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
