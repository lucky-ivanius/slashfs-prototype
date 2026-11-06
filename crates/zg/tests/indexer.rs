//! `IndexerClient` against a fake indexer and fake storage nodes.

mod common;

use common::{answer, hash, hash_hex, only_call};
use serde_json::{Value, json};
use slashfs_zg::{Error, IndexerClient, ShardConfig, ShardedNode, check_replica};

fn record(url: &str, shard_id: u64, num_shard: u64) -> Value {
    json!({
        "url": url,
        "config": { "shardId": shard_id, "numShard": num_shard },
        "latency": 12,
        "since": 1_700_000_000
    })
}

#[tokio::test]
async fn shard_nodes_are_listed_with_no_params_and_a_null_list_is_empty() {
    let mut server = mockito::Server::new_async().await;
    // The Go indexer encodes an empty slice as null.
    let (_mock, calls) = answer(
        &mut server,
        "indexer_getShardedNodes",
        json!({ "result": {
            "trusted": [record("http://node-a:5678", 0, 2), record("http://node-b:5678", 1, 2)],
            "discovered": null
        }}),
    )
    .await;
    let indexer = IndexerClient::new(&server.url()).unwrap();

    let nodes = indexer.get_shard_nodes().await.unwrap();

    assert_eq!(
        only_call(&calls),
        json!({ "jsonrpc": "2.0", "method": "indexer_getShardedNodes" })
    );
    assert_eq!(
        nodes.trusted,
        [
            ShardedNode {
                url: "http://node-a:5678".to_string(),
                config: ShardConfig {
                    shard_id: 0,
                    num_shard: 2
                },
                latency: 12,
                since: 1_700_000_000,
            },
            ShardedNode {
                url: "http://node-b:5678".to_string(),
                config: ShardConfig {
                    shard_id: 1,
                    num_shard: 2
                },
                latency: 12,
                since: 1_700_000_000,
            },
        ]
    );
    assert!(nodes.discovered.is_empty());
}

#[tokio::test]
async fn file_locations_are_asked_for_by_hex_root() {
    let mut server = mockito::Server::new_async().await;
    let (_mock, calls) = answer(
        &mut server,
        "indexer_getFileLocations",
        json!({ "result": [record("http://node-a:5678", 0, 1)] }),
    )
    .await;
    let indexer = IndexerClient::new(&server.url()).unwrap();

    let found = indexer.get_file_locations(&hash(0xcd)).await.unwrap();

    assert_eq!(
        only_call(&calls),
        json!({
            "jsonrpc": "2.0",
            "method": "indexer_getFileLocations",
            "params": [hash_hex(0xcd)]
        })
    );
    let found = found.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].url, "http://node-a:5678");

    // A client for a located node keeps the indexer's shard config.
    let client = indexer.storage_node(&found[0]).unwrap();
    assert_eq!(client.url(), "http://node-a:5678");
    assert_eq!(client.shard_config(), ShardConfig::default());
}

#[tokio::test]
async fn an_unknown_file_has_no_locations() {
    let mut server = mockito::Server::new_async().await;
    let (_mock, _) = answer(
        &mut server,
        "indexer_getFileLocations",
        json!({ "result": null }),
    )
    .await;
    let indexer = IndexerClient::new(&server.url()).unwrap();
    assert_eq!(indexer.get_file_locations(&hash(1)).await.unwrap(), None);
}

/// A fake storage node that reports `shard` (`{"result": …}` or `{"error": …}`) as its
/// shard config.
async fn storage_node(shard: Value) -> mockito::ServerGuard {
    let mut server = mockito::Server::new_async().await;
    // The server keeps the mock after the handle is dropped.
    answer(&mut server, "zgs_getShardConfig", shard).await;
    server
}

fn config(shard_id: u64, num_shard: u64) -> Value {
    json!({ "result": { "shardId": shard_id, "numShard": num_shard } })
}

#[tokio::test]
async fn upload_nodes_cover_every_shard_with_the_configs_the_nodes_report() {
    // The indexer's configs are stale: each node reports its current one.
    let half0 = storage_node(config(0, 2)).await;
    let half1 = storage_node(config(1, 2)).await;
    let broken = storage_node(json!({ "error": { "code": -32603, "message": "down" } })).await;
    let invalid = storage_node(config(5, 3)).await;
    let discarded = storage_node(config(0, 1)).await;
    let mut server = mockito::Server::new_async().await;
    let (_mock, _) = answer(
        &mut server,
        "indexer_getShardedNodes",
        json!({ "result": {
            "trusted": [
                record(&half0.url(), 0, 1),
                record(&broken.url(), 0, 1),
                record(&half1.url(), 0, 1),
                record(&invalid.url(), 0, 1),
                record(&discarded.url(), 0, 1),
            ],
            "discovered": [record("http://elsewhere:5678", 0, 1)]
        }}),
    )
    .await;
    let indexer = IndexerClient::new(&server.url()).unwrap();

    for _ in 0..5 {
        let picked = indexer.select_nodes(1, &[discarded.url()]).await.unwrap();
        let mut urls: Vec<&str> = picked.iter().map(|c| c.url()).collect();
        urls.sort_unstable();
        let mut expected = [half0.url(), half1.url()];
        expected.sort_unstable();
        assert_eq!(urls, expected);
        let configs: Vec<ShardConfig> = picked.iter().map(|c| c.shard_config()).collect();
        assert!(check_replica(&configs, 1));
        assert!(configs.iter().all(|c| c.num_shard == 2));
    }
}

#[tokio::test]
async fn too_few_usable_nodes_or_too_few_shards_fail_to_select() {
    let half0 = storage_node(config(0, 2)).await;
    let other_half0 = storage_node(config(0, 2)).await;
    let mut server = mockito::Server::new_async().await;
    let (_mock, _) = answer(
        &mut server,
        "indexer_getShardedNodes",
        json!({ "result": {
            "trusted": [record(&half0.url(), 0, 2), record(&other_half0.url(), 0, 2)],
            "discovered": []
        }}),
    )
    .await;
    let indexer = IndexerClient::new(&server.url()).unwrap();

    // Two nodes, both of shard 0 of 2: nothing holds the odd segments.
    assert!(matches!(
        indexer.select_nodes(1, &[]).await,
        Err(Error::ShardsNotCovered {
            expected_replica: 1
        })
    ));
    assert!(matches!(
        indexer.select_nodes(3, &[]).await,
        Err(Error::NotEnoughNodes {
            available: 2,
            required: 3
        })
    ));
}
