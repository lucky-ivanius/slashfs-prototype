//! What every slashfs Client does beyond the engine, shared by the CLI and the macOS app

pub mod agents;
pub mod devices;
pub mod drives;
pub mod generations;
pub mod keys;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod login;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod memory;
pub mod mount;
pub mod network;
pub mod records;
pub mod recovery;
pub mod reference;
pub mod secrets;
pub mod seed;
pub mod sign_in;
pub mod testing;
pub mod workspaces;

pub use network::Network;
pub use secrets::{SecretKind, SecretStore};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}
