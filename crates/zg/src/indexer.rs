//! The JSON-RPC client for a 0G storage indexer (SPEC §5.4).
//!
//! The indexer lists the network's storage nodes and says which of them hold a file. It
//! follows the 0G Rust SDK's `indexer/client.rs`.

use serde_json::json;

use crate::encoding::hash_to_hex;
use crate::error::{Error, Result};
use crate::merkle::Hash;
use crate::node::StorageNodeClient;
use crate::rpc::{RpcClient, default_http_client};
use crate::shard::{ShardConfig, ShardedNode, ShardedNodes, select_shuffled};
use crate::util::join_all;

/// A JSON-RPC client for a 0G storage indexer.
#[derive(Debug, Clone)]
pub struct IndexerClient {
    rpc: RpcClient,
}

impl IndexerClient {
    /// A client for the indexer at `url`. It uses its own HTTP client with
    /// [`DEFAULT_TIMEOUT`](crate::DEFAULT_TIMEOUT) per call, and shares it with the
    /// storage-node clients it builds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidUrl`] if `url` is not an `http(s)` URL, and
    /// [`Error::HttpClient`] if the HTTP client cannot be built.
    pub fn new(url: &str) -> Result<Self> {
        Self::with_http_client(default_http_client()?, url)
    }

    /// [`new`](Self::new) with the caller's HTTP client.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidUrl`] if `url` is not an `http(s)` URL.
    pub fn with_http_client(http: reqwest::Client, url: &str) -> Result<Self> {
        Ok(Self {
            rpc: RpcClient::new(http, url)?,
        })
    }

    /// The indexer's URL, as given.
    #[must_use]
    pub fn url(&self) -> &str {
        self.rpc.url()
    }

    /// Lists the indexer's trusted and discovered storage nodes
    /// (`indexer_getShardedNodes`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`], [`Error::HttpStatus`], [`Error::Rpc`] or
    /// [`Error::Decode`] if the call fails.
    pub async fn get_shard_nodes(&self) -> Result<ShardedNodes> {
        self.rpc.call("indexer_getShardedNodes", None).await
    }

    /// Lists the storage nodes that hold the file with Merkle root `root`
    /// (`indexer_getFileLocations`). `None` means the indexer does not know yet.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`], [`Error::HttpStatus`], [`Error::Rpc`] or
    /// [`Error::Decode`] if the call fails. The indexer answers an [`Error::Rpc`] for a
    /// root none of its trusted nodes has.
    pub async fn get_file_locations(&self, root: &Hash) -> Result<Option<Vec<ShardedNode>>> {
        self.rpc
            .call("indexer_getFileLocations", Some(json!([hash_to_hex(root)])))
            .await
    }

    /// A client for `node`, with the shard config the indexer listed, sharing this
    /// client's HTTP connection pool.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidUrl`] or [`Error::InvalidShardConfig`] if the indexer's
    /// record is unusable.
    pub fn storage_node(&self, node: &ShardedNode) -> Result<StorageNodeClient> {
        StorageNodeClient::with_http_client(self.rpc.http().clone(), &node.url, node.config)
    }

    /// Picks trusted storage nodes that together hold every segment `expected_replica`
    /// times, for an upload.
    ///
    /// As the 0G SDK's `select_nodes` does, it skips nodes whose URL is in `discarded`,
    /// asks every other trusted node for its current shard config, drops nodes that do
    /// not answer or answer an invalid config, and picks among the rest in a random
    /// order, so uploads spread over the nodes. Each client carries the config its node
    /// just reported.
    ///
    /// # Errors
    ///
    /// Returns the [`get_shard_nodes`](Self::get_shard_nodes) error if the indexer
    /// cannot be asked, [`Error::NotEnoughNodes`] if fewer than `expected_replica` nodes
    /// are usable, and [`Error::ShardsNotCovered`] if they do not cover every shard
    /// `expected_replica` times.
    pub async fn select_nodes(
        &self,
        expected_replica: usize,
        discarded: &[String],
    ) -> Result<Vec<StorageNodeClient>> {
        let trusted = self.get_shard_nodes().await?.trusted;
        let checked = join_all(
            trusted
                .into_iter()
                .filter(|node| !discarded.contains(&node.url))
                .map(|node| self.with_current_config(node)),
        )
        .await;
        let usable: Vec<ShardedNode> = checked.into_iter().flatten().collect();
        if usable.len() < expected_replica {
            return Err(Error::NotEnoughNodes {
                available: usable.len(),
                required: expected_replica,
            });
        }
        let selected = select_shuffled(&usable, expected_replica)
            .ok_or(Error::ShardsNotCovered { expected_replica })?;
        selected
            .iter()
            .map(|node| self.storage_node(node))
            .collect()
    }

    /// `node` with the shard config it reports now, or `None` if it does not answer or
    /// reports an invalid one.
    async fn with_current_config(&self, mut node: ShardedNode) -> Option<ShardedNode> {
        // The config is a placeholder until the node reports its own.
        let client = self.storage_node(&ShardedNode {
            config: ShardConfig::default(),
            ..node.clone()
        });
        let config = client.ok()?.get_shard_config().await.ok()?;
        config.is_valid().then(|| {
            node.config = config;
            node
        })
    }
}
