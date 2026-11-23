//! A minimal JSON-RPC 2.0 client over HTTP, the transport for storage nodes and the
//! indexer.
//!
//! Requests have the shape the 0G SDK's `jsonrpsee` 0.14 HTTP client sends:
//! `{"jsonrpc":"2.0","id":N,"method":"…","params":[…]}`, with `params` left out for a
//! method that takes none. Unlike the SDK it does not retry; callers own their timeouts
//! and retries.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, Result};

/// How long one call may take with the default HTTP client: the 0G SDK's default RPC
/// timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest JSON-RPC response read. The largest answer 0G sends is a downloaded
/// segment: 256 KiB as base64, about 350 KB. An indexer's node list is far smaller.
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

/// Request ids. Each call is its own HTTP request, so they only need to differ.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// An HTTP client with [`DEFAULT_TIMEOUT`] per request, for clients built without one. It
/// trusts only the TLS roots built into the binary (ADR-0013).
pub(crate) fn default_http_client() -> Result<reqwest::Client> {
    slashfs_http::client_builder()
        .timeout(DEFAULT_TIMEOUT)
        .build()
        .map_err(Error::HttpClient)
}

/// One JSON-RPC server.
#[derive(Debug, Clone)]
pub(crate) struct RpcClient {
    http: reqwest::Client,
    /// The URL as given, which names the server in errors and in [`url`](Self::url).
    url: String,
    endpoint: reqwest::Url,
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<ErrorObject>,
}

#[derive(Deserialize)]
struct ErrorObject {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<Value>,
}

impl RpcClient {
    /// A client for the server at `url`, which must be an `http` or `https` URL.
    pub(crate) fn new(http: reqwest::Client, url: &str) -> Result<Self> {
        let endpoint = reqwest::Url::parse(url).map_err(|e| Error::InvalidUrl {
            url: url.to_string(),
            source: Some(e),
        })?;
        if !matches!(endpoint.scheme(), "http" | "https") {
            return Err(Error::InvalidUrl {
                url: url.to_string(),
                source: None,
            });
        }
        Ok(Self {
            http,
            url: url.to_string(),
            endpoint,
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Calls `method` with `params` (a JSON array, or `None` for no params) and decodes
    /// its result. A missing result decodes as `null`.
    pub(crate) async fn call<R: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Option<Value>,
    ) -> Result<R> {
        let mut request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": NEXT_ID.fetch_add(1, Ordering::Relaxed),
            "method": method,
        });
        if let Some(params) = params {
            request["params"] = params;
        }
        let http_error = |source| Error::Http {
            method,
            url: self.url.clone(),
            source,
        };
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .json(&request)
            .send()
            .await
            .map_err(http_error)?;
        let status = response.status();
        // The server is untrusted, so read at most `MAX_RESPONSE` bytes of its answer.
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return Err(Error::ResponseTooLarge {
                    method,
                    url: self.url.clone(),
                    limit: MAX_RESPONSE,
                });
            }
            body.extend_from_slice(&chunk);
        }

        let decode_error = |source| Error::Decode {
            method,
            url: self.url.clone(),
            source,
        };
        // A JSON-RPC error explains itself, whatever the HTTP status. Any other answer with
        // an error status came from something in front of the server, such as a proxy.
        let response = serde_json::from_slice::<Response>(&body);
        if let Ok(Response {
            error: Some(error), ..
        }) = response
        {
            return Err(Error::Rpc {
                method,
                url: self.url.clone(),
                code: error.code,
                message: error.message,
                data: error.data,
            });
        }
        if !status.is_success() {
            return Err(Error::HttpStatus {
                method,
                url: self.url.clone(),
                status: status.as_u16(),
            });
        }
        let result = response.map_err(decode_error)?.result;
        serde_json::from_value(result.unwrap_or(Value::Null)).map_err(decode_error)
    }
}
