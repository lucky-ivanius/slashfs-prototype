use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardConfig {
    pub shard_id: u64,
    pub num_shard: u64,
}

impl Default for ShardConfig {
    fn default() -> Self {
        Self {
            shard_id: 0,
            num_shard: 1,
        }
    }
}

impl ShardConfig {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.num_shard.is_power_of_two() && self.shard_id < self.num_shard
    }

    #[must_use]
    pub fn has_segment(&self, segment: u64) -> bool {
        self.num_shard < 2 || segment % self.num_shard == self.shard_id
    }

    /// The first segment from `first` on that this config holds. An invalid config gets
    /// `u64::MAX`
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

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardedNode {
    pub url: String,
    pub config: ShardConfig,
    pub latency: i64,
    pub since: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShardedNodes {
    /// Nodes the indexer's operator trusts. Uploads go only to these
    #[serde(
        default,
        deserialize_with = "crate::encoding::null_as_empty::deserialize"
    )]
    pub trusted: Vec<ShardedNode>,
    #[serde(
        default,
        deserialize_with = "crate::encoding::null_as_empty::deserialize"
    )]
    pub discovered: Vec<ShardedNode>,
}

#[must_use]
pub fn check_replica(configs: &[ShardConfig], expected_replica: usize) -> bool {
    let mut sorted: Vec<&ShardConfig> = configs.iter().collect();
    sorted.sort_unstable_by_key(|c| (c.num_shard, c.shard_id));
    cover(sorted, expected_replica).is_some()
}

/// A small set of `nodes` that holds every segment `expected_replica` times, or `None` if
/// they can't. Nodes with invalid configs are never picked
#[must_use]
pub fn select(nodes: &[ShardedNode], expected_replica: usize) -> Option<Vec<ShardedNode>> {
    let mut sorted: Vec<&ShardedNode> = nodes.iter().collect();
    sorted.sort_unstable_by_key(|n| (n.config.num_shard, n.config.shard_id));
    select_in_order(&sorted, expected_replica)
}

pub(crate) fn select_shuffled(
    nodes: &[ShardedNode],
    expected_replica: usize,
) -> Option<Vec<ShardedNode>> {
    let state = RandomState::new();
    let mut shuffled: Vec<&ShardedNode> = nodes.iter().collect();
    shuffled.sort_by_cached_key(|n| state.hash_one(&n.url));
    select_in_order(&shuffled, expected_replica)
}

fn select_in_order(nodes: &[&ShardedNode], expected_replica: usize) -> Option<Vec<ShardedNode>> {
    let picked = cover(nodes.iter().map(|n| &n.config), expected_replica)?;
    Some(picked.into_iter().map(|i| nodes[i].clone()).collect())
}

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
        if config.is_valid() && root.insert(config.num_shard, config.shard_id, expected_replica) {
            picked.push(i);
        }
        if root.replica >= expected_replica {
            return Some(picked);
        }
    }
    None
}

struct CoverNode {
    children: Option<Box<[CoverNode; 2]>>,
    num_shard: u64,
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
