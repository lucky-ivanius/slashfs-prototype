//! The crate's error type (err-thiserror-lib).

use crate::shard::ShardConfig;

/// A result from `slashfs-zg`.
pub type Result<T> = std::result::Result<T, Error>;

/// Something `slashfs-zg` could not do.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// 0G stores no empty files, so an empty buffer has no Merkle tree.
    #[error("0G cannot store empty data")]
    EmptyData,

    /// A proof or an upload was asked for a segment the file doesn't have.
    #[error("segment {index} is past the end of a {segments}-segment file")]
    SegmentOutOfRange {
        /// The segment asked for.
        index: usize,
        /// How many segments there are to pick from: padding included for a proof, only
        /// the segments that hold data for an upload.
        segments: usize,
    },

    /// A segment that storage nodes would turn down: its data has the wrong length, or
    /// its proof does not lead from its data to the file's root.
    #[error("segment {index} is invalid: {reason}")]
    InvalidSegment {
        /// The segment.
        index: usize,
        /// What does not match.
        reason: &'static str,
    },

    /// A storage-node or indexer URL is not an `http` or `https` URL.
    #[error("{url:?} is not an http(s) URL")]
    InvalidUrl {
        /// The URL as given.
        url: String,
        /// Why it does not parse, if it doesn't.
        #[source]
        source: Option<url::ParseError>,
    },

    /// A JSON-RPC response is larger than any answer 0G sends.
    #[error("the {method} response from {url} is over {limit} bytes")]
    ResponseTooLarge {
        /// The JSON-RPC method.
        method: &'static str,
        /// The server's URL.
        url: String,
        /// The largest response read, in bytes.
        limit: usize,
    },

    /// A shard config that 0G does not allow: `num_shard` must be a power of two and
    /// `shard_id` below it.
    #[error("storage node {url} has an invalid shard config {}/{}", .config.shard_id, .config.num_shard)]
    InvalidShardConfig {
        /// The storage node.
        url: String,
        /// Its shard config.
        config: ShardConfig,
    },

    /// The default HTTP client could not be built.
    #[error("building the HTTP client")]
    HttpClient(#[source] reqwest::Error),

    /// A JSON-RPC call did not get a response: the connection failed or timed out.
    #[error("calling {method} on {url}")]
    Http {
        /// The JSON-RPC method.
        method: &'static str,
        /// The server's URL.
        url: String,
        /// What went wrong.
        #[source]
        source: reqwest::Error,
    },

    /// A JSON-RPC call got an HTTP error status and no JSON-RPC response.
    #[error("calling {method} on {url}: HTTP status {status}")]
    HttpStatus {
        /// The JSON-RPC method.
        method: &'static str,
        /// The server's URL.
        url: String,
        /// The HTTP status code.
        status: u16,
    },

    /// The server answered a JSON-RPC call with a JSON-RPC error.
    #[error("{method} on {url} failed with JSON-RPC error {code}: {message}{}", data_suffix(.data.as_ref()))]
    Rpc {
        /// The JSON-RPC method.
        method: &'static str,
        /// The server's URL.
        url: String,
        /// The JSON-RPC error code.
        code: i64,
        /// The error's message.
        message: String,
        /// The error's `data`, if it has one. Storage nodes put the detail here, such as
        /// `"already uploaded and finalized"` under the message `"Invalid params: root"`.
        data: Option<serde_json::Value>,
    },

    /// A JSON-RPC response does not have the shape 0G uses.
    #[error("decoding the {method} response from {url}")]
    Decode {
        /// The JSON-RPC method.
        method: &'static str,
        /// The server's URL.
        url: String,
        /// What does not decode.
        #[source]
        source: serde_json::Error,
    },

    /// The indexer lists fewer usable storage nodes than the replicas asked for.
    #[error("the indexer lists {available} usable storage nodes, {required} are needed")]
    NotEnoughNodes {
        /// Usable trusted nodes: not discarded, reachable, with a valid shard config.
        available: usize,
        /// The replicas asked for.
        required: usize,
    },

    /// No set of the indexer's storage nodes holds every shard `expected_replica` times.
    #[error("no set of storage nodes covers every shard {expected_replica} times")]
    ShardsNotCovered {
        /// The replicas asked for.
        expected_replica: usize,
    },
}

/// What storage nodes answer when a segment upload repeats one they already have. The
/// first is the node's message for a finalized file, the second the one for a segment it
/// holds or is writing (0G Rust SDK, `transfer/uploader.rs`, `is_duplicate_error`).
const DUPLICATE_UPLOAD: [&str; 2] = [
    "already uploaded and finalized",
    "segment has already been uploaded or is being uploaded",
];

impl Error {
    /// Whether this is a storage node turning down a segment upload because it already
    /// has the segment. Uploaders treat that as success, as the 0G SDK does.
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

/// `"; data: …"` for a JSON-RPC error's `data`, or nothing.
fn data_suffix(data: Option<&serde_json::Value>) -> String {
    match data {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(s)) => format!("; data: {s}"),
        Some(other) => format!("; data: {other}"),
    }
}
