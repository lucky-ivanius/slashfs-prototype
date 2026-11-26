//! Live Sync: the WebSocket on which a Drive's Durable Object pushes each Head move to a
//! mount (SPEC §5.6).
//!
//! The socket is `GET /v1/drives/<Drive ID>/live`, with the sign-in token as a bearer token.
//! The Durable Object first says what the Head is now, then sends every move, in the order
//! the Head moved:
//!
//! ```json
//! { "type": "current", "head": { "txSeq": 41, "offset": 0, "length": 120 } }
//! { "type": "head", "head": { "txSeq": 42, "offset": 0, "length": 120 } }
//! ```
//!
//! It also says the Drive's Drive Key Generation, after the Head when the socket opens and
//! again whenever it changes or the Drive comes to need a new one (ADR-0017):
//!
//! ```json
//! { "type": "generation", "generation": 2, "needsGeneration": false }
//! ```
//!
//! When the caller is removed from the Drive's Workspace, a Member or an Agent, it hears
//! `{ "type": "removed" }`, or only the close code [`REMOVED_CLOSE_CODE`], and nothing more
//! (ADR-0017): both are [`Heard::Removed`].
//!
//! `{ "type": "ask" }` asks what the Head is now, and the answer comes in that same order.
//! [`LiveSync`] turns these into [`Heard`]s for a [`DriveView`](crate::view::DriveView).
//!
//! The client pings after [`PING_EVERY`] without a word, and counts the connection as lost
//! if nothing answers within [`PING_PATIENCE`]. Cloudflare answers pings without waking the
//! Durable Object.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use super::{CoordinatorClient, CoordinatorError, DRIVE_TIMEOUT, HeadBody, hex_bytes, refusal};
use crate::engine::Head;
use crate::view::Heard;

/// How long the connection may go without a word before the client pings.
const PING_EVERY: Duration = Duration::from_secs(20);

/// How long a ping may go unanswered before the connection counts as lost.
const PING_PATIENCE: Duration = Duration::from_secs(10);

/// The close code the Durable Object closes a removed caller's socket with.
pub const REMOVED_CLOSE_CODE: u16 = 4001;

/// One Live Sync connection to a Drive's Durable Object. See the module docs.
pub struct LiveSync {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// When anything last came in.
    last_heard: Instant,
    /// When the unanswered ping went out, if one did.
    pinged: Option<Instant>,
}

impl std::fmt::Debug for LiveSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSync").finish_non_exhaustive()
    }
}

impl CoordinatorClient {
    /// Opens Live Sync for Drive `drive_id`. The first thing it hears is
    /// [`Heard::Current`].
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::NotSignedIn`] or [`CoordinatorError::DriveNotFound`] if
    /// the Coordinator refuses, or [`CoordinatorError::LiveSync`] if it can't be reached.
    pub async fn live_sync(&self, drive_id: &[u8; 32]) -> Result<LiveSync, CoordinatorError> {
        let url = live_url(&self.base_url, drive_id)?;
        let mut request = url.as_str().into_client_request().map_err(lost)?;
        let bearer = HeaderValue::from_str(&format!("Bearer {}", self.access_token().await?))
            .map_err(|_| CoordinatorError::NotSignedIn("the sign-in token is malformed".into()))?;
        request.headers_mut().insert("authorization", bearer);
        let connector = if url.starts_with("wss:") {
            Some(Connector::Rustls(tls_config()?))
        } else {
            None
        };
        let connecting =
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, connector);
        let (socket, _) = tokio::time::timeout(DRIVE_TIMEOUT, connecting)
            .await
            .map_err(|_| CoordinatorError::LiveSync(format!("{url} did not answer in time")))?
            .map_err(|error| match error {
                tungstenite::Error::Http(response) => {
                    let body = response.body().as_deref().unwrap_or_default();
                    refusal(response.status(), &String::from_utf8_lossy(body))
                }
                other => lost(other),
            })?;
        Ok(LiveSync {
            socket,
            last_heard: Instant::now(),
            pinged: None,
        })
    }
}

impl LiveSync {
    /// What the Durable Object says next, waiting up to `wait`. `Ok(None)` if it said
    /// nothing in that time. Keeps the connection alive meanwhile.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::LiveSync`] once the connection is lost or closed, and
    /// [`CoordinatorError::BadResponse`] for a message this client can't read.
    pub async fn next(&mut self, wait: Duration) -> Result<Option<Heard>, CoordinatorError> {
        let until = Instant::now() + wait;
        loop {
            let check = match self.pinged {
                Some(at) if at.elapsed() >= PING_PATIENCE => {
                    return Err(CoordinatorError::LiveSync(
                        "the Coordinator stopped answering".into(),
                    ));
                }
                Some(at) => at + PING_PATIENCE,
                None if self.last_heard.elapsed() >= PING_EVERY => {
                    self.socket
                        .send(Message::Ping(Vec::new().into()))
                        .await
                        .map_err(lost)?;
                    let now = Instant::now();
                    self.pinged = Some(now);
                    now + PING_PATIENCE
                }
                None => self.last_heard + PING_EVERY,
            };
            let Ok(message) = tokio::time::timeout_at(until.min(check), self.socket.next()).await
            else {
                if Instant::now() >= until {
                    return Ok(None);
                }
                continue;
            };
            let message = message
                .ok_or_else(|| CoordinatorError::LiveSync("the Coordinator closed it".into()))?
                .map_err(lost)?;
            self.last_heard = Instant::now();
            self.pinged = None;
            match message {
                Message::Text(text) => {
                    if let Some(heard) = parse(&text)? {
                        return Ok(Some(heard));
                    }
                }
                Message::Close(Some(frame)) if u16::from(frame.code) == REMOVED_CLOSE_CODE => {
                    return Ok(Some(Heard::Removed));
                }
                Message::Close(_) => {
                    return Err(CoordinatorError::LiveSync(
                        "the Coordinator closed it".into(),
                    ));
                }
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }

    /// Asks what the Head is now. The answer comes from [`next`](Self::next) as
    /// [`Heard::Current`], after everything the Durable Object said before it.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::LiveSync`] if the connection is lost.
    pub async fn ask_current(&mut self) -> Result<(), CoordinatorError> {
        self.socket
            .send(Message::text(r#"{"type":"ask"}"#))
            .await
            .map_err(lost)
    }
}

/// `ws` or `wss` for the Coordinator at `base_url`.
fn live_url(base_url: &str, drive_id: &[u8; 32]) -> Result<String, CoordinatorError> {
    let path = format!("/v1/drives/{}/live", hex_bytes(drive_id));
    if let Some(rest) = base_url.strip_prefix("https://") {
        Ok(format!("wss://{rest}{path}"))
    } else if let Some(rest) = base_url.strip_prefix("http://") {
        Ok(format!("ws://{rest}{path}"))
    } else {
        Err(CoordinatorError::LiveSync(format!(
            "{base_url} is not an http or https URL"
        )))
    }
}

/// TLS as the rest of the client has it: rustls with aws-lc-rs, checking certificates the
/// way the platform does.
fn tls_config() -> Result<Arc<rustls::ClientConfig>, CoordinatorError> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(BuilderVerifierExt::with_platform_verifier)
        .map_err(|e| CoordinatorError::LiveSync(format!("setting up TLS: {e}")))?
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn lost(error: tungstenite::Error) -> CoordinatorError {
    CoordinatorError::LiveSync(error.to_string())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum LiveBody {
    Head {
        head: HeadBody,
    },
    Current {
        head: Option<HeadBody>,
    },
    #[serde(rename_all = "camelCase")]
    Generation {
        generation: u32,
        needs_generation: bool,
    },
    Removed,
    /// A message a later Coordinator sends that this client doesn't know.
    #[serde(other)]
    Other,
}

/// What a Live Sync message says, or `None` for a message this client doesn't know.
fn parse(text: &str) -> Result<Option<Heard>, CoordinatorError> {
    let body: LiveBody = serde_json::from_str(text)
        .map_err(|e| CoordinatorError::BadResponse(format!("a Live Sync message: {e}")))?;
    Ok(match body {
        LiveBody::Head { head } => Some(Heard::Moved(Head::from(head))),
        LiveBody::Current { head } => Some(Heard::Current(head.map(Head::from))),
        LiveBody::Generation {
            generation,
            needs_generation,
        } => Some(Heard::Generation {
            generation,
            needed: needs_generation,
        }),
        LiveBody::Removed => Some(Heard::Removed),
        LiveBody::Other => None,
    })
}

#[cfg(test)]
#[allow(
    clippy::result_large_err,
    reason = "tungstenite's handshake callbacks return its own response type"
)]
mod tests {
    use super::*;
    use crate::manifest::Location;
    use crate::storage::TxSeq;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

    const TOKEN: &str = "test-access-token";

    fn head(tx_seq: u64) -> Head {
        Head {
            root: Location {
                tx_seq: TxSeq(tx_seq),
                offset: 0,
                length: 120,
            },
        }
    }

    /// A Coordinator on a local port that accepts one Live Sync socket and hands it to
    /// `serve`, once the request had the right path and token.
    async fn coordinator<F, Fut>(serve: F) -> String
    where
        F: FnOnce(WebSocketStream<TcpStream>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let check = |request: &Request, response: Response| {
                assert_eq!(
                    request.uri().path(),
                    format!("/v1/drives/0x{}/live", "ab".repeat(32))
                );
                assert_eq!(
                    request.headers().get("authorization").unwrap(),
                    &format!("Bearer {TOKEN}")
                );
                Ok(response)
            };
            let socket = tokio_tungstenite::accept_hdr_async(stream, check)
                .await
                .unwrap();
            serve(socket).await;
        });
        url
    }

    fn text(json: &str) -> Message {
        Message::text(json)
    }

    #[tokio::test]
    async fn hears_the_head_now_then_each_move_and_asks_again_when_told() {
        let url = coordinator(|mut socket| async move {
            socket
                .send(text(r#"{"type":"current","head":null}"#))
                .await
                .unwrap();
            socket
                .send(text(
                    r#"{"type":"head","head":{"txSeq":42,"offset":0,"length":120}}"#,
                ))
                .await
                .unwrap();
            let asked = socket.next().await.unwrap().unwrap();
            assert_eq!(asked, text(r#"{"type":"ask"}"#));
            socket
                .send(text(
                    r#"{"type":"current","head":{"txSeq":42,"offset":0,"length":120}}"#,
                ))
                .await
                .unwrap();
            // Wait for the client to hang up.
            while socket.next().await.is_some() {}
        })
        .await;
        let client = CoordinatorClient::new(&url, TOKEN.to_string());

        let mut live = client.live_sync(&[0xab; 32]).await.unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(live.next(wait).await.unwrap(), Some(Heard::Current(None)));
        assert_eq!(live.next(wait).await.unwrap(), Some(Heard::Moved(head(42))));
        live.ask_current().await.unwrap();
        assert_eq!(
            live.next(wait).await.unwrap(),
            Some(Heard::Current(Some(head(42))))
        );
    }

    #[tokio::test]
    async fn hears_the_drive_key_generation_and_whether_it_needs_a_new_one() {
        let url = coordinator(|mut socket| async move {
            socket
                .send(text(
                    r#"{"type":"generation","generation":2,"needsGeneration":true}"#,
                ))
                .await
                .unwrap();
            while socket.next().await.is_some() {}
        })
        .await;
        let client = CoordinatorClient::new(&url, TOKEN.to_string());

        let mut live = client.live_sync(&[0xab; 32]).await.unwrap();

        assert_eq!(
            live.next(Duration::from_secs(5)).await.unwrap(),
            Some(Heard::Generation {
                generation: 2,
                needed: true
            })
        );
    }

    #[tokio::test]
    async fn hears_that_the_caller_was_removed_from_the_message_or_the_close_code() {
        let url = coordinator(|mut socket| async move {
            socket.send(text(r#"{"type":"removed"}"#)).await.unwrap();
            socket
                .close(Some(tungstenite::protocol::CloseFrame {
                    code: REMOVED_CLOSE_CODE.into(),
                    reason: "removed from the Workspace".into(),
                }))
                .await
                .unwrap();
            while socket.next().await.is_some() {}
        })
        .await;
        let client = CoordinatorClient::new(&url, TOKEN.to_string());

        let mut live = client.live_sync(&[0xab; 32]).await.unwrap();
        let wait = Duration::from_secs(5);

        assert_eq!(live.next(wait).await.unwrap(), Some(Heard::Removed));
        assert_eq!(live.next(wait).await.unwrap(), Some(Heard::Removed));
    }

    #[tokio::test]
    async fn says_nothing_when_nothing_came_in_time_and_skips_messages_it_does_not_know() {
        let url = coordinator(|mut socket| async move {
            socket.send(text(r#"{"type":"renamed"}"#)).await.unwrap();
            while socket.next().await.is_some() {}
        })
        .await;
        let client = CoordinatorClient::new(&url, TOKEN.to_string());

        let mut live = client.live_sync(&[0xab; 32]).await.unwrap();

        assert_eq!(live.next(Duration::from_millis(100)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_connection_the_coordinator_closes_is_lost() {
        let url = coordinator(|mut socket| async move {
            socket.close(None).await.unwrap();
        })
        .await;
        let client = CoordinatorClient::new(&url, TOKEN.to_string());

        let mut live = client.live_sync(&[0xab; 32]).await.unwrap();
        let err = live.next(Duration::from_secs(5)).await.unwrap_err();

        assert!(matches!(err, CoordinatorError::LiveSync(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_refused_upgrade_is_the_coordinators_refusal() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let refuse = |_: &Request, _: Response| {
                let body = r#"{"error":"drive_not_found","message":"your account has no Drive"}"#;
                let mut response = ErrorResponse::new(Some(body.to_string()));
                *response.status_mut() = tungstenite::http::StatusCode::NOT_FOUND;
                Err(response)
            };
            let _ = tokio_tungstenite::accept_hdr_async(stream, refuse).await;
        });
        let client = CoordinatorClient::new(&url, TOKEN.to_string());

        let err = client.live_sync(&[0xab; 32]).await.unwrap_err();

        assert!(matches!(err, CoordinatorError::DriveNotFound(_)), "{err:?}");
    }

    #[test]
    fn an_https_coordinator_is_reached_over_wss() {
        assert_eq!(
            live_url("https://coordinator.example", &[0; 32]).unwrap(),
            format!(
                "wss://coordinator.example/v1/drives/0x{}/live",
                "00".repeat(32)
            )
        );
        assert!(
            tls_config().is_ok(),
            "the platform's certificate checks set up"
        );
    }
}
