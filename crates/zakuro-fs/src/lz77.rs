//! backwards LZSS ("BLZ") decompression, used by the CTR SDK for ExeFS .code
//! when the exheader sets the CompressExefsCode flag.

use crate::FsError;

/// the most a .code can decompress to: a New 3DS has 256 MiB of memory in all,
/// and the code has to fit in it. the footer alone could ask for 4 GiB.
const MOST_CODE: usize = 256 << 20;

/// reads the footer to work out how big the decompressed image is.
pub fn decompressed_size(compressed: &[u8]) -> Result<usize, FsError> {
    if compressed.len() < 8 {
        return Err(FsError::BadLz77("buffer shorter than the footer"));
    }
    let add_size = read_u32(compressed, compressed.len() - 4) as usize;
    compressed
        .len()
        .checked_add(add_size)
        .filter(|&size| size <= MOST_CODE)
        .ok_or(FsError::BadLz77("decompresses to more than the console's memory"))
}

/// decompresses a BLZ stream.
pub fn decompress(compressed: &[u8]) -> Result<Vec<u8>, FsError> {
    let out_size = decompressed_size(compressed)?;
    let compressed_size = compressed.len();

    let footer = read_u32(compressed, compressed_size - 8);
    // high byte, how many bytes at the end are footer + padding.
    let footer_size = ((footer >> 24) & 0xFF) as usize;
    // low 24 bits, distance from the end back to where the payload starts.
    let payload_span = (footer & 0x00FF_FFFF) as usize;

    if footer_size > compressed_size || payload_span > compressed_size {
        return Err(FsError::BadLz77("footer points outside the buffer"));
    }

    let mut out = vec![0u8; out_size];
    out[..compressed_size].copy_from_slice(compressed);

    // index walks backwards through the compressed bytes, out_pos walks
    // backwards through the destination.
    let mut index = compressed_size - footer_size;
    let stop_index = compressed_size - payload_span;
    let mut out_pos = out_size;

    while index > stop_index {
        index -= 1;
        let mut control = compressed[index];

        for _ in 0..8 {
            if index <= stop_index || index == 0 || out_pos == 0 {
                break;
            }

            if control & 0x80 != 0 {
                if index < 2 {
                    return Err(FsError::BadLz77("back-reference truncated"));
                }
                index -= 2;
                let raw = u16::from_le_bytes([compressed[index], compressed[index + 1]]) as usize;
                let run_len = ((raw >> 12) & 0xF) + 3;
                // the stored offset is relative to the current output cursor,
                // biased by 2 because a run is never shorter than that.
                let run_off = (raw & 0x0FFF) + 2;

                if out_pos < run_len {
                    return Err(FsError::BadLz77("run underflows the output"));
                }
                // the first byte copied is the furthest in, the others follow
                let mut src = out_pos + run_off;
                if src >= out_size {
                    return Err(FsError::BadLz77("run reads past the output"));
                }
                if run_len <= run_off + 1 {
                    // apart from what it writes, so all at once
                    out.copy_within(src + 1 - run_len..src + 1, out_pos - run_len);
                    out_pos -= run_len;
                } else {
                    for _ in 0..run_len {
                        out_pos -= 1;
                        out[out_pos] = out[src];
                        src -= 1;
                    }
                }
            } else {
                index -= 1;
                out_pos -= 1;
                out[out_pos] = compressed[index];
            }
            control <<= 1;
        }
    }

    Ok(out)
}

#[inline]
fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a stream of literals and runs as `text`'s tokens fall, and what it
    /// decompresses to, built from the back.
    fn stream(tokens: usize) -> (Vec<u8>, Vec<u8>) {
        let (mut back, mut out) = (Vec::new(), Vec::new()); // both last byte first
        let mut seed = 0x9E37_79B9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..tokens / 8 {
            let at = back.len();
            back.push(0);
            for bit in 0..8 {
                if out.len() > 4200 && next() % 2 == 0 {
                    let (len, off) = (3 + next() as usize % 16, 2 + if next() % 4 == 0 { next() as usize % 16 } else { next() as usize % 4096 });
                    let raw = ((len - 3) << 12 | (off - 2)) as u16;
                    back[at] |= 0x80 >> bit;
                    back.extend(raw.to_le_bytes().into_iter().rev());
                    for _ in 0..len {
                        // out[src] with src = out_pos + off is off bytes behind the last written
                        let byte = out[out.len() - 1 - off];
                        out.push(byte);
                    }
                } else {
                    let byte = next() as u8;
                    back.push(byte);
                    out.push(byte);
                }
            }
        }
        back.reverse();
        out.reverse();
        let span = back.len() + 8;
        back.extend_from_slice(&(8u32 << 24 | span as u32).to_le_bytes());
        back.extend_from_slice(&((out.len() - back.len() - 4) as u32).to_le_bytes());
        (back, out)
    }

    #[test]
    fn an_oversized_output_is_turned_down() {
        for add in [u32::MAX, MOST_CODE as u32 - 7] {
            let footer = [(8u32 << 24 | 8).to_le_bytes(), add.to_le_bytes()].concat();
            assert!(matches!(decompress(&footer), Err(FsError::BadLz77(_))), "{add}");
        }
        assert_eq!(decompressed_size(&[0; 8]).unwrap(), 8);
    }

    #[test]
    fn runs_near_and_far_decompress() {
        let (compressed, expected) = stream(200_000);
        let out = decompress(&compressed).unwrap();
        assert!(out[out.len() - expected.len()..] == expected[..]);
    }

    /// cargo test --release -p zakuro-fs --lib code_decompress_speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn code_decompress_speed() {
        let (compressed, _) = stream(1_200_000);
        let start = std::time::Instant::now();
        let mut length = 0;
        for _ in 0..10 {
            length = decompress(std::hint::black_box(&compressed)).unwrap().len();
        }
        eprintln!("decompress {:.1} MB to {:.1} MB: {:.2} ms", compressed.len() as f64 / 1e6, length as f64 / 1e6, start.elapsed().as_secs_f64() * 100.0);
    }
}
