//! The slashfs engine (SPEC §4.1): Chunking, encryption, Packs, the Manifest tree, the
//! read path, the Commit pipeline and the merging of Commits that several writers make at
//! once, plus the [`Storage`] boundary to 0G.
//!
//! This crate has no knowledge of NFS or any other mount mechanism.
//!
//! The entry points are [`seed`], which commits a folder to a [`Storage`] as the content
//! of a [`Drive`] and returns its new [`Head`], and [`cat`]/[`read`], which read a file (or
//! a byte range of one) back. A mount serves a [`DriveView`], which reads and changes a
//! Drive in RAM, and a [`Committer`] carries its changes to 0G in the background. Several
//! writers may Commit to one Drive at once: a Commit that finds the Head moved is merged
//! with theirs path by path ([`merge`]).
//! [`storage::zero_g::ZeroGStorage`] stores Drives on a real 0G network. Tests exercise
//! the engine against the in-RAM [`storage::fake::FakeStorage`] so they run without the
//! network (issue #5).

pub mod chunk;
pub mod commit;
pub mod coordinator;
pub mod crypto;
pub mod engine;
pub mod error;
mod fetch;
pub mod manifest;
pub mod merge;
pub mod pack;
mod pending;
mod rechunk;
pub mod source;
pub mod storage;
pub mod view;

pub use commit::{CommitConfig, CommitRecord, Committer, HeadStore, Status};
pub use engine::{Drive, Head, cat, read, seed};
pub use error::{Error, Result};
pub use merge::land;
pub use source::{SourceDir, SourceEntry};
pub use storage::Storage;
pub use view::DriveView;
