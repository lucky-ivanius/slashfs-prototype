//! The engine's error type (err-thiserror-lib).

/// A result from the slashfs engine.
pub type Result<T> = std::result::Result<T, Error>;

/// Something the engine could not do.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A Chunk or Manifest node could not be sealed.
    #[error("encryption failed")]
    Encrypt,

    /// A Chunk or Manifest node failed to decrypt: it was truncated or a byte changed
    /// (ADR-0002). This is the clear error the acceptance criteria require. A wrapped
    /// Drive Key fails the same way when the Master Key is the wrong one.
    #[error("decryption failed: ciphertext was truncated or tampered with")]
    Decrypt,

    /// Text the user entered as a Recovery Phrase does not spell a Master Key.
    #[error("that is not a valid Recovery Phrase: {0}")]
    RecoveryPhrase(String),

    /// A Manifest node could not be (de)serialized.
    #[error("manifest node is malformed")]
    Manifest(#[source] Box<bincode::ErrorKind>),

    /// A Manifest reference points before the first Pack on 0G. Only a malformed node can
    /// hold one.
    #[error("manifest reference points {packs_back} Pack(s) before Pack {}", holder.0)]
    InvalidRef {
        /// The Pack the reference was read from.
        holder: crate::storage::TxSeq,
        /// How many Packs back it pointed.
        packs_back: u64,
    },

    /// A path component was looked up but does not exist in the Manifest.
    #[error("path not found: {0}")]
    NotFound(String),

    /// A path named a folder where a file was expected, or the reverse.
    #[error("path is not a {expected}: {path}")]
    WrongKind {
        /// What the caller expected ("file" or "directory").
        expected: &'static str,
        /// The path that was the wrong kind.
        path: String,
    },

    /// A read asked for bytes beyond the end of a file.
    #[error("read range [{offset}, {end}) is outside the {size}-byte file")]
    RangeOutOfBounds {
        /// The requested start offset.
        offset: u64,
        /// The requested end offset (exclusive).
        end: u64,
        /// The file's size in bytes.
        size: u64,
    },

    /// The storage backend could not serve or accept data.
    #[error("storage error: {0}")]
    Storage(String),

    /// 0G did not deliver a Chunk or Manifest node before the reader's deadline
    /// (SPEC §5.4: 4 s, then `EIO`). The fetch carries on and fills the cache if it
    /// finishes later.
    #[error("timed out waiting for 0G")]
    Timeout,

    /// A mount asked for a node number the reader never handed out.
    #[error("unknown node {0}")]
    UnknownNode(u64),

    /// A source directory could not be read while seeding.
    #[error("reading source {path}")]
    Source {
        /// The path that could not be read.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}
