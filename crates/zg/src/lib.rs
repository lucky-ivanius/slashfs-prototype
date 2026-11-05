//! proofs' own minimal 0G Storage client (ADR-0007).
//!
//! It deals only in 0G concepts. [`MerkleTree`] takes a file's bytes and returns its 0G
//! Merkle root, the submission `nodes` the Flow contract expects, and the proof of any
//! segment. It knows nothing about Packs, Drives or the Relayer.
//!
//! ```
//! use proofs_zg::MerkleTree;
//!
//! let tree = MerkleTree::new(b"hello, 0G")?;
//! // What the Flow contract's `Submission` lists, and the root it derives from them.
//! let nodes = tree.submission_nodes();
//! assert_eq!(nodes.len(), 1);
//! assert_eq!(nodes[0].root, tree.root());
//! // What a storage node checks before it accepts segment 0.
//! let proof = tree.proof(0)?;
//! assert_eq!(proof.lemma, [tree.root()]);
//! # Ok::<(), proofs_zg::Error>(())
//! ```

pub mod error;
pub mod merkle;

pub use error::{Error, Result};
pub use merkle::{
    Hash, MerkleTree, Proof, SECTOR_SIZE, SECTORS_PER_SEGMENT, SEGMENT_SIZE, SubmissionNode,
};
