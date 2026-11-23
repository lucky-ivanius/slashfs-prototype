//! The HTTP clients every slashfs crate uses (ADR-0013, SPEC §5.7).
//!
//! They check TLS certificates against the Mozilla roots built into the binary
//! (`webpki-root-certs`), never through macOS. At logout the app can no longer reach the
//! per-user `trustd`, so a check through macOS fails, and the logout Commit could not reach
//! the Relayer or 0G. Certificates the user added to the system, such as a company's
//! TLS-inspection root, are not trusted. Root updates ship with app updates.
//!
//! Build every `reqwest` client from [`client_builder`] or [`blocking_client_builder`].
//! reqwest here has no roots of its own, so a client built any other way trusts nothing.

/// An async client builder that trusts only the built-in roots.
pub fn client_builder() -> reqwest::ClientBuilder {
    built_in_roots().fold(
        reqwest::Client::builder().tls_built_in_root_certs(false),
        reqwest::ClientBuilder::add_root_certificate,
    )
}

/// A blocking client builder that trusts only the built-in roots.
pub fn blocking_client_builder() -> reqwest::blocking::ClientBuilder {
    built_in_roots().fold(
        reqwest::blocking::Client::builder().tls_built_in_root_certs(false),
        reqwest::blocking::ClientBuilder::add_root_certificate,
    )
}

fn built_in_roots() -> impl Iterator<Item = reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(|der| {
        // With rustls, `from_der` only copies the bytes; the client parses them when it is
        // built.
        reqwest::Certificate::from_der(der).expect("reqwest takes any DER bytes with rustls")
    })
}
