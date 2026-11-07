//! Pending data: what apps have saved that is not yet part of a Commit (SPEC §5.5,
//! ADR-0005).
//!
//! A file's [`Content`] is its committed Chunk list (the base) with the Pending bytes
//! written over it (the [`Overlay`]). Pending bytes are held only in RAM, and only sealed
//! under the process's [`PendingKey`]; they are opened only to serve a read or to cut
//! them into Chunks for a Commit.
//!
//! Every Pending piece remembers the change generation that wrote it. When a Commit lands,
//! the pieces it carried are dropped and the file's base becomes the Commit's Chunk list,
//! while pieces written after the Commit started stay Pending for the next one.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::crypto::PendingKey;
use crate::error::{Error, Result};
use crate::manifest::FileNode;
use crate::storage::TxSeq;

/// A file's committed content: its Chunk list and the Pack it was read from, which the
/// list's Pack-relative references count from.
#[derive(Debug, Clone)]
pub(crate) struct Base {
    pub(crate) node: Arc<FileNode>,
    pub(crate) holder: TxSeq,
}

/// What a file holds: the committed base, cut short at `base_len`, with Pending bytes
/// over it. Bytes below `size` that neither covers read as zeros.
#[derive(Debug, Clone, Default)]
pub(crate) struct Content {
    /// The committed content, if the file has been committed.
    pub(crate) base: Option<Base>,
    /// Base bytes from here on were cut off by a truncation and read as zeros.
    pub(crate) base_len: u64,
    /// The file's size.
    pub(crate) size: u64,
    /// Pending bytes written over the base.
    pub(crate) overlay: Overlay,
}

impl Content {
    /// The content of a committed file with nothing Pending.
    pub(crate) fn committed(base: Base) -> Self {
        let size = base.node.size;
        Self {
            base: Some(base),
            base_len: size,
            size,
            overlay: Overlay::default(),
        }
    }

    /// The same content with only the Pending pieces that overlap `[start, end)`, which is
    /// all a read of that range needs.
    pub(crate) fn slice(&self, start: u64, end: u64) -> Self {
        Self {
            base: self.base.clone(),
            base_len: self.base_len,
            size: self.size,
            overlay: self.overlay.slice(start, end),
        }
    }
}

/// Pending bytes of one file, as sealed pieces keyed by file offset. Pieces never
/// overlap.
#[derive(Debug, Clone, Default)]
pub(crate) struct Overlay {
    pieces: BTreeMap<u64, Piece>,
    /// The plaintext bytes the pieces hold.
    bytes: u64,
}

/// One run of Pending bytes, sealed.
#[derive(Debug, Clone)]
struct Piece {
    len: u64,
    sealed: Arc<Vec<u8>>,
    /// The change generation that wrote these bytes.
    generation: u64,
}

/// A run of a range: Pending bytes, or a gap the overlay does not cover.
#[derive(Debug)]
pub(crate) enum Span {
    Data(Vec<u8>),
    Gap { start: u64, end: u64 },
}

/// Bytes sealed for an [`Overlay`] outside its owner's lock, so a write does its
/// encryption before it takes the lock.
pub(crate) struct Sealed {
    len: u64,
    sealed: Arc<Vec<u8>>,
}

impl Sealed {
    /// Seals `data` under `key`.
    pub(crate) fn new(key: &PendingKey, data: &[u8]) -> Result<Self> {
        Ok(Self {
            len: data.len() as u64,
            sealed: Arc::new(key.seal(data)?),
        })
    }
}

impl Overlay {
    /// The Pending plaintext bytes held.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Records `data`, written at `offset` by change `generation`, over whatever Pending bytes it
    /// overlaps.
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

    /// Drops every Pending byte at or after `len`.
    pub(crate) fn truncate(&mut self, key: &PendingKey, len: u64) -> Result<()> {
        self.cut_out(key, len, u64::MAX)
    }

    /// Whether any Pending byte lies in `[start, end)`.
    pub(crate) fn overlaps(&self, start: u64, end: u64) -> bool {
        self.overlapping(start, end).next().is_some()
    }

    /// Keeps only the pieces written by changes after `generation`, and returns how many bytes
    /// that dropped.
    pub(crate) fn keep_newer_than(&mut self, generation: u64) -> u64 {
        let before = self.bytes;
        self.pieces.retain(|_, piece| piece.generation > generation);
        self.bytes = self.pieces.values().map(|p| p.len).sum();
        before - self.bytes
    }

    /// `[start, end)` split into Pending bytes and gaps, in order.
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

    /// The pieces that overlap `[start, end)`, as a smaller overlay.
    fn slice(&self, start: u64, end: u64) -> Self {
        let pieces: BTreeMap<u64, Piece> = self
            .overlapping(start, end)
            .map(|(at, piece)| (at, piece.clone()))
            .collect();
        let bytes = pieces.values().map(|p| p.len).sum();
        Self { pieces, bytes }
    }

    /// The pieces that overlap `[start, end)`, in offset order.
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

    /// Removes the Pending bytes in `[start, end)`. A piece that reaches outside the range
    /// keeps its outside part, sealed afresh, with its own generation. Nothing changes if
    /// that fails.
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
