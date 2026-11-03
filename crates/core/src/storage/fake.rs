//! An in-RAM stand-in for 0G Storage, for tests (issue #5 acceptance criteria).
//!
//! [`FakeStorage`] keeps each committed Pack in memory keyed by a made-up transaction
//! sequence number, so the engine's chunking, encryption, Pack layout and Manifest tree
//! can be exercised end to end without the network. To let tests check the SPEC §5.4
//! promise that a read fetches only the covering segments, it plans every read through
//! [`plan_segments`](super::plan_segments) and records the exact set of
//! `(tx_seq, segment)` pairs it touched.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use crate::error::{Error, Result};
use crate::pack::Pack;

use super::{SEGMENT_SIZE, Storage, TxSeq, plan_segments};

/// An in-memory Storage backend for tests.
#[derive(Default)]
pub struct FakeStorage {
    inner: RefCell<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Pack bytes keyed by the sequence number assigned at commit.
    packs: HashMap<u64, Vec<u8>>,
    /// The Drive tag each Pack was committed under (SPEC §5.3).
    tags: HashMap<u64, [u8; 32]>,
    /// The next sequence number to hand out.
    next_seq: u64,
    /// Every `(tx_seq, segment)` a read has fetched, for assertions.
    fetched_segments: BTreeSet<(u64, u64)>,
}

impl FakeStorage {
    /// Creates an empty fake backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns how many distinct Packs have been committed.
    #[must_use]
    pub fn pack_count(&self) -> usize {
        self.inner.borrow().packs.len()
    }

    /// Returns the set of `(tx_seq, segment)` pairs fetched so far.
    ///
    /// A read of a small range in a large Pack touches only a few segments, which lets a
    /// test confirm the read fetched just the covering segments (SPEC §5.4).
    #[must_use]
    pub fn fetched_segments(&self) -> Vec<(u64, u64)> {
        self.inner
            .borrow()
            .fetched_segments
            .iter()
            .copied()
            .collect()
    }

    /// Clears the record of fetched segments, so a test can measure one read in isolation.
    pub fn reset_fetch_log(&self) {
        self.inner.borrow_mut().fetched_segments.clear();
    }

    /// Returns the Drive tag a committed Pack carries (SPEC §5.3).
    #[must_use]
    pub fn tag_of(&self, tx_seq: TxSeq) -> Option<[u8; 32]> {
        self.inner.borrow().tags.get(&tx_seq.0).copied()
    }
}

impl Storage for FakeStorage {
    fn reserve(&self, pack_count: usize) -> Result<TxSeq> {
        let mut inner = self.inner.borrow_mut();
        let base = inner.next_seq;
        inner.next_seq += pack_count as u64;
        Ok(TxSeq(base))
    }

    fn commit(&self, drive_id: &[u8; 32], base: TxSeq, packs: &[Pack]) -> Result<Vec<TxSeq>> {
        let mut inner = self.inner.borrow_mut();
        let mut seqs = Vec::with_capacity(packs.len());
        for (i, pack) in packs.iter().enumerate() {
            let seq = base.0 + i as u64;
            inner.packs.insert(seq, pack.bytes().to_vec());
            inner.tags.insert(seq, *drive_id);
            seqs.push(TxSeq(seq));
        }
        Ok(seqs)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> Result<Vec<u8>> {
        let mut inner = self.inner.borrow_mut();
        let pack = inner
            .packs
            .get(&tx_seq.0)
            .ok_or_else(|| Error::Storage(format!("unknown pack tx seq {}", tx_seq.0)))?
            .clone();

        let end = offset + length;
        if end > pack.len() as u64 {
            return Err(Error::Storage(format!(
                "range [{offset}, {end}) past the {}-byte pack {}",
                pack.len(),
                tx_seq.0
            )));
        }

        // Serve the range segment by segment, exactly as the real storage-node RPC path
        // would (SPEC §5.4), recording which segments were touched.
        let mut out = Vec::with_capacity(length as usize);
        for req in plan_segments(offset, length) {
            inner.fetched_segments.insert((tx_seq.0, req.segment));
            let seg_start = req.segment * SEGMENT_SIZE + req.skip;
            let seg_end = seg_start + req.take;
            out.extend_from_slice(&pack[seg_start as usize..seg_end as usize]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::PackBuilder;
    use crate::storage::SEGMENT_SIZE;

    #[test]
    fn commit_assigns_sequential_seqs_and_records_the_tag() {
        let store = FakeStorage::new();
        let mut a = PackBuilder::new();
        a.append(&[1, 2, 3]);
        let mut b = PackBuilder::new();
        b.append(&[4, 5, 6]);
        let drive = [9u8; 32];

        let base = store.reserve(2).unwrap();
        let seqs = store
            .commit(&drive, base, &[a.finish(), b.finish()])
            .unwrap();

        assert_eq!(seqs, vec![TxSeq(0), TxSeq(1)]);
        assert_eq!(store.pack_count(), 2);
        assert_eq!(store.tag_of(TxSeq(0)), Some(drive));
    }

    #[test]
    fn read_range_returns_the_requested_bytes() {
        let store = FakeStorage::new();
        let mut pack = PackBuilder::new();
        let data: Vec<u8> = (0..=255).cycle().take(4000).collect();
        let (offset, _len) = pack.append(&data);
        let base = store.reserve(1).unwrap();
        let seqs = store.commit(&[0u8; 32], base, &[pack.finish()]).unwrap();

        let got = store.read_range(seqs[0], offset + 100, 50).unwrap();
        assert_eq!(got, &data[100..150]);
    }

    #[test]
    fn a_small_read_in_a_large_pack_touches_only_covering_segments() {
        let store = FakeStorage::new();
        let mut pack = PackBuilder::new();
        // Four segments' worth of data.
        let data = vec![7u8; (4 * SEGMENT_SIZE) as usize];
        pack.append(&data);
        let base = store.reserve(1).unwrap();
        let seqs = store.commit(&[0u8; 32], base, &[pack.finish()]).unwrap();

        store.reset_fetch_log();
        // Read a small slice that lives entirely in segment 2.
        let _ = store
            .read_range(seqs[0], 2 * SEGMENT_SIZE + 10, 100)
            .unwrap();

        assert_eq!(store.fetched_segments(), vec![(0, 2)]);
    }
}
