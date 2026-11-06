//! The slashfs engine (SPEC §4.1): Chunking, encryption, Packs, the Manifest tree, the
//! read path and the Commit pipeline, plus the [`Storage`] boundary to 0G.
//!
//! This crate has no knowledge of NFS or any other mount mechanism.
//!
//! The entry points are [`seed`], which commits a folder to a [`Storage`] as the content
//! of a [`Drive`] and returns its new [`Head`], and [`cat`]/[`read`], which read a file (or
//! a byte range of one) back. [`storage::zero_g::ZeroGStorage`] stores Drives on a real 0G
//! network. Tests exercise the engine against the in-RAM [`storage::fake::FakeStorage`] so
//! they run without the network (issue #5).

pub mod chunk;
pub mod crypto;
pub mod engine;
pub mod error;
pub mod manifest;
pub mod pack;
pub mod reader;
pub mod relayer;
pub mod source;
pub mod storage;

pub use engine::{Drive, Head, cat, read, seed};
pub use error::{Error, Result};
pub use source::{SourceDir, SourceEntry};
pub use storage::Storage;
