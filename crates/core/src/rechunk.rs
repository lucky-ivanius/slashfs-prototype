//! Cutting a changed file into Chunks for a Commit (SPEC §5.2, §5.5).
//!
//! A Commit keeps every committed Chunk whose bytes did not change and cuts only the rest
//! of the file into new Chunks, with the same FastCDC sizes as a whole file. So editing
//! part of a large file reads and uploads only the Chunks around the edit.
//!
//! The parts of the file not covered by a kept Chunk are its gaps. Each gap is cut on its
//! own, one Chunk at a time, from a window of at most [`MAX_SIZE`] bytes. FastCDC decides
//! a cut from the bytes after the Chunk's start and from how many bytes remain, capped at
//! the maximum Chunk size, so cutting a gap one window at a time gives the same Chunks as
//! cutting it in one go. A new file is one gap, and is cut exactly as [`chunk_file`]
//! would cut it.
//!
//! [`chunk_file`]: crate::chunk::chunk_file

use crate::chunk::{AVG_SIZE, MAX_SIZE, MIN_SIZE};
use crate::crypto::ChunkId;
use crate::error::{Error, Result};
use crate::manifest::Location;

/// A committed Chunk of the file, where it starts in the file, and whether its bytes are
/// unchanged so it can be kept.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OldChunk {
    pub(crate) id: ChunkId,
    pub(crate) start: u64,
    pub(crate) plain_len: u64,
    pub(crate) at: Location,
    pub(crate) keep: bool,
}

impl OldChunk {
    pub(crate) fn end(&self) -> u64 {
        self.start + self.plain_len
    }
}

/// One Chunk of the new file, in order.
pub(crate) enum Cut<'a> {
    /// A committed Chunk, kept as it is.
    Keep(&'a OldChunk),
    /// New Chunk plaintext.
    New(&'a [u8]),
}

/// Cuts a file of `size` bytes into Chunks, keeping the `old` Chunks marked `keep`, and
/// hands each Chunk to `sink` in file order. `read(offset, len)` returns exactly `len`
/// bytes of the new file's content.
///
/// # Errors
///
/// Returns whatever `read` or `sink` returns, or [`Error::Internal`] if `read` returns
/// the wrong number of bytes or the kept Chunks overlap.
pub(crate) fn rechunk(
    old: &[OldChunk],
    size: u64,
    read: impl FnMut(u64, u64) -> Result<Vec<u8>>,
    mut sink: impl FnMut(Cut<'_>) -> Result<()>,
) -> Result<()> {
    let mut window = Window {
        read,
        start: 0,
        bytes: Vec::new(),
    };
    let mut pos = 0;
    for chunk in old.iter().filter(|c| c.keep) {
        if chunk.start < pos || chunk.end() > size {
            return Err(Error::Internal("kept Chunks overlap or pass the end"));
        }
        cut_gap(&mut window, pos, chunk.start, &mut sink)?;
        sink(Cut::Keep(chunk))?;
        pos = chunk.end();
    }
    cut_gap(&mut window, pos, size, &mut sink)
}

/// Cuts `[pos, end)` into new Chunks.
fn cut_gap<R: FnMut(u64, u64) -> Result<Vec<u8>>>(
    window: &mut Window<R>,
    mut pos: u64,
    end: u64,
    sink: &mut impl FnMut(Cut<'_>) -> Result<()>,
) -> Result<()> {
    while pos < end {
        let len = (end - pos).min(u64::from(MAX_SIZE));
        let bytes = window.get(pos, len)?;
        let cut = first_cut(bytes);
        sink(Cut::New(&bytes[..cut]))?;
        pos += cut as u64;
    }
    Ok(())
}

/// The length of the first Chunk FastCDC cuts from `bytes`.
fn first_cut(bytes: &[u8]) -> usize {
    fastcdc::v2020::FastCDC::new(bytes, MIN_SIZE, AVG_SIZE, MAX_SIZE)
        .next()
        .map_or(bytes.len(), |chunk| chunk.length)
}

/// The bytes being cut, read ahead once and kept until they are cut, so each byte is read
/// once however the cuts fall.
struct Window<R> {
    read: R,
    start: u64,
    bytes: Vec<u8>,
}

impl<R: FnMut(u64, u64) -> Result<Vec<u8>>> Window<R> {
    /// The `len` bytes from `pos`.
    fn get(&mut self, pos: u64, len: u64) -> Result<&[u8]> {
        let held_end = self.start + self.bytes.len() as u64;
        if pos < self.start || pos > held_end {
            self.bytes.clear();
        } else {
            self.bytes.drain(..(pos - self.start) as usize);
        }
        self.start = pos;
        let held = self.bytes.len() as u64;
        if held < len {
            let more = (self.read)(pos + held, len - held)?;
            if more.len() as u64 != len - held {
                return Err(Error::Internal("a content read returned the wrong length"));
            }
            self.bytes.extend_from_slice(&more);
        }
        Ok(&self.bytes[..len as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::chunk_file;
    use crate::storage::TxSeq;

    fn pseudo_random(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xff) as u8
            })
            .collect()
    }

    /// Cuts `content` with the `old` Chunks, returning each Chunk as `Ok(start)` when kept
    /// or `Err(bytes)` when new.
    fn cut(old: &[OldChunk], content: &[u8]) -> Vec<std::result::Result<u64, Vec<u8>>> {
        let mut out = Vec::new();
        rechunk(
            old,
            content.len() as u64,
            |offset, len| Ok(content[offset as usize..(offset + len) as usize].to_vec()),
            |c| {
                out.push(match c {
                    Cut::Keep(old) => Ok(old.start),
                    Cut::New(bytes) => Err(bytes.to_vec()),
                });
                Ok(())
            },
        )
        .unwrap();
        out
    }

    fn old_chunks(content: &[u8]) -> Vec<OldChunk> {
        chunk_file(content)
            .iter()
            .map(|c| OldChunk {
                id: ChunkId::from_bytes([0; 32]),
                start: c.offset,
                plain_len: c.data.len() as u64,
                at: Location {
                    tx_seq: TxSeq(0),
                    offset: 0,
                    length: 0,
                },
                keep: true,
            })
            .collect()
    }

    #[test]
    fn a_new_file_is_cut_exactly_as_chunk_file_cuts_it() {
        let content = pseudo_random(7, 9 * 1024 * 1024 + 123);
        let whole: Vec<Vec<u8>> = chunk_file(&content)
            .iter()
            .map(|c| c.data.to_vec())
            .collect();
        assert!(whole.len() > 2);

        let cuts: Vec<Vec<u8>> = cut(&[], &content)
            .into_iter()
            .map(|c| c.unwrap_err())
            .collect();

        assert_eq!(cuts, whole);
    }

    #[test]
    fn only_the_gaps_between_kept_chunks_are_cut_and_the_file_reassembles() {
        let content = pseudo_random(9, 12 * 1024 * 1024);
        let mut old = old_chunks(&content);
        assert!(old.len() > 4);
        old[2].keep = false;
        let kept: Vec<u64> = old.iter().filter(|c| c.keep).map(|c| c.start).collect();

        let cuts = cut(&old, &content);

        let starts: Vec<u64> = cuts.iter().filter_map(|c| c.clone().ok()).collect();
        assert_eq!(starts, kept);
        let mut rebuilt = Vec::new();
        for c in &cuts {
            match c {
                Ok(start) => {
                    let o = old.iter().find(|o| o.start == *start).unwrap();
                    rebuilt.extend_from_slice(&content[o.start as usize..o.end() as usize]);
                }
                Err(bytes) => rebuilt.extend_from_slice(bytes),
            }
        }
        assert_eq!(rebuilt, content);
    }
}
