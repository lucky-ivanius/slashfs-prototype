use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::error::{Error, Result};
use crate::pack::Pack;

use super::{SEGMENT_SIZE, Storage, TxSeq, plan_segments};

#[derive(Default)]
pub struct FakeStorage {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    packs: HashMap<u64, Vec<u8>>,
    tags: HashMap<u64, [u8; 32]>,
    next_seq: u64,
    fetched_segments: BTreeSet<(u64, u64)>,
    commits: Vec<usize>,
}

impl FakeStorage {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn pack_count(&self) -> usize {
        self.lock().packs.len()
    }

    #[must_use]
    pub fn fetched_segments(&self) -> Vec<(u64, u64)> {
        self.lock().fetched_segments.iter().copied().collect()
    }

    pub fn reset_fetch_log(&self) {
        self.lock().fetched_segments.clear();
    }

    #[must_use]
    pub fn commits(&self) -> Vec<usize> {
        self.lock().commits.clone()
    }

    #[must_use]
    pub fn tag_of(&self, tx_seq: TxSeq) -> Option<[u8; 32]> {
        self.lock().tags.get(&tx_seq.0).copied()
    }
}

impl Storage for FakeStorage {
    fn commit(&self, drive_id: &[u8; 32], packs: &[Pack]) -> Result<Vec<TxSeq>> {
        let mut inner = self.lock();
        inner.commits.push(packs.len());
        let mut seqs = Vec::with_capacity(packs.len());
        for pack in packs {
            let seq = inner.next_seq;
            inner.next_seq += 1;
            inner.packs.insert(seq, pack.bytes().to_vec());
            inner.tags.insert(seq, *drive_id);
            seqs.push(TxSeq(seq));
        }
        Ok(seqs)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> Result<Vec<u8>> {
        let mut inner = self.lock();
        let Inner {
            packs,
            fetched_segments,
            ..
        } = &mut *inner;
        let pack = packs
            .get(&tx_seq.0)
            .ok_or_else(|| Error::Storage(format!("unknown pack tx seq {}", tx_seq.0)))?;

        let end = offset + length;
        if end > pack.len() as u64 {
            return Err(Error::Storage(format!(
                "range [{offset}, {end}) past the {}-byte pack {}",
                pack.len(),
                tx_seq.0
            )));
        }

        let mut out = Vec::with_capacity(length as usize);
        for req in plan_segments(offset, length) {
            fetched_segments.insert((tx_seq.0, req.segment));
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

        let seqs = store.commit(&drive, &[a.finish(), b.finish()]).unwrap();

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
        let seqs = store.commit(&[0u8; 32], &[pack.finish()]).unwrap();

        let got = store.read_range(seqs[0], offset + 100, 50).unwrap();
        assert_eq!(got, &data[100..150]);
    }

    #[test]
    fn a_small_read_in_a_large_pack_touches_only_covering_segments() {
        let store = FakeStorage::new();
        let mut pack = PackBuilder::new();
        let data = vec![7u8; (4 * SEGMENT_SIZE) as usize];
        pack.append(&data);
        let seqs = store.commit(&[0u8; 32], &[pack.finish()]).unwrap();

        store.reset_fetch_log();
        let _ = store
            .read_range(seqs[0], 2 * SEGMENT_SIZE + 10, 100)
            .unwrap();

        assert_eq!(store.fetched_segments(), vec![(0, 2)]);
    }
}
