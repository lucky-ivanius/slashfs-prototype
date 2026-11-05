//! The JSON-RPC client for a 0G storage node, and the file records it returns (SPEC §5.4,
//! §7).
//!
//! It covers the calls a client that signs nothing needs (ADR-0007): looking a file up by
//! its sequence number, uploading segments with their proofs, and downloading a range of
//! a file's 256-byte sectors. The methods and wire types follow the 0G Rust SDK's
//! `node/client_zgs.rs` and `node/types.rs`.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{Error, Result};
use crate::merkle::Hash;
use crate::rpc::{RpcClient, default_http_client};
use crate::segment::SegmentWithProof;
use crate::shard::ShardConfig;

/// A file's transaction in the Flow, as a storage node reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transaction {
    /// The KV streams the transaction writes to, as 256-bit big-endian numbers. Plain
    /// file uploads have none.
    #[serde(with = "crate::encoding::quantities")]
    pub stream_ids: Vec<Hash>,
    /// Data carried in the transaction itself, usually none.
    pub data: Vec<u8>,
    /// The file's 0G Merkle root.
    #[serde(with = "crate::encoding::hash")]
    pub data_merkle_root: Hash,
    /// The file's first 256-byte sector in the Flow. Divided by
    /// [`SECTORS_PER_SEGMENT`](crate::SECTORS_PER_SEGMENT), its first global segment.
    pub start_entry_index: u64,
    /// The file's size in bytes, before padding.
    pub size: u64,
    /// The transaction's sequence number in the Flow.
    pub seq: u64,
}

/// What a storage node knows about a file (`zgs_getFileInfoByTxSeq`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    /// The file's Flow transaction.
    pub tx: Transaction,
    /// Whether the node holds every segment of its shard and has finalized the file.
    pub finalized: bool,
    /// Whether the node holds segments of the file in its cache, not yet in the Flow.
    pub is_cached: bool,
    /// How many of the file's segments the node has received.
    pub uploaded_seg_num: u64,
}

/// A JSON-RPC client for one storage node, with the node's shard config.
#[derive(Debug, Clone)]
pub struct StorageNodeClient {
    rpc: RpcClient,
    shard_config: ShardConfig,
}

/// Bytes the node sends as base64.
#[derive(Deserialize)]
struct Base64(#[serde(with = "crate::encoding::base64_bytes")] Vec<u8>);

impl StorageNodeClient {
    /// A client for the node at `url` whose shard config is already known, such as from
    /// the indexer. It uses its own HTTP client with
    /// [`DEFAULT_TIMEOUT`](crate::DEFAULT_TIMEOUT) per call.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidUrl`] if `url` is not an `http(s)` URL,
    /// [`Error::InvalidShardConfig`] if `shard_config` is invalid, and
    /// [`Error::HttpClient`] if the HTTP client cannot be built.
    pub fn new(url: &str, shard_config: ShardConfig) -> Result<Self> {
        Self::with_http_client(default_http_client()?, url, shard_config)
    }

    /// [`new`](Self::new) with the caller's HTTP client, so that clients share its
    /// connection pool and timeouts.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidUrl`] if `url` is not an `http(s)` URL, and
    /// [`Error::InvalidShardConfig`] if `shard_config` is invalid.
    pub fn with_http_client(
        http: reqwest::Client,
        url: &str,
        shard_config: ShardConfig,
    ) -> Result<Self> {
        if !shard_config.is_valid() {
            return Err(Error::InvalidShardConfig {
                url: url.to_string(),
                config: shard_config,
            });
        }
        Ok(Self {
            rpc: RpcClient::new(http, url)?,
            shard_config,
        })
    }

    /// The node's URL, as given.
    #[must_use]
    pub fn url(&self) -> &str {
        self.rpc.url()
    }

    /// The node's shard config, as given when the client was built.
    #[must_use]
    pub fn shard_config(&self) -> ShardConfig {
        self.shard_config
    }

    /// Asks the node for its shard config (`zgs_getShardConfig`). It may differ from
    /// [`shard_config`](Self::shard_config) if the node was reconfigured.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`], [`Error::HttpStatus`], [`Error::Rpc`] or
    /// [`Error::Decode`] if the call fails.
    pub async fn get_shard_config(&self) -> Result<ShardConfig> {
        self.rpc.call("zgs_getShardConfig", None).await
    }

    /// Looks up the file of Flow transaction `tx_seq` (`zgs_getFileInfoByTxSeq`). `None`
    /// means the node has not seen the transaction yet.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`], [`Error::HttpStatus`], [`Error::Rpc`] or
    /// [`Error::Decode`] if the call fails.
    pub async fn get_file_info_by_tx_seq(&self, tx_seq: u64) -> Result<Option<FileInfo>> {
        self.rpc
            .call("zgs_getFileInfoByTxSeq", Some(json!([tx_seq])))
            .await
    }

    /// Uploads segments of a file with their proofs (`zgs_uploadSegments`). The node
    /// checks each proof against the root its Flow transaction recorded. This is
    /// unsigned: it needs no wallet.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`], [`Error::HttpStatus`], [`Error::Rpc`] or
    /// [`Error::Decode`] if the call fails. A node that already has a segment answers
    /// with an [`Error::Rpc`] for which [`Error::is_duplicate_upload`] is true.
    pub async fn upload_segments(&self, segments: &[SegmentWithProof]) -> Result<()> {
        self.rpc
            .call("zgs_uploadSegments", Some(json!([segments])))
            .await
    }

    /// Downloads sectors `[start_index, end_index)` of the file of Flow transaction
    /// `tx_seq` (`zgs_downloadSegmentByTxSeq`). Indexes count 256-byte sectors from the
    /// file's start, and the range must lie in one segment. `None` means the node does
    /// not hold them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`], [`Error::HttpStatus`], [`Error::Rpc`] or
    /// [`Error::Decode`] if the call fails.
    pub async fn download_segment_by_tx_seq(
        &self,
        tx_seq: u64,
        start_index: u64,
        end_index: u64,
    ) -> Result<Option<Vec<u8>>> {
        let segment: Option<Base64> = self
            .rpc
            .call(
                "zgs_downloadSegmentByTxSeq",
                Some(json!([tx_seq, start_index, end_index])),
            )
            .await?;
        Ok(segment.map(|s| s.0))
    }
}
