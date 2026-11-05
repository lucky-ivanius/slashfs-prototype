//! The JSON encodings 0G's RPC uses for bytes, in the shape the pinned 0G Rust SDK and
//! the storage node write them (`serde(with = ...)` modules).
//!
//! - A hash (`H256` in the SDK) is `"0x"` and 64 lowercase hex digits. On decode the
//!   prefix is optional and either case is accepted, as `impl-serde` does.
//! - A 256-bit number (`U256`) is `"0x"` and its hex digits without leading zeros
//!   (`"0x0"` for zero).
//! - Segment data is standard, padded base64 (the SDK's `base64` module).

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::merkle::Hash;

/// The hex digits after an optional `0x`.
fn strip_0x(s: &str) -> &str {
    s.strip_prefix("0x").unwrap_or(s)
}

/// `"0x"` and the 64 hex digits of `hash`.
pub(crate) fn hash_to_hex(hash: &Hash) -> String {
    format!("0x{}", hex::encode(hash))
}

fn hash_from_hex<E: serde::de::Error>(s: &str) -> Result<Hash, E> {
    let mut hash = [0; 32];
    hex::decode_to_slice(strip_0x(s), &mut hash)
        .map_err(|e| E::custom(format_args!("invalid 32-byte hex hash {s:?}: {e}")))?;
    Ok(hash)
}

/// `"0x"` and the hex digits of the big-endian number `value`, without leading zeros.
fn to_quantity(value: &Hash) -> String {
    let digits = hex::encode(value);
    match digits.trim_start_matches('0') {
        "" => "0x0".to_string(),
        significant => format!("0x{significant}"),
    }
}

/// A hex number of up to 64 digits, after an optional `0x`, as 32 big-endian bytes.
fn from_quantity<E: serde::de::Error>(s: &str) -> Result<Hash, E> {
    let invalid = || E::custom(format_args!("invalid 256-bit hex number {s:?}"));
    let digits = strip_0x(s);
    if digits.is_empty() || digits.len() > 64 {
        return Err(invalid());
    }
    // Left-pad to 64 digits so odd lengths and short numbers decode.
    let mut value = [0; 32];
    hex::decode_to_slice(format!("{digits:0>64}"), &mut value).map_err(|_| invalid())?;
    Ok(value)
}

/// One hash as hex.
pub(crate) mod hash {
    use super::{Deserialize, Deserializer, Hash, Serializer};

    pub(crate) fn serialize<S: Serializer>(hash: &Hash, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::hash_to_hex(hash))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Hash, D::Error> {
        super::hash_from_hex(&String::deserialize(d)?)
    }
}

/// A list of hashes as hex.
pub(crate) mod hashes {
    use super::{Deserialize, Deserializer, Hash, Serialize, Serializer};

    pub(crate) fn serialize<S: Serializer>(hashes: &[Hash], s: S) -> Result<S::Ok, S::Error> {
        let hex: Vec<String> = hashes.iter().map(super::hash_to_hex).collect();
        hex.serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Hash>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|s| super::hash_from_hex(s))
            .collect()
    }
}

/// A list of 256-bit numbers as hex quantities, kept as 32 big-endian bytes.
pub(crate) mod quantities {
    use super::{Deserialize, Deserializer, Hash, Serialize, Serializer};

    pub(crate) fn serialize<S: Serializer>(values: &[Hash], s: S) -> Result<S::Ok, S::Error> {
        let hex: Vec<String> = values.iter().map(super::to_quantity).collect();
        hex.serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Hash>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|s| super::from_quantity(s))
            .collect()
    }
}

/// Bytes as standard, padded base64.
pub(crate) mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::de::Error as _;

    use super::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(d)?)
            .map_err(|e| D::Error::custom(format_args!("invalid base64: {e}")))
    }
}

/// A JSON list, where `null` or a missing field means an empty one. The indexer is
/// written in Go, which encodes an empty slice as `null`.
pub(crate) mod null_as_empty {
    use super::{Deserialize, Deserializer};

    pub(crate) fn deserialize<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::quantities;

    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Q(#[serde(with = "quantities")] Vec<[u8; 32]>);

    #[test]
    fn quantities_drop_leading_zeros_and_read_them_back() {
        let mut one = [0; 32];
        one[31] = 1;
        let mut big = [0; 32];
        big[0] = 0xab;
        let q = Q(vec![[0; 32], one, big]);
        let json = serde_json::to_string(&q).unwrap();
        assert_eq!(json, format!(r#"["0x0","0x1","0xab{}"]"#, "0".repeat(62)));
        assert_eq!(serde_json::from_str::<Q>(&json).unwrap(), q);
        assert_eq!(
            serde_json::from_str::<Q>(r#"["0x001"]"#).unwrap(),
            Q(vec![one])
        );
        assert!(serde_json::from_str::<Q>(r#"["0x"]"#).is_err());
        assert!(serde_json::from_str::<Q>(&format!(r#"["0x1{}"]"#, "0".repeat(64))).is_err());
    }
}
