//! Fake 0G JSON-RPC servers for the client tests. No test touches the network.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use mockito::{Matcher, Mock, ServerGuard};
use serde_json::{Value, json};

/// The requests a fake server got, as JSON.
pub type Calls = Arc<Mutex<Vec<Value>>>;

/// Makes `server` answer every `method` call with `reply` (a JSON-RPC response object
/// without `jsonrpc` and `id`, such as `{"result": …}` or `{"error": …}`), echoing the
/// call's id, and records each call's body.
pub async fn answer(server: &mut ServerGuard, method: &str, reply: Value) -> (Mock, Calls) {
    let calls: Calls = Arc::default();
    let sink = Arc::clone(&calls);
    let mock = server
        .mock("POST", "/")
        .match_header("content-type", "application/json")
        .match_body(Matcher::PartialJson(json!({ "method": method })))
        .with_header("content-type", "application/json")
        .with_body_from_request(move |request| {
            let call: Value = serde_json::from_slice(request.body().unwrap()).unwrap();
            let mut response = reply.clone();
            response["jsonrpc"] = json!("2.0");
            response["id"] = call["id"].clone();
            sink.lock().unwrap().push(call);
            response.to_string().into_bytes()
        })
        .create_async()
        .await;
    (mock, calls)
}

/// The only call in `calls`, with its `id` checked to be a number and then removed, so
/// a test can compare the rest exactly.
pub fn only_call(calls: &Calls) -> Value {
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let mut call = calls[0].clone();
    assert!(call["id"].is_u64(), "{call}");
    call.as_object_mut().unwrap().remove("id");
    call
}

/// `n` bytes that differ from sector to sector and segment to segment.
pub fn sample(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 + i / 4096 + 7) as u8).collect()
}

/// A 32-byte hash with every byte `b`.
pub fn hash(b: u8) -> [u8; 32] {
    [b; 32]
}

/// `hash(b)` as the wire's hex.
pub fn hash_hex(b: u8) -> String {
    format!("0x{}", hex::encode(hash(b)))
}
