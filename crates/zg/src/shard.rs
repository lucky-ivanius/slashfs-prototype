//! How 0G shards the Flow across storage nodes (SPEC §5.4).
//!
//! A storage node with shard config `shard_id`/`num_shard` holds every global segment
//! whose index is `shard_id` modulo `num_shard`, where `num_shard` is a power of two. A set
//! of nodes "covers" the Flow `r` times when every segment is on at least `r` of them.
//! This follows the 0G Rust SDK's `common/shard.rs`.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use serde::{Deserialize, Serialize};

/// Which segments of the Flow a storage node holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardConfig {
    /// The node's shard, below `num_shard`.
    pub shard_id: u64,
    /// How many shards the Flow is split into. A power of two.
    pub num_shard: u64,
}

impl Default for ShardConfig {
    /// One shard: the node holds every segment.
    fn default() -> Self {
        Self {
            shard_id: 0,
            num_shard: 1,
        }
    }
}

impl ShardConfig {
    /// Whether 0G allows this config: `num_shard` is a power of two and `shard_id` is
    /// below it.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.num_shard.is_power_of_two() && self.shard_id < self.num_shard
    }

    /// Whether a node with this config holds global segment `segment`.
    #[must_use]
    pub fn has_segment(&self, segment: u64) -> bool {
        self.num_shard < 2 || segment % self.num_shard == self.shard_id
    }

    /// The first global segment from `first` on that a node with this config holds,
    /// saturating at `u64::MAX`. An invalid config holds no segment, so it gets
    /// `u64::MAX`.
    #[must_use]
    pub fn next_segment_index(&self, first: u64) -> u64 {
        if self.num_shard < 2 {
            return first;
        }
        if self.shard_id >= self.num_shard {
            return u64::MAX;
        }
        let base = first - first % self.num_shard;
        let candidate = base.saturating_add(self.shard_id);
        if candidate >= first {
            candidate
        } else {
            candidate.saturating_add(self.num_shard)
        }
    }
}

/// A storage node as the indexer lists it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardedNode {
    /// The node's JSON-RPC URL.
    pub url: String,
    /// The node's shard config, as the indexer last saw it.
    pub config: ShardConfig,
    /// The indexer's last measured round trip to the node, in milliseconds.
    pub latency: i64,
    /// When the indexer first saw the node, as a Unix timestamp.
    pub since: i64,
}

/// The indexer's storage nodes (`indexer_getShardedNodes`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShardedNodes {
    /// Nodes the indexer's operator trusts. Uploads go only to these.
    #[serde(
        default,
        deserialize_with = "crate::encoding::null_as_empty::deserialize"
    )]
    pub trusted: Vec<ShardedNode>,
    /// Nodes the indexer found on the network.
    #[serde(
        default,
        deserialize_with = "crate::encoding::null_as_empty::deserialize"
    )]
    pub discovered: Vec<ShardedNode>,
}

/// Whether nodes with `configs` hold every segment at least `expected_replica` times.
///
/// The 0G SDK's `check_replica`. Invalid configs count for nothing.
#[must_use]
pub fn check_replica(configs: &[ShardConfig], expected_replica: usize) -> bool {
    let mut sorted: Vec<&ShardConfig> = configs.iter().collect();
    sorted.sort_unstable_by_key(|c| (c.num_shard, c.shard_id));
    cover(sorted, expected_replica).is_some()
}

/// A small set of `nodes` that holds every segment `expected_replica` times, or `None` if
/// `nodes` cannot.
///
/// Nodes are tried from the fewest shards up, and one is kept only if it adds a replica of
/// some segment that still needs one, as the 0G SDK's `select` does when not shuffling.
/// Nodes with invalid configs are never picked.
#[must_use]
pub fn select(nodes: &[ShardedNode], expected_replica: usize) -> Option<Vec<ShardedNode>> {
    let mut sorted: Vec<&ShardedNode> = nodes.iter().collect();
    sorted.sort_unstable_by_key(|n| (n.config.num_shard, n.config.shard_id));
    select_in_order(&sorted, expected_replica)
}

/// [`select`] with `nodes` tried in a random order, which spreads uploads over the nodes
/// as the SDK's `select(.., random = true)` does.
pub(crate) fn select_shuffled(
    nodes: &[ShardedNode],
    expected_replica: usize,
) -> Option<Vec<ShardedNode>> {
    // `RandomState` is seeded at random, which is all the shuffle needs.
    let state = RandomState::new();
    let mut shuffled: Vec<&ShardedNode> = nodes.iter().collect();
    shuffled.sort_by_cached_key(|n| state.hash_one(&n.url));
    select_in_order(&shuffled, expected_replica)
}

fn select_in_order(nodes: &[&ShardedNode], expected_replica: usize) -> Option<Vec<ShardedNode>> {
    let picked = cover(nodes.iter().map(|n| &n.config), expected_replica)?;
    Some(picked.into_iter().map(|i| nodes[i].clone()).collect())
}

/// Tries `configs` in order and returns the positions of those that complete
/// `expected_replica` covers of the Flow, or `None` if they run out first.
fn cover<'a>(
    configs: impl IntoIterator<Item = &'a ShardConfig>,
    expected_replica: usize,
) -> Option<Vec<usize>> {
    if expected_replica == 0 {
        return Some(Vec::new());
    }
    let mut root = CoverNode::new(1);
    let mut picked = Vec::new();
    for (i, config) in configs.into_iter().enumerate() {
        // An invalid `num_shard` would never meet a level of the tree.
        if config.is_valid() && root.insert(config.num_shard, config.shard_id, expected_replica) {
            picked.push(i);
        }
        if root.replica >= expected_replica {
            return Some(picked);
        }
    }
    None
}

/// A node of the binary tree of shards: the root is the whole Flow, and the children of a
/// node of `n` shards are its two halves at `2n` shards. `replica` is how many times every
/// segment under the node is held.
struct CoverNode {
    children: Option<Box<[CoverNode; 2]>>,
    num_shard: u64,
    /// Replicas added to this whole subtree and not yet pushed to the children.
    pending: usize,
    replica: usize,
}

impl CoverNode {
    fn new(num_shard: u64) -> Self {
        Self {
            children: None,
            num_shard,
            pending: 0,
            replica: 0,
        }
    }

    /// Adds a node holding shard `shard_id` of `num_shard` (relative to this subtree) if
    /// some segment under it still needs a replica, and says whether it did.
    fn insert(&mut self, num_shard: u64, shard_id: u64, expected_replica: usize) -> bool {
        if self.replica >= expected_replica {
            return false;
        }
        if self.num_shard == num_shard {
            self.replica += 1;
            self.pending += 1;
            return true;
        }
        let children = self.push_down();
        let half = usize::from(shard_id % 2 == 1);
        let inserted = children[half].insert(num_shard, shard_id >> 1, expected_replica);
        let replica = children[0].replica.min(children[1].replica);
        self.replica = replica;
        inserted
    }

    /// Makes the children if they don't exist yet, hands them the pending replicas, and
    /// returns them.
    fn push_down(&mut self) -> &mut [CoverNode; 2] {
        let num_shard = self.num_shard << 1;
        let pending = std::mem::take(&mut self.pending);
        let children = self.children.get_or_insert_with(|| {
            Box::new([CoverNode::new(num_shard), CoverNode::new(num_shard)])
        });
        for child in children.iter_mut() {
            child.replica += pending;
            child.pending += pending;
        }
        children
    }
}
