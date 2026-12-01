pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("encryption failed")]
    Encrypt,

    #[error("decryption failed: ciphertext was truncated or tampered with")]
    Decrypt,

    #[error("manifest node is malformed")]
    Manifest(#[source] Box<bincode::ErrorKind>),

    #[error("manifest reference points {packs_back} Pack(s) before Pack {}", holder.0)]
    InvalidRef {
        holder: crate::storage::TxSeq,
        packs_back: u64,
    },

    #[error("path not found: {0}")]
    NotFound(String),

    #[error("path is not a {expected}: {path}")]
    WrongKind {
        expected: &'static str,
        path: String,
    },

    #[error("read range [{offset}, {end}) is outside the {size}-byte file")]
    RangeOutOfBounds { offset: u64, end: u64, size: u64 },

    #[error("storage error: {0}")]
    Storage(String),

    /// 0G missed the reader's deadline. The fetch carries on and fills the cache if it lands later
    #[error("timed out waiting for 0G")]
    Timeout,

    #[error("unknown node {0}")]
    UnknownNode(u64),

    #[error("already exists: {0}")]
    Exists(String),

    #[error("folder is not empty: {0}")]
    NotEmpty(String),

    #[error("not a valid name: {0:?}")]
    InvalidName(String),

    #[error("name is too long")]
    NameTooLong,

    #[error("a folder cannot move into itself")]
    InvalidMove,

    #[error("file would be too large")]
    TooLarge,

    /// Another writer moved the Head. A Commit merges and retries, so this reaches a caller only
    /// when the Head kept moving through every merge
    #[error("the Drive's Head moved since this Commit started")]
    HeadMoved {
        current: Option<crate::engine::Head>,
    },

    #[error("the Drive has a newer Drive Key Generation than this was sealed with")]
    OldGeneration,

    /// A write waited for room in a full Pending buffer, but the view is shutting down
    #[error("the Drive can take no more writes")]
    WritesStopped,

    #[error("the Drive is read-only")]
    ReadOnly,

    #[error("could not move the Drive's Head")]
    Coordinator(#[source] Box<dyn std::error::Error + Send + Sync>),

    #[error("internal error: {0}")]
    Internal(&'static str),

    #[error("reading source {path}")]
    Source {
        path: String,
        #[source]
        source: std::io::Error,
    },
}
