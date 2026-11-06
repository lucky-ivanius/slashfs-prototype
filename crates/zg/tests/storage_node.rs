//! `StorageNodeClient` against a fake storage node: the exact JSON-RPC requests it sends,
//! and the decoding of responses in the shapes the node and the 0G SDK use.

mod common;

use common::{answer, hash, hash_hex, only_call, sample};
use serde_json::{Value, json};
use slashfs_zg::{
    Error, FileInfo, MerkleTree, SegmentWithProof, ShardConfig, StorageNodeClient, Transaction,
    data_segments,
};

async fn node() -> (mockito::ServerGuard, StorageNodeClient) {
    let server = mockito::Server::new_async().await;
    let config = ShardConfig {
        shard_id: 1,
        num_shard: 4,
    };
    let client = StorageNodeClient::new(&server.url(), config).unwrap();
    (server, client)
}

#[tokio::test]
async fn a_client_reports_its_url_and_shard_config() {
    let (server, client) = node().await;
    assert_eq!(client.url(), server.url());
    assert_eq!(
        client.shard_config(),
        ShardConfig {
            shard_id: 1,
            num_shard: 4
        }
    );
}

#[tokio::test]
async fn file_info_is_looked_up_by_sequence_number() {
    let (mut server, client) = node().await;
    // A storage node's `FileInfo`, with the fields this client ignores (`merkleNodes`,
    // `pruned`) that newer nodes send.
    let (_mock, calls) = answer(
        &mut server,
        "zgs_getFileInfoByTxSeq",
        json!({ "result": {
            "tx": {
                "streamIds": ["0x1"],
                "data": [1, 2],
                "dataMerkleRoot": hash_hex(0xab),
                "merkleNodes": [[11, hash_hex(0xab)]],
                "startEntryIndex": 3072,
                "size": 262_145,
                "seq": 77
            },
            "finalized": false,
            "isCached": true,
            "uploadedSegNum": 1,
            "pruned": false
        }}),
    )
    .await;

    let info = client.get_file_info_by_tx_seq(77).await.unwrap().unwrap();

    assert_eq!(
        only_call(&calls),
        json!({ "jsonrpc": "2.0", "method": "zgs_getFileInfoByTxSeq", "params": [77] })
    );
    let mut stream = [0; 32];
    stream[31] = 1;
    assert_eq!(
        info,
        FileInfo {
            tx: Transaction {
                stream_ids: vec![stream],
                data: vec![1, 2],
                data_merkle_root: hash(0xab),
                start_entry_index: 3072,
                size: 262_145,
                seq: 77,
            },
            finalized: false,
            is_cached: true,
            uploaded_seg_num: 1,
        }
    );
}

#[tokio::test]
async fn an_unknown_sequence_number_is_none() {
    let (mut server, client) = node().await;
    let (_mock, _) = answer(
        &mut server,
        "zgs_getFileInfoByTxSeq",
        json!({ "result": null }),
    )
    .await;
    assert_eq!(client.get_file_info_by_tx_seq(5).await.unwrap(), None);
}

#[tokio::test]
async fn file_info_encodes_as_the_sdk_does() {
    let info = FileInfo {
        tx: Transaction {
            stream_ids: Vec::new(),
            data: Vec::new(),
            data_merkle_root: hash(0x01),
            start_entry_index: 1024,
            size: 10,
            seq: 3,
        },
        finalized: true,
        is_cached: false,
        uploaded_seg_num: 1,
    };
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({
            "tx": {
                "streamIds": [],
                "data": [],
                "dataMerkleRoot": hash_hex(0x01),
                "startEntryIndex": 1024,
                "size": 10,
                "seq": 3
            },
            "finalized": true,
            "isCached": false,
            "uploadedSegNum": 1
        })
    );
}

#[tokio::test]
async fn sectors_are_downloaded_by_sequence_number_as_base64() {
    let (mut server, client) = node().await;
    // "AAEC" is base64 for [0, 1, 2].
    let (_mock, calls) = answer(
        &mut server,
        "zgs_downloadSegmentByTxSeq",
        json!({ "result": "AAEC" }),
    )
    .await;

    let bytes = client
        .download_segment_by_tx_seq(9, 1025, 1027)
        .await
        .unwrap();

    assert_eq!(
        only_call(&calls),
        json!({
            "jsonrpc": "2.0",
            "method": "zgs_downloadSegmentByTxSeq",
            "params": [9, 1025, 1027]
        })
    );
    assert_eq!(bytes, Some(vec![0, 1, 2]));
}

#[tokio::test]
async fn sectors_a_node_does_not_hold_are_none() {
    let (mut server, client) = node().await;
    let (_mock, _) = answer(
        &mut server,
        "zgs_downloadSegmentByTxSeq",
        json!({ "result": null }),
    )
    .await;
    assert_eq!(
        client.download_segment_by_tx_seq(9, 0, 1).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn the_shard_config_call_sends_no_params() {
    let (mut server, client) = node().await;
    let (_mock, calls) = answer(
        &mut server,
        "zgs_getShardConfig",
        json!({ "result": { "shardId": 3, "numShard": 8 } }),
    )
    .await;

    let config = client.get_shard_config().await.unwrap();

    assert_eq!(
        only_call(&calls),
        json!({ "jsonrpc": "2.0", "method": "zgs_getShardConfig" })
    );
    assert_eq!(
        config,
        ShardConfig {
            shard_id: 3,
            num_shard: 8
        }
    );
}

#[tokio::test]
async fn uploaded_segments_carry_the_sdks_wire_format_and_proofs_that_check_out() {
    let (mut server, client) = node().await;
    let (_mock, calls) = answer(&mut server, "zgs_uploadSegments", json!({ "result": null })).await;
    // Three segments and 1000 bytes: the last segment is cut to 4 sectors.
    let file = sample(3 * slashfs_zg::SEGMENT_SIZE + 1000);
    let tree = MerkleTree::new(&file).unwrap();
    let segments: Vec<SegmentWithProof> = (0..data_segments(file.len()))
        .map(|i| SegmentWithProof::new(&file, &tree, i).unwrap())
        .collect();

    client.upload_segments(&segments).await.unwrap();

    let call = only_call(&calls);
    assert_eq!(call["jsonrpc"], "2.0");
    assert_eq!(call["method"], "zgs_uploadSegments");
    let params = call["params"].as_array().unwrap();
    assert_eq!(params.len(), 1, "one param: the list of segments");
    let sent = params[0].as_array().unwrap();
    assert_eq!(sent.len(), 4);
    let last = &sent[3];
    let mut keys: Vec<&str> = last
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["data", "fileSize", "index", "proof", "root"]);
    assert_eq!(
        last["root"],
        Value::from(format!("0x{}", hex::encode(tree.root())))
    );
    assert_eq!(last["index"], 3);
    assert_eq!(last["fileSize"], file.len());
    // 4 sectors of base64: 1024 bytes are 1368 characters with padding.
    assert_eq!(last["data"].as_str().unwrap().len(), 1368);
    let proof = tree.proof(3).unwrap();
    assert_eq!(
        last["proof"],
        json!({
            "lemma": proof.lemma.iter().map(|h| format!("0x{}", hex::encode(h))).collect::<Vec<_>>(),
            "path": proof.path,
        })
    );

    // What the node decodes is what was built, and every segment checks out.
    let decoded: Vec<SegmentWithProof> = serde_json::from_value(params[0].clone()).unwrap();
    assert_eq!(decoded, segments);
    for segment in &decoded {
        segment.validate().unwrap();
    }
}

#[tokio::test]
async fn a_json_rpc_error_keeps_its_code_message_and_data() {
    let (mut server, client) = node().await;
    // What a storage node answers for an upload to a finalized file.
    let (_mock, _) = answer(
        &mut server,
        "zgs_uploadSegments",
        json!({ "error": {
            "code": -32602,
            "message": "Invalid params: root",
            "data": "already uploaded and finalized"
        }}),
    )
    .await;

    let err = client.upload_segments(&[]).await.unwrap_err();

    assert!(err.is_duplicate_upload(), "{err}");
    let Error::Rpc {
        method,
        url,
        code,
        message,
        data,
    } = &err
    else {
        panic!("not a JSON-RPC error: {err:?}");
    };
    assert_eq!(*method, "zgs_uploadSegments");
    assert_eq!(*url, server.url());
    assert_eq!(*code, -32602);
    assert_eq!(message, "Invalid params: root");
    assert_eq!(
        data.as_ref(),
        Some(&json!("already uploaded and finalized"))
    );
    assert!(
        err.to_string().ends_with(
            "JSON-RPC error -32602: Invalid params: root; data: already uploaded and finalized"
        ),
        "{err}"
    );
}

#[tokio::test]
async fn a_segment_being_uploaded_is_a_duplicate_too_but_other_errors_are_not() {
    let (mut server, client) = node().await;
    let (_mock, _) = answer(
        &mut server,
        "zgs_uploadSegments",
        json!({ "error": {
            "code": -32603,
            "message": "Internal error",
            "data": "segment has already been uploaded or is being uploaded"
        }}),
    )
    .await;
    let (_other, _) = answer(
        &mut server,
        "zgs_getFileInfoByTxSeq",
        json!({ "error": { "code": -32603, "message": "Internal error", "data": "disk full" } }),
    )
    .await;

    assert!(
        client
            .upload_segments(&[])
            .await
            .unwrap_err()
            .is_duplicate_upload()
    );
    assert!(
        !client
            .get_file_info_by_tx_seq(1)
            .await
            .unwrap_err()
            .is_duplicate_upload()
    );
}

#[tokio::test]
async fn an_oversized_response_is_refused_without_reading_it_all() {
    let (mut server, client) = node().await;
    let _mock = server
        .mock("POST", "/")
        .with_body(vec![b' '; 9 * 1024 * 1024])
        .create_async()
        .await;

    let err = client.get_file_info_by_tx_seq(1).await.unwrap_err();

    assert!(
        matches!(
            err,
            Error::ResponseTooLarge {
                method: "zgs_getFileInfoByTxSeq",
                ..
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn an_http_error_without_a_json_rpc_body_reports_its_status() {
    let (mut server, client) = node().await;
    let _mock = server
        .mock("POST", "/")
        .with_status(502)
        .with_body("<html>Bad Gateway</html>")
        .create_async()
        .await;

    let err = client.get_file_info_by_tx_seq(1).await.unwrap_err();

    assert!(
        matches!(
            err,
            Error::HttpStatus {
                method: "zgs_getFileInfoByTxSeq",
                status: 502,
                ..
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_json_body_without_a_json_rpc_error_on_an_http_error_is_still_an_http_error() {
    let (mut server, client) = node().await;
    let _mock = server
        .mock("POST", "/")
        .with_status(429)
        .with_body(r#"{"message":"rate limited"}"#)
        .create_async()
        .await;

    let err = client.get_file_info_by_tx_seq(1).await.unwrap_err();

    assert!(
        matches!(err, Error::HttpStatus { status: 429, .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_json_rpc_error_on_an_http_error_is_a_json_rpc_error() {
    let (mut server, client) = node().await;
    let _mock = server
        .mock("POST", "/")
        .with_status(500)
        .with_body(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"busy"}}"#)
        .create_async()
        .await;

    let err = client.get_file_info_by_tx_seq(1).await.unwrap_err();

    assert!(
        matches!(&err, Error::Rpc { code: -32000, message, data: None, .. } if message == "busy"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_response_of_the_wrong_shape_is_a_decode_error_with_its_cause() {
    let (mut server, client) = node().await;
    let (_mock, _) = answer(
        &mut server,
        "zgs_getFileInfoByTxSeq",
        json!({ "result": { "tx": "not a transaction" } }),
    )
    .await;

    let err = client.get_file_info_by_tx_seq(1).await.unwrap_err();

    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert!(std::error::Error::source(&err).is_some());
}

#[tokio::test]
async fn an_unreachable_node_is_an_http_error_with_its_cause() {
    // Bind a port, then free it, so nothing listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client =
        StorageNodeClient::new(&format!("http://127.0.0.1:{port}"), ShardConfig::default())
            .unwrap();

    let err = client.get_file_info_by_tx_seq(1).await.unwrap_err();

    assert!(matches!(err, Error::Http { .. }), "{err:?}");
    assert!(std::error::Error::source(&err).is_some());
}

#[test]
fn a_client_needs_an_http_url_and_a_valid_shard_config() {
    for url in ["not a url", "ftp://node.example"] {
        assert!(
            matches!(
                StorageNodeClient::new(url, ShardConfig::default()),
                Err(Error::InvalidUrl { .. })
            ),
            "{url}"
        );
    }
    for (shard_id, num_shard) in [(0, 0), (0, 3), (4, 4)] {
        assert!(matches!(
            StorageNodeClient::new(
                "http://node.example",
                ShardConfig {
                    shard_id,
                    num_shard
                }
            ),
            Err(Error::InvalidShardConfig { .. })
        ));
    }
}
