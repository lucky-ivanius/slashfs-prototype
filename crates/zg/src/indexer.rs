use serde_json::json;

use crate::encoding::hash_to_hex;
use crate::error::{Error, Result};
use crate::merkle::Hash;
use crate::node::StorageNodeClient;
use crate::rpc::{RpcClient, default_http_client};
use crate::shard::{ShardConfig, ShardedNode, ShardedNodes, select_shuffled};
use crate::util::join_all;

#[derive(Debug, Clone)]
pub struct IndexerClient {
    rpc: RpcClient,
}

impl IndexerClient {
    pub fn new(url: &str) -> Result<Self> {
        Self::with_http_client(default_http_client()?, url)
    }

    pub fn with_http_client(http: reqwest::Client, url: &str) -> Result<Self> {
        Ok(Self {
            rpc: RpcClient::new(http, url)?,
        })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        self.rpc.url()
    }

    pub async fn get_shard_nodes(&self) -> Result<ShardedNodes> {
        self.rpc.call("indexer_getShardedNodes", None).await
    }

    /// The storage nodes that hold the file with Merkle root `root`. `None` means the indexer
    /// doesn't know yet
    pub async fn get_file_locations(&self, root: &Hash) -> Result<Option<Vec<ShardedNode>>> {
        self.rpc
            .call("indexer_getFileLocations", Some(json!([hash_to_hex(root)])))
            .await
    }

    pub fn storage_node(&self, node: &ShardedNode) -> Result<StorageNodeClient> {
        StorageNodeClient::with_http_client(self.rpc.http().clone(), &node.url, node.config)
    }

    /// Picks trusted nodes, skipping `discarded`, that hold every segment `expected_replica`
    /// times. Asks each node for its shard config and shuffles them to spread uploads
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

    async fn with_current_config(&self, mut node: ShardedNode) -> Option<ShardedNode> {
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
