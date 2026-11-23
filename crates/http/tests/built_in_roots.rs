//! The clients trust the roots built into the binary and nothing else (ADR-0013).

use std::error::Error;
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{AlertDescription, CertificateError, ServerConfig, ServerConnection};

/// A TLS server on 127.0.0.1 for one handshake. Its certificate is signed by a root the
/// test makes, so the root is in no built-in list. The thread returns how the handshake
/// ended on the server's side.
fn server_with_own_root() -> (String, JoinHandle<Option<rustls::Error>>) {
    let root_key = KeyPair::generate().unwrap();
    let mut root_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    root_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root = root_params.self_signed(&root_key).unwrap();
    let issuer = Issuer::new(root_params, root_key);

    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();

    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone(), root.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
            )
            .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", listener.local_addr().unwrap());
    let handshake = thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut tls = ServerConnection::new(Arc::new(config)).unwrap();
        while tls.is_handshaking() {
            match tls.complete_io(&mut tcp) {
                Ok(_) => {}
                Err(e) => return e.into_inner()?.downcast::<rustls::Error>().ok().map(|e| *e),
            }
        }
        None
    });
    (url, handshake)
}

/// The certificate error somewhere in `err`'s chain. rustls errors travel inside
/// `io::Error`s, whose `source` skips the error they wrap.
fn certificate_error(err: &(dyn Error + 'static)) -> Option<CertificateError> {
    if let Some(rustls::Error::InvalidCertificate(e)) = err.downcast_ref() {
        return Some(e.clone());
    }
    if let Some(inner) = err
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.get_ref())
    {
        return certificate_error(inner);
    }
    err.source().and_then(certificate_error)
}

/// The client refused the server's certificate as unknown, and told the server so.
fn assert_refused(err: &reqwest::Error, handshake: JoinHandle<Option<rustls::Error>>) {
    assert_eq!(
        certificate_error(err),
        Some(CertificateError::UnknownIssuer),
        "{err:?}"
    );
    assert_eq!(
        handshake.join().unwrap(),
        Some(rustls::Error::AlertReceived(AlertDescription::UnknownCA))
    );
}

#[tokio::test]
async fn async_client_refuses_a_certificate_from_a_root_outside_the_built_in_list() {
    let (url, handshake) = server_with_own_root();
    let client = slashfs_http::client_builder().build().unwrap();

    let err = client.get(&url).send().await.unwrap_err();

    assert_refused(&err, handshake);
}

#[test]
fn blocking_client_refuses_a_certificate_from_a_root_outside_the_built_in_list() {
    let (url, handshake) = server_with_own_root();
    let client = slashfs_http::blocking_client_builder().build().unwrap();

    let err = client.get(&url).send().unwrap_err();

    assert_refused(&err, handshake);
}

/// The hosts the Client calls over TLS by default: the Galileo Relayer and Clerk app from
/// `slashfs-client`'s network list, and the Galileo and mainnet indexers from
/// `slashfs-core`. The mainnet Relayer and Clerk app aren't set up yet. Storage nodes are
/// reached at the URLs the indexer lists, which are plain HTTP today.
const CLIENT_HOSTS: &[&str] = &[
    "https://slashfs-relayer-dev.luckzivanius.workers.dev/",
    "https://ultimate-lacewing-7485.clerk.accounts.dev/.well-known/openid-configuration",
    "https://indexer-storage-testnet-turbo.0g.ai/",
    "https://indexer-storage-turbo.0g.ai/",
];

#[tokio::test]
#[ignore = "reaches the network; run by hand"]
async fn async_client_trusts_the_hosts_the_client_calls() {
    let client = slashfs_http::client_builder().build().unwrap();
    for url in CLIENT_HOSTS {
        // Any HTTP answer means the certificate check passed.
        if let Err(err) = client.get(*url).send().await {
            panic!("{url}: {err:?}");
        }
    }
}

#[test]
#[ignore = "reaches the network; run by hand"]
fn blocking_client_trusts_the_hosts_the_client_calls() {
    let client = slashfs_http::blocking_client_builder().build().unwrap();
    for url in CLIENT_HOSTS {
        if let Err(err) = client.get(*url).send() {
            panic!("{url}: {err:?}");
        }
    }
}
