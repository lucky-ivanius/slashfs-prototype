//! FastCDC content-defined chunking (SPEC §5.2).
//!
//! File content is cut into Chunks with FastCDC at the SPEC §6 sizes: minimum
//! 256 KiB, average 1 MiB, maximum 4 MiB. Content-defined boundaries mean an edit near
//! the start of a file reshuffles only the Chunks around the edit, not every Chunk after
//! it, so dedup (ADR-0002) stays effective across edits.

/// FastCDC minimum Chunk size: 256 KiB (SPEC §6).
pub const MIN_SIZE: u32 = 256 * 1024;
/// FastCDC average (target) Chunk size: 1 MiB (SPEC §6).
pub const AVG_SIZE: u32 = 1024 * 1024;
/// FastCDC maximum Chunk size: 4 MiB (SPEC §6).
pub const MAX_SIZE: u32 = 4 * 1024 * 1024;

/// A plaintext Chunk cut from a file: its byte offset within the file and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainChunk<'a> {
    /// The Chunk's offset within the source file.
    pub offset: u64,
    /// The Chunk's plaintext bytes, borrowed from the source.
    pub data: &'a [u8],
}

/// Cuts `content` into Chunks at the SPEC §6 FastCDC sizes.
///
/// The returned Chunks borrow from `content` and, concatenated in order, reconstruct it
/// exactly. An empty input yields no Chunks.
#[must_use]
pub fn chunk_file(content: &[u8]) -> Vec<PlainChunk<'_>> {
    if content.is_empty() {
        return Vec::new();
    }
    fastcdc::v2020::FastCDC::new(content, MIN_SIZE, AVG_SIZE, MAX_SIZE)
        .map(|entry| PlainChunk {
            offset: entry.offset as u64,
            data: &content[entry.offset..entry.offset + entry.length],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_yields_no_chunks() {
        assert!(chunk_file(&[]).is_empty());
    }

    #[test]
    fn a_small_file_is_a_single_chunk() {
        let content = vec![7u8; 1000];
        let chunks = chunk_file(&content);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].offset, 0);
        assert_eq!(chunks[0].data, &content[..]);
    }

    #[test]
    fn chunks_concatenate_back_to_the_original() {
        // 20 MiB of pseudo-random bytes so FastCDC finds several cut points.
        let content = pseudo_random(20 * 1024 * 1024);
        let chunks = chunk_file(&content);
        assert!(chunks.len() > 1, "large random input should split");

        let mut reassembled = Vec::with_capacity(content.len());
        let mut expected_offset = 0u64;
        for c in &chunks {
            assert_eq!(c.offset, expected_offset, "chunks must be contiguous");
            reassembled.extend_from_slice(c.data);
            expected_offset += c.data.len() as u64;
        }
        assert_eq!(reassembled, content);
    }

    #[test]
    fn chunk_sizes_respect_the_min_and_max_bounds() {
        let content = pseudo_random(20 * 1024 * 1024);
        let chunks = chunk_file(&content);
        for (i, c) in chunks.iter().enumerate() {
            let len = c.data.len() as u32;
            assert!(len <= MAX_SIZE, "chunk {i} over max: {len}");
            // Every chunk but the last must be at least the minimum size.
            if i + 1 < chunks.len() {
                assert!(len >= MIN_SIZE, "chunk {i} under min: {len}");
            }
        }
    }

    #[test]
    fn chunking_is_deterministic() {
        let content = pseudo_random(8 * 1024 * 1024);
        let first = chunk_file(&content);
        let second = chunk_file(&content);
        assert_eq!(first, second);
    }

    /// A cheap deterministic pseudo-random byte stream for tests (no crate needed).
    fn pseudo_random(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.push((state & 0xff) as u8);
        }
        out
    }
}
