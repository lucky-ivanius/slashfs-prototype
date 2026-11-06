//! A compact text encoding of a Drive [`Head`], so `seed` can print it and `cat` can read
//! it back (issue #5's local dev Head).
//!
//! The encoding is the raw Head fields, hex-encoded: the 32-byte Drive ID, the 32-byte
//! Drive Key, and the root reference (transaction sequence number, offset, length). This
//! is a dev-only carrier; in the full product the root and wrapped Drive Key live in the
//! Drive's Durable Object (SPEC §4.2).

use anyhow::{Context, Result, bail};

use slashfs_core::Head;
use slashfs_core::crypto::DriveKey;
use slashfs_core::manifest::Location;
use slashfs_core::storage::TxSeq;

/// Encodes a Head as a single hex string.
pub fn encode(head: &Head) -> String {
    let mut buf = Vec::with_capacity(32 + 32 + 24);
    buf.extend_from_slice(&head.drive_id);
    buf.extend_from_slice(&head.drive_key.to_bytes());
    buf.extend_from_slice(&head.root.tx_seq.0.to_be_bytes());
    buf.extend_from_slice(&head.root.offset.to_be_bytes());
    buf.extend_from_slice(&head.root.length.to_be_bytes());
    to_hex(&buf)
}

/// Decodes a Head from the string `encode` produced.
///
/// # Errors
///
/// Returns an error if the string is not valid hex or is the wrong length.
pub fn decode(text: &str) -> Result<Head> {
    let bytes = from_hex(text.trim()).context("Head is not valid hex")?;
    if bytes.len() != 32 + 32 + 24 {
        bail!("Head has {} bytes, expected 88", bytes.len());
    }
    let mut drive_id = [0u8; 32];
    drive_id.copy_from_slice(&bytes[0..32]);
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes[32..64]);
    let tx_seq = u64::from_be_bytes(bytes[64..72].try_into().unwrap());
    let offset = u64::from_be_bytes(bytes[72..80].try_into().unwrap());
    let length = u64::from_be_bytes(bytes[80..88].try_into().unwrap());

    Ok(Head {
        drive_id,
        drive_key: DriveKey::from_bytes(key),
        root: Location {
            tx_seq: TxSeq(tx_seq),
            offset,
            length,
        },
    })
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        write!(s, "{b:02x}").expect("writing to a String never fails");
    }
    s
}

fn from_hex(s: &str) -> Result<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        bail!("odd number of hex digits");
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("invalid hex digit"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_round_trips_through_the_text_encoding() {
        let head = Head {
            drive_id: [0xab; 32],
            drive_key: DriveKey::from_bytes([0xcd; 32]),
            root: Location {
                tx_seq: TxSeq(42),
                offset: 1000,
                length: 256,
            },
        };
        let decoded = decode(&encode(&head)).expect("decode");
        assert_eq!(decoded.drive_id, head.drive_id);
        assert_eq!(decoded.drive_key.to_bytes(), head.drive_key.to_bytes());
        assert_eq!(decoded.root, head.root);
    }

    #[test]
    fn a_short_head_is_rejected() {
        assert!(decode("abcd").is_err());
    }

    #[test]
    fn non_hex_is_rejected() {
        assert!(decode(&"z".repeat(176)).is_err());
    }
}
