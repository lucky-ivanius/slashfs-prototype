use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{Error, Result};
use crate::merkle::Hash;
use crate::rpc::{RpcClient, default_http_client};
use crate::segment::SegmentWithProof;
use crate::shard::ShardConfig;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transaction {
    #[serde(with = "crate::encoding::quantities")]
    pub stream_ids: Vec<Hash>,
    pub data: Vec<u8>,
    #[serde(with = "crate::encoding::hash")]
    pub data_merkle_root: Hash,
    /// The file's first 256-byte sector in the Flow
    pub start_entry_index: u64,
    pub size: u64,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub tx: Transaction,
    pub finalized: bool,
    pub is_cached: bool,
    pub uploaded_seg_num: u64,
}

#[derive(Debug, Clone)]
pub struct StorageNodeClient {
    rpc: RpcClient,
    shard_config: ShardConfig,
}

#[derive(Deserialize)]
struct Base64(#[serde(with = "crate::encoding::base64_bytes")] Vec<u8>);

impl StorageNodeClient {
    pub fn new(url: &str, shard_config: ShardConfig) -> Result<Self> {
        Self::with_http_client(default_http_client()?, url, shard_config)
    }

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

    #[must_use]
    pub fn url(&self) -> &str {
        self.rpc.url()
    }

    #[must_use]
    pub fn shard_config(&self) -> ShardConfig {
        self.shard_config
    }

    pub async fn get_shard_config(&self) -> Result<ShardConfig> {
        self.rpc.call("zgs_getShardConfig", None).await
    }

    /// `None` means the node has not seen the transaction yet
    pub async fn get_file_info_by_tx_seq(&self, tx_seq: u64) -> Result<Option<FileInfo>> {
        self.rpc
            .call("zgs_getFileInfoByTxSeq", Some(json!([tx_seq])))
            .await
    }

    /// Uploads segments with their proofs, unsigned. A segment the node already has fails with
    /// an error for which [`Error::is_duplicate_upload`] is true
    pub async fn upload_segments(&self, segments: &[SegmentWithProof]) -> Result<()> {
        self.rpc
            .call("zgs_uploadSegments", Some(json!([segments])))
            .await
    }

    /// Downloads sectors `[start_index, end_index)`, counted from the file's start and within
    /// one segment. `None` means the node doesn't hold them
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
