use crate::storage::{SECTOR_SIZE, SECTORS_PER_SEGMENT};

pub const PACK_CAP: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pack {
    bytes: Vec<u8>,
}

impl Pack {
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct PackBuilder {
    bytes: Vec<u8>,
}

impl PackBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn content_len(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub fn append(&mut self, item: &[u8]) -> (u64, u64) {
        let offset = self.bytes.len() as u64;
        self.bytes.extend_from_slice(item);
        (offset, item.len() as u64)
    }

    /// Finishes the Pack, padding it to a 0G segment boundary
    #[must_use]
    pub fn finish(mut self) -> Pack {
        pad_to_boundary(&mut self.bytes);
        Pack { bytes: self.bytes }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackSlot {
    pub pack_index: usize,
    pub offset: u64,
    pub length: u64,
}

/// Collects a Commit's sealed items into Packs, starting a new one when the next item would pass
/// the cap. An item larger than the cap gets a Pack of its own
#[derive(Debug)]
pub struct PackSet {
    finished: Vec<Pack>,
    current: PackBuilder,
    cap: u64,
}

impl Default for PackSet {
    fn default() -> Self {
        Self::new()
    }
}

impl PackSet {
    #[must_use]
    pub fn new() -> Self {
        Self::with_cap(PACK_CAP)
    }

    #[must_use]
    pub fn with_cap(cap: u64) -> Self {
        Self {
            finished: Vec::new(),
            current: PackBuilder::new(),
            cap,
        }
    }

    /// The index of the Pack an item of `item_len` bytes would land in if appended next
    #[must_use]
    pub fn next_pack_index(&self, item_len: u64) -> usize {
        if self.rolls_over(item_len) {
            self.finished.len() + 1
        } else {
            self.finished.len()
        }
    }

    fn rolls_over(&self, item_len: u64) -> bool {
        self.current.content_len() > 0 && self.current.content_len() + item_len > self.cap
    }

    pub fn append(&mut self, item: &[u8]) -> PackSlot {
        let item_len = item.len() as u64;
        if self.rolls_over(item_len) {
            let full = std::mem::take(&mut self.current);
            self.finished.push(full.finish());
        }
        let pack_index = self.finished.len();
        let (offset, length) = self.current.append(item);
        PackSlot {
            pack_index,
            offset,
            length,
        }
    }

    #[must_use]
    pub fn finish(mut self) -> Vec<Pack> {
        if self.current.content_len() > 0 || self.finished.is_empty() {
            self.finished.push(self.current.finish());
        }
        self.finished
    }
}

/// Pads to the boundary 0G pads a submission to, so 0G adds no padding of its own
fn pad_to_boundary(bytes: &mut Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    let sectors = (bytes.len() as u64).div_ceil(SECTOR_SIZE);
    let aligned_sectors = if sectors <= SECTORS_PER_SEGMENT {
        SECTORS_PER_SEGMENT
    } else {
        let step = (next_pow2(sectors) / 16).max(1);
        sectors.div_ceil(step) * step
    };
    let target = (aligned_sectors * SECTOR_SIZE) as usize;
    bytes.resize(target, 0);
}

fn next_pow2(n: u64) -> u64 {
    if n <= 1 {
        return 1;
    }
    1u64 << (64 - (n - 1).leading_zeros())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::SEGMENT_SIZE;

    #[test]
    fn append_reports_contiguous_offsets() {
        let mut b = PackBuilder::new();
        assert_eq!(b.append(&[0u8; 10]), (0, 10));
        assert_eq!(b.append(&[0u8; 5]), (10, 5));
    }

    #[test]
    fn finish_pads_to_a_segment_boundary() {
        let mut b = PackBuilder::new();
        b.append(&[1u8; 1000]);
        let pack = b.finish();
        assert_eq!(
            pack.len(),
            SEGMENT_SIZE,
            "small Pack rounds up to one segment"
        );
        assert_eq!(&pack.bytes()[..1000], &[1u8; 1000]);
        assert!(pack.bytes()[1000..].iter().all(|&b| b == 0));
    }

    #[test]
    fn padding_is_sector_aligned_for_larger_packs() {
        let mut b = PackBuilder::new();
        b.append(&vec![3u8; (3 * SEGMENT_SIZE + 123) as usize]);
        let pack = b.finish();
        assert_eq!(pack.len() % SECTOR_SIZE, 0, "aligned to whole sectors");
        assert!(pack.len() >= 3 * SEGMENT_SIZE + 123);
    }

    #[test]
    fn a_pack_set_under_the_cap_is_one_pack() {
        let mut set = PackSet::with_cap(SEGMENT_SIZE * 8);
        let s1 = set.append(&[1u8; 100]);
        let s2 = set.append(&[2u8; 100]);
        assert_eq!(s1.pack_index, 0);
        assert_eq!(s2.pack_index, 0);
        assert_eq!(set.finish().len(), 1);
    }

    #[test]
    fn a_pack_set_rolls_over_when_an_item_would_exceed_the_cap() {
        let cap = SEGMENT_SIZE * 2;
        let mut set = PackSet::with_cap(cap);
        let a = set.append(&vec![1u8; (cap - 100) as usize]);
        let b = set.append(&[2u8; 200]);
        assert_eq!(a.pack_index, 0);
        assert_eq!(b.pack_index, 1);
        assert_eq!(b.offset, 0, "second item starts a fresh Pack");
        assert_eq!(set.finish().len(), 2);
    }

    #[test]
    fn next_pack_index_predicts_where_append_lands() {
        let cap = SEGMENT_SIZE * 2;
        let mut set = PackSet::with_cap(cap);
        assert_eq!(set.next_pack_index(100), 0);
        set.append(&vec![1u8; (cap - 100) as usize]);
        assert_eq!(set.next_pack_index(50), 0, "still fits");
        assert_eq!(set.next_pack_index(200), 1, "would roll over");
        assert_eq!(set.append(&[2u8; 200]).pack_index, 1);
    }

    #[test]
    fn an_empty_set_still_finishes_to_one_empty_pack() {
        assert_eq!(PackSet::new().finish().len(), 1);
    }

    #[test]
    fn next_pow2_is_correct() {
        assert_eq!(next_pow2(1), 1);
        assert_eq!(next_pow2(2), 2);
        assert_eq!(next_pow2(3), 4);
        assert_eq!(next_pow2(1024), 1024);
        assert_eq!(next_pow2(1025), 2048);
    }
}
