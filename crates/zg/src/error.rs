use crate::shard::ShardConfig;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("0G cannot store empty data")]
    EmptyData,

    #[error("segment {index} is past the end of a {segments}-segment file")]
    SegmentOutOfRange { index: usize, segments: usize },

    #[error("segment {index} is invalid: {reason}")]
    InvalidSegment { index: usize, reason: &'static str },

    #[error("{url:?} is not an http(s) URL")]
    InvalidUrl {
        url: String,
        #[source]
        source: Option<url::ParseError>,
    },

    #[error("the {method} response from {url} is over {limit} bytes")]
    ResponseTooLarge {
        method: &'static str,
        url: String,
        limit: usize,
    },

    #[error("storage node {url} has an invalid shard config {}/{}", .config.shard_id, .config.num_shard)]
    InvalidShardConfig { url: String, config: ShardConfig },

    #[error("building the HTTP client")]
    HttpClient(#[source] reqwest::Error),

    #[error("calling {method} on {url}")]
    Http {
        method: &'static str,
        url: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("calling {method} on {url}: HTTP status {status}")]
    HttpStatus {
        method: &'static str,
        url: String,
        status: u16,
    },

    #[error("{method} on {url} failed with JSON-RPC error {code}: {message}{}", data_suffix(.data.as_ref()))]
    Rpc {
        method: &'static str,
        url: String,
        code: i64,
        message: String,
        data: Option<serde_json::Value>,
    },

    #[error("decoding the {method} response from {url}")]
    Decode {
        method: &'static str,
        url: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("the indexer lists {available} usable storage nodes, {required} are needed")]
    NotEnoughNodes { available: usize, required: usize },

    #[error("no set of storage nodes covers every shard {expected_replica} times")]
    ShardsNotCovered { expected_replica: usize },
}

const DUPLICATE_UPLOAD: [&str; 2] = [
    "already uploaded and finalized",
    "segment has already been uploaded or is being uploaded",
];

impl Error {
    /// A storage node refusing a segment it already has. Uploaders treat it as success
    #[must_use]
    pub fn is_duplicate_upload(&self) -> bool {
        let Self::Rpc { message, data, .. } = self else {
            return false;
        };
        let data: std::borrow::Cow<'_, str> = match data {
            Some(serde_json::Value::String(s)) => s.into(),
            Some(other) => other.to_string().into(),
            None => "".into(),
        };
        DUPLICATE_UPLOAD
            .iter()
            .any(|known| message.contains(known) || data.contains(known))
    }
}

fn data_suffix(data: Option<&serde_json::Value>) -> String {
    match data {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(s)) => format!("; data: {s}"),
        Some(other) => format!("; data: {other}"),
    }
}
