use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, Result};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_RESPONSE: usize = 8 * 1024 * 1024;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) fn default_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(DEFAULT_TIMEOUT)
        .build()
        .map_err(Error::HttpClient)
}

#[derive(Debug, Clone)]
pub(crate) struct RpcClient {
    http: reqwest::Client,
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

    /// Calls `method` once, with no retry, and decodes its result. A missing result decodes
    /// as `null`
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
