//! The crate's error type (err-thiserror-lib).

/// A result from `proofs-zg`.
pub type Result<T> = std::result::Result<T, Error>;

/// Something `proofs-zg` could not do.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// 0G stores no empty files, so an empty buffer has no Merkle tree.
    #[error("0G cannot store empty data")]
    EmptyData,

    /// A proof was asked for a segment the file doesn't have.
    #[error("segment {index} is past the end of a {segments}-segment file")]
    SegmentOutOfRange {
        /// The segment asked for.
        index: usize,
        /// How many segments the file has, padding included.
        segments: usize,
    },
}
