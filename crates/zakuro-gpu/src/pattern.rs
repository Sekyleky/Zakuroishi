const BLOCK: usize = 48;

const GROUP: usize = 64;

fn block(pattern: &[u8]) -> [u8; BLOCK] {
    debug_assert!(!pattern.is_empty() && BLOCK.is_multiple_of(pattern.len()));
    std::array::from_fn(|i| pattern[i % pattern.len()])
}

const SPAN: usize = BLOCK * GROUP;

fn span(pattern: &[u8]) -> [u8; SPAN] {
    let block = block(pattern);
    let mut span = [0u8; SPAN];
    for chunk in span.as_chunks_mut::<BLOCK>().0 {
        *chunk = block;
    }
    span
}

#[cfg(any(test, feature = "vulkan"))]
pub(crate) fn holds(bytes: &[u8], pattern: &[u8]) -> bool {
    let span = span(pattern);
    bytes.chunks(SPAN).all(|chunk| *chunk == span[..chunk.len()])
}

pub(crate) fn fill(bytes: &mut [u8], pattern: &[u8]) {
    let span = span(pattern);
    for chunk in bytes.chunks_mut(SPAN) {
        let span = &span[..chunk.len()];
        if *chunk != *span {
            chunk.copy_from_slice(span);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repeated(pattern: &[u8], len: usize) -> Vec<u8> {
        (0..len).map(|i| pattern[i % pattern.len()]).collect()
    }

    #[test]
    fn a_byte_off_the_pattern_anywhere_is_seen_and_filled() {
        let lengths = [0, 1, 47, 48, 49, 48 * GROUP - 1, 48 * GROUP, 48 * GROUP + 1, 48 * GROUP * 3 + 29];
        for pattern in [&[0x00, 0x24, 0x24, 0x24][..], &[0x11, 0x22, 0x33], &[0xAB, 0xCD], &[0, 0, 0, 0]] {
            for len in lengths {
                let expected = repeated(pattern, len);
                assert!(holds(&expected, pattern), "{pattern:?} over {len}");
                let mut bytes = expected.clone();
                fill(&mut bytes, pattern);
                assert_eq!(bytes, expected);
                let places = [0, 1, len / 2, len.saturating_sub(48), len.saturating_sub(2), len.saturating_sub(1)];
                for at in places.into_iter().filter(|&at| at < len) {
                    let mut bytes = expected.clone();
                    bytes[at] ^= 0x40;
                    assert!(!holds(&bytes, pattern), "{pattern:?} over {len}, changed at {at}");
                    fill(&mut bytes, pattern);
                    assert_eq!(bytes, expected, "{pattern:?} over {len}, changed at {at}");
                }
                let mut bytes: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
                fill(&mut bytes, pattern);
                assert_eq!(bytes, expected);
            }
        }
    }

    #[test]
    fn the_pattern_starts_at_the_first_byte() {
        let bytes = repeated(&[1, 2, 3, 4], 4096);
        assert!(holds(&bytes[4..], &[1, 2, 3, 4]));
        assert!(!holds(&bytes[1..], &[1, 2, 3, 4]));
        assert!(holds(&bytes[1..], &[2, 3, 4, 1]));
        assert!(!holds(&bytes, &[1, 2]));
    }
}
