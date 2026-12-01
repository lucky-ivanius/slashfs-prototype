pub const MIN_SIZE: u32 = 256 * 1024;
pub const AVG_SIZE: u32 = 1024 * 1024;
pub const MAX_SIZE: u32 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainChunk<'a> {
    pub offset: u64,
    pub data: &'a [u8],
}

/// Cuts `content` into FastCDC Chunks, deterministically. The Chunks borrow from `content` and
/// concatenate back to it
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
