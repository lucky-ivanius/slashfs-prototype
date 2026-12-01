use std::collections::BTreeMap;
use std::sync::Arc;

use crate::crypto::PendingKey;
use crate::error::{Error, Result};
use crate::manifest::FileNode;
use crate::storage::TxSeq;

#[derive(Debug, Clone)]
pub(crate) struct Base {
    pub(crate) node: Arc<FileNode>,
    pub(crate) holder: TxSeq,
}

/// A file's committed base, cut short at `base_len`, with Pending bytes over it. Bytes below
/// `size` that neither covers read as zeros
#[derive(Debug, Clone, Default)]
pub(crate) struct Content {
    pub(crate) base: Option<Base>,
    pub(crate) base_len: u64,
    pub(crate) size: u64,
    pub(crate) overlay: Overlay,
}

impl Content {
    pub(crate) fn committed(base: Base) -> Self {
        let size = base.node.size;
        Self {
            base: Some(base),
            base_len: size,
            size,
            overlay: Overlay::default(),
        }
    }

    pub(crate) fn slice(&self, start: u64, end: u64) -> Self {
        Self {
            base: self.base.clone(),
            base_len: self.base_len,
            size: self.size,
            overlay: self.overlay.slice(start, end),
        }
    }
}

/// One file's Pending bytes, sealed under the [`PendingKey`] in pieces keyed by offset. Pieces
/// never overlap
#[derive(Debug, Clone, Default)]
pub(crate) struct Overlay {
    pieces: BTreeMap<u64, Piece>,
    bytes: u64,
}

#[derive(Debug, Clone)]
struct Piece {
    len: u64,
    sealed: Arc<Vec<u8>>,
    generation: u64,
}

#[derive(Debug)]
pub(crate) enum Span {
    Data(Vec<u8>),
    Gap { start: u64, end: u64 },
}

/// Bytes sealed before the owner's lock is taken, so a write encrypts outside the lock
pub(crate) struct Sealed {
    len: u64,
    sealed: Arc<Vec<u8>>,
}

impl Sealed {
    pub(crate) fn new(key: &PendingKey, data: &[u8]) -> Result<Self> {
        Ok(Self {
            len: data.len() as u64,
            sealed: Arc::new(key.seal(data)?),
        })
    }
}

impl Overlay {
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn write(
        &mut self,
        key: &PendingKey,
        offset: u64,
        data: Sealed,
        generation: u64,
    ) -> Result<()> {
        if data.len == 0 {
            return Ok(());
        }
        let end = offset.checked_add(data.len).ok_or(Error::TooLarge)?;
        self.cut_out(key, offset, end)?;
        self.bytes += data.len;
        self.pieces.insert(
            offset,
            Piece {
                len: data.len,
                sealed: data.sealed,
                generation,
            },
        );
        Ok(())
    }

    pub(crate) fn truncate(&mut self, key: &PendingKey, len: u64) -> Result<()> {
        self.cut_out(key, len, u64::MAX)
    }

    pub(crate) fn overlaps(&self, start: u64, end: u64) -> bool {
        self.overlapping(start, end).next().is_some()
    }

    /// Drops the pieces written by changes up to `generation`. Returns the bytes dropped
    pub(crate) fn keep_newer_than(&mut self, generation: u64) -> u64 {
        let before = self.bytes;
        self.pieces.retain(|_, piece| piece.generation > generation);
        self.bytes = self.pieces.values().map(|p| p.len).sum();
        before - self.bytes
    }

    pub(crate) fn read(&self, key: &PendingKey, start: u64, end: u64) -> Result<Vec<Span>> {
        let mut spans = Vec::new();
        let mut pos = start;
        for (piece_start, piece) in self.overlapping(start, end) {
            if piece_start > pos {
                spans.push(Span::Gap {
                    start: pos,
                    end: piece_start,
                });
            }
            let plain = key.open(&piece.sealed)?;
            let from = pos.max(piece_start) - piece_start;
            let to = end.min(piece_start + piece.len) - piece_start;
            spans.push(Span::Data(plain[from as usize..to as usize].to_vec()));
            pos = piece_start + to;
        }
        if pos < end {
            spans.push(Span::Gap { start: pos, end });
        }
        Ok(spans)
    }

    fn slice(&self, start: u64, end: u64) -> Self {
        let pieces: BTreeMap<u64, Piece> = self
            .overlapping(start, end)
            .map(|(at, piece)| (at, piece.clone()))
            .collect();
        let bytes = pieces.values().map(|p| p.len).sum();
        Self { pieces, bytes }
    }

    fn overlapping(&self, start: u64, end: u64) -> impl Iterator<Item = (u64, &Piece)> {
        let before = self
            .pieces
            .range(..start)
            .next_back()
            .filter(|(at, piece)| **at + piece.len > start);
        before
            .into_iter()
            .chain(self.pieces.range(start..end))
            .map(|(at, piece)| (*at, piece))
    }

    /// Removes the Pending bytes in `[start, end)`. A piece reaching outside keeps its outside
    /// part, sealed again, and nothing changes if that fails
    fn cut_out(&mut self, key: &PendingKey, start: u64, end: u64) -> Result<()> {
        let mut hit = Vec::new();
        let mut kept = Vec::new();
        for (at, piece) in self.overlapping(start, end) {
            hit.push(at);
            let piece_end = at + piece.len;
            if at >= start && piece_end <= end {
                continue;
            }
            let plain = key.open(&piece.sealed)?;
            if at < start {
                kept.push((
                    at,
                    Sealed::new(key, &plain[..(start - at) as usize])?,
                    piece.generation,
                ));
            }
            if piece_end > end {
                kept.push((
                    end,
                    Sealed::new(key, &plain[(end - at) as usize..])?,
                    piece.generation,
                ));
            }
        }
        for at in hit {
            if let Some(piece) = self.pieces.remove(&at) {
                self.bytes -= piece.len;
            }
        }
        for (at, sealed, generation) in kept {
            self.bytes += sealed.len;
            self.pieces.insert(
                at,
                Piece {
                    len: sealed.len,
                    sealed: sealed.sealed,
                    generation,
                },
            );
        }
        Ok(())
    }
}
