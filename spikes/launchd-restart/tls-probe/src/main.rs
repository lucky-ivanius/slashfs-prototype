//! Runs one HTTPS request with each of three TLS stacks and prints one line per stack:
//!
//! - `reqwest`: reqwest 0.13 with its `rustls` feature, exactly as the Client builds it. It
//!   verifies with rustls-platform-verifier, which on macOS calls `SecTrustEvaluateWithError`
//!   and so asks the per-user trustd over XPC.
//! - `platform`: rustls with rustls-platform-verifier, without reqwest (the #54 probe).
//! - `bundled`: rustls with the Mozilla roots compiled in (webpki-root-certs). Needs no daemon.
//!
//! Usage: tls-probe [host]   (default www.apple.com)

use std::error::Error;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::crypto::CryptoProvider;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_platform_verifier::BuilderVerifierExt;

const TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    let host = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "www.apple.com".to_owned());

    report("reqwest", || via_reqwest(&host));

    // reqwest brings aws-lc-rs and this probe ring, so rustls has no default provider: name it.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    report("platform", || {
        let config = builder(&provider)?
            .with_platform_verifier()
            .map_err(|e| e.to_string())?
            .with_no_client_auth();
        get(&host, config)
    });
    report("bundled", || {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());
        let config = builder(&provider)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        get(&host, config)
    });
}

fn report(name: &str, probe: impl FnOnce() -> Result<String, String>) {
    let started = Instant::now();
    let outcome = probe();
    let ms = started.elapsed().as_millis();
    match outcome {
        Ok(status) => println!("{name} ok {status} {ms}ms"),
        Err(error) => println!("{name} error {error} {ms}ms"),
    }
}

fn builder(
    provider: &Arc<CryptoProvider>,
) -> Result<rustls::ConfigBuilder<ClientConfig, rustls::WantsVerifier>, String> {
    ClientConfig::builder_with_provider(Arc::clone(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())
}

fn via_reqwest(host: &str) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| chain(&e))?;
    let response = client
        .head(format!("https://{host}/"))
        .send()
        .map_err(|e| chain(&e))?;
    Ok(response.status().to_string())
}

/// The error with all its sources on one line, since reqwest's own message hides the TLS cause.
fn chain(error: &dyn Error) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line.push_str(": ");
        line.push_str(&cause.to_string());
        source = cause.source();
    }
    line
}

fn get(host: &str, config: ClientConfig) -> Result<String, String> {
    let name = ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    let connection = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    let tcp = TcpStream::connect((host, 443)).map_err(|e| format!("connect: {e}"))?;
    tcp.set_read_timeout(Some(TIMEOUT))
        .map_err(|e| e.to_string())?;
    let mut tls = StreamOwned::new(connection, tcp);
    let request = format!("HEAD / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    tls.write_all(request.as_bytes())
        .map_err(|e| format!("tls: {e}"))?;
    let mut head = [0u8; 64];
    let read = tls.read(&mut head).map_err(|e| format!("tls: {e}"))?;
    let line = String::from_utf8_lossy(&head[..read]);
    Ok(line.lines().next().unwrap_or_default().to_owned())
}
