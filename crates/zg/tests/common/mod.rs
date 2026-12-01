#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use mockito::{Matcher, Mock, ServerGuard};
use serde_json::{Value, json};

pub type Calls = Arc<Mutex<Vec<Value>>>;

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

pub fn only_call(calls: &Calls) -> Value {
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let mut call = calls[0].clone();
    assert!(call["id"].is_u64(), "{call}");
    call.as_object_mut().unwrap().remove("id");
    call
}

pub fn sample(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 + i / 4096 + 7) as u8).collect()
}

pub fn hash(b: u8) -> [u8; 32] {
    [b; 32]
}

pub fn hash_hex(b: u8) -> String {
    format!("0x{}", hex::encode(hash(b)))
}
