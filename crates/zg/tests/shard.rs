//! Shard configs and covering sets, against the 0G SDK's `common/shard.rs` behaviour.

use serde_json::json;
use slashfs_zg::{ShardConfig, ShardedNode, ShardedNodes, check_replica, select};

fn config(shard_id: u64, num_shard: u64) -> ShardConfig {
    ShardConfig {
        shard_id,
        num_shard,
    }
}

fn node(num_shard: u64, shard_id: u64) -> ShardedNode {
    ShardedNode {
        url: format!("http://node-{shard_id}-of-{num_shard}"),
        config: config(shard_id, num_shard),
        latency: 0,
        since: 0,
    }
}

#[test]
fn a_config_is_valid_only_with_a_power_of_two_of_shards_and_its_shard_below_it() {
    assert!(ShardConfig::default().is_valid());
    assert!(config(3, 4).is_valid());
    assert!(!config(4, 4).is_valid());
    assert!(!config(0, 0).is_valid());
    assert!(!config(1, 3).is_valid());
}

#[test]
fn a_node_holds_the_segments_of_its_shard() {
    let one = ShardConfig::default();
    assert!((0..10).all(|s| one.has_segment(s)));
    let quarter = config(1, 4);
    let held: Vec<u64> = (0..12).filter(|&s| quarter.has_segment(s)).collect();
    assert_eq!(held, [1, 5, 9]);
}

#[test]
fn the_next_segment_of_a_shard_is_the_first_one_it_holds_from_there_on() {
    let quarter = config(1, 4);
    assert_eq!(quarter.next_segment_index(0), 1);
    assert_eq!(quarter.next_segment_index(1), 1);
    assert_eq!(quarter.next_segment_index(2), 5);
    assert_eq!(quarter.next_segment_index(6), 9);
    assert_eq!(ShardConfig::default().next_segment_index(7), 7);
}

#[test]
fn the_next_segment_saturates_instead_of_overflowing() {
    assert_eq!(config(3, 4).next_segment_index(u64::MAX - 1), u64::MAX);
    // An invalid config holds no segment, and must not underflow.
    assert_eq!(config(5, 4).next_segment_index(0), u64::MAX);
}

#[test]
fn configs_and_nodes_have_the_indexers_json_shape() {
    assert_eq!(
        serde_json::to_value(config(1, 4)).unwrap(),
        json!({ "shardId": 1, "numShard": 4 })
    );
    assert_eq!(
        serde_json::to_value(node(4, 1)).unwrap(),
        json!({
            "url": "http://node-1-of-4",
            "config": { "shardId": 1, "numShard": 4 },
            "latency": 0,
            "since": 0
        })
    );
    let nodes: ShardedNodes = serde_json::from_value(json!({ "trusted": null })).unwrap();
    assert_eq!(nodes, ShardedNodes::default());
}

#[test]
fn check_replica_needs_every_shard_held_often_enough() {
    let halves = [config(0, 2), config(1, 2)];
    assert!(check_replica(&halves, 1));
    assert!(!check_replica(&halves, 2));
    assert!(!check_replica(&halves[..1], 1));
    assert!(check_replica(
        &[config(0, 1), config(1, 2), config(0, 2)],
        2
    ));
    assert!(check_replica(&[], 0));
    assert!(!check_replica(&[], 1));
    // A quarter and the other half leave segments 2 mod 4 bare.
    assert!(!check_replica(&[config(0, 4), config(1, 2)], 1));
    // Invalid configs count for nothing.
    assert!(!check_replica(&[config(0, 3)], 1));
}

/// The 0G SDK's own `test_select`.
#[test]
fn select_picks_what_the_sdk_picks() {
    let mut nodes = vec![
        node(4, 0),
        node(4, 2),
        node(4, 3),
        node(1, 0),
        node(2, 0),
        node(8, 1),
        node(8, 5),
    ];
    nodes.extend((0..16).map(|i| node(16, i)));

    let two = select(&nodes, 2).unwrap();
    assert_eq!(
        two,
        [node(1, 0), node(2, 0), node(4, 3), node(8, 1), node(8, 5)]
    );
    assert_eq!(select(&nodes, 3).unwrap().len(), 15);
    assert_eq!(select(&nodes, 4), None);
    assert_eq!(select(&nodes, 0), Some(Vec::new()));
}

#[test]
fn select_never_picks_an_invalid_config() {
    // Zero shards sorts first.
    let nodes = [node(0, 0), node(1, 0)];
    assert_eq!(select(&nodes, 1).unwrap(), [node(1, 0)]);
}
