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
    RecoveryPhrase(PhraseProblem),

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

    /// A mount asked for a node number the Drive view never handed out, or one whose file
    /// or folder has since been removed.
    #[error("unknown node {0}")]
    UnknownNode(u64),

    /// A folder already has a child with the name a new file or folder was given.
    #[error("already exists: {0}")]
    Exists(String),

    /// A folder that still has children was asked to be removed or replaced.
    #[error("folder is not empty: {0}")]
    NotEmpty(String),

    /// A name cannot name a file or folder: it is empty, `.` or `..`, or holds `/` or NUL.
    #[error("not a valid name: {0:?}")]
    InvalidName(String),

    /// A name is longer than [`MAX_NAME_BYTES`](crate::view::MAX_NAME_BYTES).
    #[error("name is too long")]
    NameTooLong,

    /// A folder was asked to move into itself or into one of its own sub-folders, or the
    /// root was asked to move.
    #[error("a folder cannot move into itself")]
    InvalidMove,

    /// A write or size change would take a file past the largest size a Drive holds.
    #[error("file would be too large")]
    TooLarge,

    /// The Drive's Head is no longer the one a Commit started from, so the Commit was not
    /// made part of the Drive (SPEC §4.2). Another writer moved it.
    #[error("the Drive's Head moved since this Commit started")]
    HeadMoved {
        /// Where the Head is now.
        current: Option<crate::engine::Head>,
    },

    /// A write was waiting for room in a full Pending buffer, but no Commit can ever free
    /// any: another device moved the Head or took the Writer Lease, or the view is shutting
    /// down (SPEC §5.5.2).
    #[error("the Drive can take no more writes")]
    WritesStopped,

    /// The Drive is read-only here, because another device holds its Writer Lease
    /// (SPEC §5.6). A mount answers it as `EROFS`.
    #[error("the Drive is read-only here: another device holds its Writer Lease")]
    ReadOnly,

    /// This device no longer holds the Drive's Writer Lease, so its Commit could not move
    /// the Head (SPEC §5.6). Another device took the lease over.
    #[error("this device no longer holds the Drive's Writer Lease: another device took it over")]
    LeaseLost,

    /// The Relayer could not claim, renew or release the Drive's Writer Lease.
    #[error("could not reach the Relayer about the Drive's Writer Lease")]
    Lease(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// The Relayer could not move the Head, for a reason other than [`Error::HeadMoved`] or
    /// [`Error::LeaseLost`].
    #[error("could not move the Drive's Head")]
    Relayer(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// Something that should be impossible happened inside the engine.
    #[error("internal error: {0}")]
    Internal(&'static str),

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

/// Why text is not a Recovery Phrase. It never holds what the user typed: the words are
/// the Master Key, so they stay out of messages and logs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PhraseProblem {
    /// It does not have 24 words. Holds how many it has.
    #[error(
        "it has {0} words, but a Recovery Phrase has {words}",
        words = crate::crypto::RECOVERY_PHRASE_WORDS
    )]
    WordCount(usize),

    /// One word is not in the BIP39 English word list. Holds its place, counting from 1.
    #[error("word {0} is not a Recovery Phrase word")]
    UnknownWord(usize),

    /// Every word is in the list, but they do not fit together: the checksum the last word
    /// carries does not match.
    #[error("its words do not fit together; check each one for a typo")]
    Checksum,
}
