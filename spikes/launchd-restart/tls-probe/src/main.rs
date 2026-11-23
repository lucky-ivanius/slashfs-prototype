//! Runs one HTTPS request with each of three certificate checks and prints one line per check:
//!
//! - `reqwest`: reqwest 0.13 with its `rustls` feature, built the way the Client builds it. It
//!   verifies with rustls-platform-verifier.
//! - `platform`: rustls-platform-verifier driven by hand. On macOS it calls
//!   `SecTrustEvaluateWithError`, which asks the per-user trustd over XPC.
//! - `bundled`: rustls with the Mozilla roots compiled in (webpki-root-certs). Needs no daemon.
//!
//! Each run is a new process, so no TLS session or connection is reused between runs.
//!
//! Usage: tls-probe [host]   (default www.apple.com)

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_platform_verifier::ConfigVerifierExt;

const TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    let host = std::env::args().nth(1).unwrap_or_else(|| "www.apple.com".to_owned());
    // reqwest brings aws-lc-rs and this probe ring, so rustls can't pick a default by itself.
    // `with_platform_verifier` needs one; reqwest names its own.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    // Err means a default is already installed, which is just as good.
    let _ = rustls::crypto::ring::default_provider().install_default();

    report("reqwest", || get_with_reqwest(&host));
    report("platform", || {
        let config = ClientConfig::with_platform_verifier().map_err(|e| e.to_string())?;
        head(&host, config)
    });
    report("bundled", || {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());
        let config = ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        head(&host, config)
    });
}

fn report(name: &str, request: impl FnOnce() -> Result<String, String>) {
    let started = Instant::now();
    let outcome = request();
    let ms = started.elapsed().as_millis();
    match outcome {
        Ok(status) => println!("{name} ok {status} {ms}ms"),
        Err(error) => println!("{name} error {error} {ms}ms"),
    }
}

fn get_with_reqwest(host: &str) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| chain(&e))?;
    let response = client
        .get(format!("https://{host}/"))
        .send()
        .map_err(|e| chain(&e))?;
    Ok(response.status().to_string())
}

/// The error and its sources on one line, since reqwest puts the TLS cause a few levels down.
fn chain(error: &dyn std::error::Error) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line.push_str(": ");
        line.push_str(&cause.to_string());
        source = cause.source();
    }
    line
}

fn head(host: &str, config: ClientConfig) -> Result<String, String> {
    let name = ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    let connection = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    let tcp = TcpStream::connect((host, 443)).map_err(|e| format!("connect: {e}"))?;
    tcp.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
    let mut tls = StreamOwned::new(connection, tcp);
    let request = format!("HEAD / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    tls.write_all(request.as_bytes()).map_err(|e| format!("tls: {e}"))?;
    let mut first = [0u8; 64];
    let read = tls.read(&mut first).map_err(|e| format!("tls: {e}"))?;
    let line = String::from_utf8_lossy(&first[..read]);
    Ok(line.lines().next().unwrap_or_default().to_owned())
}
