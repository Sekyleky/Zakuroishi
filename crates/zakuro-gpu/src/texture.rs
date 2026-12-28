use crate::format::morton_offset;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    Rgba8,
    Rgb8,
    Rgba5551,
    Rgb565,
    Rgba4,
    La8,
    Hilo8,
    L8,
    A8,
    La4,
    L4,
    A4,
    Etc1,
    Etc1A4,
    Unknown(u32),
}

impl TextureFormat {
    pub fn from_raw(value: u32) -> TextureFormat {
        match value {
            0 => TextureFormat::Rgba8,
            1 => TextureFormat::Rgb8,
            2 => TextureFormat::Rgba5551,
            3 => TextureFormat::Rgb565,
            4 => TextureFormat::Rgba4,
            5 => TextureFormat::La8,
            6 => TextureFormat::Hilo8,
            7 => TextureFormat::L8,
            8 => TextureFormat::A8,
            9 => TextureFormat::La4,
            10 => TextureFormat::L4,
            11 => TextureFormat::A4,
            12 => TextureFormat::Etc1,
            13 => TextureFormat::Etc1A4,
            other => TextureFormat::Unknown(other),
        }
    }

    pub fn bits_per_pixel(self) -> u32 {
        match self {
            TextureFormat::Rgba8 => 32,
            TextureFormat::Rgb8 => 24,
            TextureFormat::Rgba5551
            | TextureFormat::Rgb565
            | TextureFormat::Rgba4
            | TextureFormat::La8
            | TextureFormat::Hilo8 => 16,
            TextureFormat::L8 | TextureFormat::A8 | TextureFormat::La4 => 8,
            TextureFormat::L4 | TextureFormat::A4 => 4,
            TextureFormat::Etc1 => 4,
            TextureFormat::Etc1A4 => 8,
            TextureFormat::Unknown(_) => 32,
        }
    }
}

pub fn sample_texel(data: &[u8], format: TextureFormat, width: u32, x: u32, y: u32) -> [u8; 4] {
    match format {
        TextureFormat::Etc1 | TextureFormat::Etc1A4 => sample_etc1(data, format, width, x, y),
        _ => sample_uncompressed(data, format, width, x, y),
    }
}

fn sample_uncompressed(
    data: &[u8],
    format: TextureFormat,
    width: u32,
    x: u32,
    y: u32,
) -> [u8; 4] {
    let bits = format.bits_per_pixel();
    if bits >= 8 {
        let bytes = (bits / 8) as usize;
        let offset = morton_offset(x, y, width, bytes as u32) as usize;
        let Some(bytes_slice) = data.get(offset..offset + bytes) else {
            return [0, 0, 0, 0];
        };
        decode_bytes(format, bytes_slice)
    } else {
        let bit_offset = morton_offset(x, y, width, bits) ;
        let byte_index = (bit_offset / 8) as usize;
        let Some(&byte) = data.get(byte_index) else {
            return [0, 0, 0, 0];
        };
        let nibble = if bit_offset.is_multiple_of(8) {
            byte & 0xF
        } else {
            byte >> 4
        };
        decode_nibble(format, nibble)
    }
}

pub fn decode_texture(data: &[u8], format: TextureFormat, width: u32, height: u32) -> Option<Vec<[u8; 4]>> {
    use TextureFormat::*;
    if width % 8 != 0 || height % 8 != 0 || width == 0 || height == 0 {
        return None;
    }
    match format {
        Rgba8 => Some(decode_tiles::<4>(data, width, height, |b| decode_bytes(Rgba8, b))),
        Rgb8 => Some(decode_tiles::<3>(data, width, height, |b| [b[2], b[1], b[0], 0xFF])),
        Rgba5551 => Some(decode_tiles::<2>(data, width, height, |b| decode_bytes(Rgba5551, b))),
        Rgb565 => Some(decode_tiles::<2>(data, width, height, |b| decode_bytes(Rgb565, b))),
        Rgba4 => Some(decode_tiles::<2>(data, width, height, |b| decode_bytes(Rgba4, b))),
        La8 => Some(decode_tiles::<2>(data, width, height, |b| decode_bytes(La8, b))),
        Hilo8 => Some(decode_tiles::<2>(data, width, height, |b| decode_bytes(Hilo8, b))),
        L8 => Some(decode_tiles::<1>(data, width, height, |b| decode_bytes(L8, b))),
        A8 => Some(decode_tiles::<1>(data, width, height, |b| decode_bytes(A8, b))),
        La4 => Some(decode_tiles::<1>(data, width, height, |b| decode_bytes(La4, b))),
        L4 | A4 => {
            let (w, h) = (width as usize, height as usize);
            let mut out = vec![[0u8; 4]; w * h];
            let offsets = tile_offsets(w);
            for (tile, bytes) in data.chunks(32).take(w * h / 64).enumerate() {
                let origin = tile_origin(tile, w);
                for (pair, &byte) in offsets.chunks_exact(2).zip(bytes) {
                    out[origin + pair[0]] = decode_nibble(format, byte & 0xF);
                    out[origin + pair[1]] = decode_nibble(format, byte >> 4);
                }
            }
            Some(out)
        }
        Etc1 | Etc1A4 | Unknown(_) => None,
    }
}

fn tile_offsets(width: usize) -> [usize; 64] {
    let mut offsets = [0usize; 64];
    for y in 0..8 {
        for x in 0..8 {
            offsets[morton_offset(x, y, 8, 1) as usize] = x as usize + width * y as usize;
        }
    }
    offsets
}

fn tile_origin(tile: usize, width: usize) -> usize {
    let tiles_per_row = width / 8;
    tile / tiles_per_row * 8 * width + tile % tiles_per_row * 8
}

fn decode_tiles<const BYTES: usize>(data: &[u8], width: u32, height: u32, decode: impl Fn(&[u8]) -> [u8; 4]) -> Vec<[u8; 4]> {
    const ROWS: [usize; 8] = [0, 2, 8, 10, 32, 34, 40, 42];
    const PAIRS: [usize; 4] = [0, 4, 16, 20];
    let (w, h) = (width as usize, height as usize);
    let mut out = vec![[0u8; 4]; w * h];
    for (tile, bytes) in data.chunks(64 * BYTES).take(w * h / 64).enumerate() {
        let origin = tile_origin(tile, w);
        if bytes.len() == 64 * BYTES {
            for (y, first) in ROWS.into_iter().enumerate() {
                let row: &mut [[u8; 4]; 8] = (&mut out[origin + y * w..][..8]).try_into().unwrap();
                for (texels, at) in row.chunks_exact_mut(2).zip(PAIRS) {
                    let pair = &bytes[(first + at) * BYTES..][..2 * BYTES];
                    texels[0] = decode(&pair[..BYTES]);
                    texels[1] = decode(&pair[BYTES..]);
                }
            }
        } else {
            for (&offset, b) in tile_offsets(w).iter().zip(bytes.chunks_exact(BYTES)) {
                out[origin + offset] = decode(b);
            }
        }
    }
    out
}

fn decode_bytes(format: TextureFormat, b: &[u8]) -> [u8; 4] {
    match format {
        TextureFormat::Rgba8 => [b[3], b[2], b[1], b[0]],
        TextureFormat::Rgb8 => [b[2], b[1], b[0], 0xFF],
        TextureFormat::Rgba5551 => {
            let v = u16::from_le_bytes([b[0], b[1]]);
            [
                expand5(((v >> 11) & 0x1F) as u8),
                expand5(((v >> 6) & 0x1F) as u8),
                expand5(((v >> 1) & 0x1F) as u8),
                if v & 1 != 0 { 0xFF } else { 0 },
            ]
        }
        TextureFormat::Rgb565 => {
            let v = u16::from_le_bytes([b[0], b[1]]);
            [
                expand5(((v >> 11) & 0x1F) as u8),
                expand6(((v >> 5) & 0x3F) as u8),
                expand5((v & 0x1F) as u8),
                0xFF,
            ]
        }
        TextureFormat::Rgba4 => {
            let v = u16::from_le_bytes([b[0], b[1]]);
            [
                expand4(((v >> 12) & 0xF) as u8),
                expand4(((v >> 8) & 0xF) as u8),
                expand4(((v >> 4) & 0xF) as u8),
                expand4((v & 0xF) as u8),
            ]
        }
        TextureFormat::La8 => [b[1], b[1], b[1], b[0]],
        TextureFormat::Hilo8 => [0, b[1], b[0], 0xFF],
        TextureFormat::L8 => [b[0], b[0], b[0], 0xFF],
        TextureFormat::A8 => [0, 0, 0, b[0]],
        TextureFormat::La4 => {
            let l = expand4(b[0] >> 4);
            let a = expand4(b[0] & 0xF);
            [l, l, l, a]
        }
        _ => [0, 0, 0, 0],
    }
}

fn decode_nibble(format: TextureFormat, nibble: u8) -> [u8; 4] {
    match format {
        TextureFormat::L4 => {
            let l = expand4(nibble);
            [l, l, l, 0xFF]
        }
        TextureFormat::A4 => [0, 0, 0, expand4(nibble)],
        _ => [0, 0, 0, 0],
    }
}

const ETC1_MODIFIERS: [[i32; 4]; 8] = [
    [2, 8, -2, -8],
    [5, 17, -5, -17],
    [9, 29, -9, -29],
    [13, 42, -13, -42],
    [18, 60, -18, -60],
    [24, 80, -24, -80],
    [33, 106, -33, -106],
    [47, 183, -47, -183],
];

fn sample_etc1(data: &[u8], format: TextureFormat, width: u32, x: u32, y: u32) -> [u8; 4] {
    let block_size = if format == TextureFormat::Etc1A4 { 16 } else { 8 };
    let tile = (y / 8) * (width / 8).max(1) + x / 8;
    let sub_block = (x % 8) / 4 + 2 * ((y % 8) / 4);
    let block_offset = ((tile * 4 + sub_block) * block_size) as usize;
    let local_x = x % 4;
    let local_y = y % 4;

    let Some(block) = data.get(block_offset..block_offset + block_size as usize) else {
        return [0, 0, 0, 0];
    };

    let (alpha_bits, color_block) = if format == TextureFormat::Etc1A4 {
        (&block[0..8], &block[8..16])
    } else {
        (&[][..], &block[0..8])
    };

    let rgb = decode_etc1_block(color_block, local_x, local_y);
    let alpha = if alpha_bits.is_empty() {
        0xFF
    } else {
        decode_etc1a4_alpha(alpha_bits, local_x, local_y)
    };
    [rgb[0], rgb[1], rgb[2], alpha]
}

pub fn decode_etc1_texture(data: &[u8], format: TextureFormat, width: u32, height: u32) -> Option<Vec<[u8; 4]>> {
    if width % 8 != 0 || height % 8 != 0 || width == 0 || height == 0 {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    Some(match format {
        TextureFormat::Etc1A4 => decode_etc1_tiles::<16>(data, w, h),
        _ => decode_etc1_tiles::<8>(data, w, h),
    })
}

fn decode_etc1_tiles<const BLOCK: usize>(data: &[u8], w: usize, h: usize) -> Vec<[u8; 4]> {
    let mut out = vec![[0u8; 4]; w * h];
    for (tile, blocks) in data.chunks(4 * BLOCK).take(w * h / 64).enumerate() {
        let origin = tile_origin(tile, w);
        for (sub_block, block) in blocks.chunks_exact(BLOCK).enumerate() {
            let corner = origin + sub_block / 2 * 4 * w + sub_block % 2 * 4;
            let alphas = if BLOCK == 16 { u64::from_le_bytes(block[..8].try_into().unwrap()) } else { 0 };
            let word = u64::from_le_bytes(block[BLOCK - 8..].try_into().unwrap());
            let (low, high) = (word as u32, (word >> 32) as u32);
            let colors = etc1_colors(high);
            let second: u32 = if high & 1 != 0 { 0xCCCC } else { 0xFF00 };
            for y in 0..4 {
                let row: &mut [[u8; 4]; 4] = (&mut out[corner + y * w..][..4]).try_into().unwrap();
                *row = std::array::from_fn(|x| {
                    let i = x * 4 + y;
                    let index = ((second >> i) & 1) << 2 | ((low >> (i + 16)) & 1) << 1 | ((low >> i) & 1);
                    let mut texel = colors[(index & 7) as usize];
                    if BLOCK == 16 {
                        texel[3] = expand4(((alphas >> (i * 4)) & 0xF) as u8);
                    }
                    texel
                });
            }
        }
    }
    out
}

const ETC1_OFFSETS: [[[u8; 16]; 2]; 8] = {
    let mut offsets = [[[0u8; 16]; 2]; 8];
    let mut i = 0;
    while i < 8 * 16 {
        let (table, byte) = (i / 16, i % 16);
        if byte % 4 != 3 {
            let delta = ETC1_MODIFIERS[table][byte / 4];
            offsets[table][(delta < 0) as usize][byte] = delta.unsigned_abs() as u8;
        }
        i += 1;
    }
    offsets
};

fn etc1_colors(high: u32) -> [[u8; 4]; 8] {
    let bases = etc1_bases(high);
    let tables = [(high >> 5) & 0x7, (high >> 2) & 0x7];
    let mut colors = [[0u8; 4]; 8];
    for half in 0..2 {
        let [r, g, b] = bases[half];
        let [add, subtract] = &ETC1_OFFSETS[tables[half] as usize];
        let bytes: [u8; 16] = std::array::from_fn(|i| [r, g, b, 0xFF][i % 4].saturating_add(add[i]).saturating_sub(subtract[i]));
        for (color, bytes) in colors[half * 4..][..4].iter_mut().zip(bytes.chunks_exact(4)) {
            color.copy_from_slice(bytes);
        }
    }
    colors
}

fn etc1_bases(high: u32) -> [[u8; 3]; 2] {
    if high & 2 != 0 {
        let r0 = ((high >> 27) & 0x1F) as i32;
        let g0 = ((high >> 19) & 0x1F) as i32;
        let b0 = ((high >> 11) & 0x1F) as i32;
        let dr = sign_extend_3((high >> 24) & 0x7);
        let dg = sign_extend_3((high >> 16) & 0x7);
        let db = sign_extend_3((high >> 8) & 0x7);
        [
            [expand5(r0 as u8), expand5(g0 as u8), expand5(b0 as u8)],
            [
                expand5((r0 + dr).clamp(0, 31) as u8),
                expand5((g0 + dg).clamp(0, 31) as u8),
                expand5((b0 + db).clamp(0, 31) as u8),
            ],
        ]
    } else {
        [
            [expand4(((high >> 28) & 0xF) as u8), expand4(((high >> 20) & 0xF) as u8), expand4(((high >> 12) & 0xF) as u8)],
            [expand4(((high >> 24) & 0xF) as u8), expand4(((high >> 16) & 0xF) as u8), expand4(((high >> 8) & 0xF) as u8)],
        ]
    }
}

fn decode_etc1_block(block: &[u8], x: u32, y: u32) -> [u8; 3] {
    let word = u64::from_le_bytes(block.try_into().unwrap());
    let low = (word & 0xFFFF_FFFF) as u32;
    let high = (word >> 32) as u32;

    let flip = high & 1 != 0;
    let diff = high & 2 != 0;

    let (base0, base1) = if diff {
        let r0 = ((high >> 27) & 0x1F) as i32;
        let g0 = ((high >> 19) & 0x1F) as i32;
        let b0 = ((high >> 11) & 0x1F) as i32;
        let dr = sign_extend_3((high >> 24) & 0x7);
        let dg = sign_extend_3((high >> 16) & 0x7);
        let db = sign_extend_3((high >> 8) & 0x7);
        (
            [expand5((r0) as u8), expand5((g0) as u8), expand5((b0) as u8)],
            [
                expand5((r0 + dr).clamp(0, 31) as u8),
                expand5((g0 + dg).clamp(0, 31) as u8),
                expand5((b0 + db).clamp(0, 31) as u8),
            ],
        )
    } else {
        (
            [
                expand4(((high >> 28) & 0xF) as u8),
                expand4(((high >> 20) & 0xF) as u8),
                expand4(((high >> 12) & 0xF) as u8),
            ],
            [
                expand4(((high >> 24) & 0xF) as u8),
                expand4(((high >> 16) & 0xF) as u8),
                expand4(((high >> 8) & 0xF) as u8),
            ],
        )
    };

    let table0 = ((high >> 5) & 0x7) as usize;
    let table1 = ((high >> 2) & 0x7) as usize;

    let first_half = if flip { y < 2 } else { x < 2 };
    let (base, table) = if first_half {
        (base0, table0)
    } else {
        (base1, table1)
    };

    let pixel_index = x * 4 + y;
    let msb = (low >> (pixel_index + 16)) & 1;
    let lsb = (low >> pixel_index) & 1;
    let modifier_index = ((msb << 1) | lsb) as usize;
    let delta = ETC1_MODIFIERS[table][modifier_index];

    [
        (base[0] as i32 + delta).clamp(0, 255) as u8,
        (base[1] as i32 + delta).clamp(0, 255) as u8,
        (base[2] as i32 + delta).clamp(0, 255) as u8,
    ]
}

fn decode_etc1a4_alpha(block: &[u8], x: u32, y: u32) -> u8 {
    let word = u64::from_le_bytes(block.try_into().unwrap());
    let pixel_index = x * 4 + y;
    let nibble = ((word >> (pixel_index * 4)) & 0xF) as u8;
    expand4(nibble)
}

#[inline]
fn sign_extend_3(value: u32) -> i32 {
    let value = value as i32;
    if value & 0x4 != 0 {
        value - 8
    } else {
        value
    }
}

#[inline]
const fn expand4(v: u8) -> u8 {
    (v << 4) | v
}

#[inline]
const fn expand5(v: u8) -> u8 {
    (v << 3) | (v >> 2)
}

#[inline]
const fn expand6(v: u8) -> u8 {
    (v << 2) | (v >> 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba8_round_trips() {
        let bytes = [0x11u8, 0x22, 0x33, 0x44];
        let decoded = decode_bytes(TextureFormat::Rgba8, &bytes);
        assert_eq!(decoded, [0x44, 0x33, 0x22, 0x11]);
    }

    #[test]
    fn etc1_block_decode_matches_per_texel() {
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut random = |count: usize| -> Vec<u8> {
            (0..count)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 24) as u8
                })
                .collect()
        };
        let (width, height) = (64u32, 32u32);
        for format in [TextureFormat::Etc1, TextureFormat::Etc1A4] {
            let full = (width * height * format.bits_per_pixel() / 8) as usize;
            for size in [full, full - 24] {
                let data = random(size);
                let fast = decode_etc1_texture(&data, format, width, height).expect("tiled size");
                for y in 0..height {
                    for x in 0..width {
                        assert_eq!(fast[(y * width + x) as usize], sample_texel(&data, format, width, x, y), "{format:?} {x},{y} of {size}");
                    }
                }
            }
        }
        assert!(decode_etc1_texture(&[0; 64], TextureFormat::Etc1, 12, 8).is_none());
    }

    #[test]
    fn texture_decode_matches_per_texel() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = |count: usize| -> Vec<u8> {
            (0..count)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 24) as u8
                })
                .collect()
        };
        let (width, height) = (64u32, 32u32);
        for raw in 0..12 {
            let format = TextureFormat::from_raw(raw);
            let full = (width * height * format.bits_per_pixel() / 8) as usize;
            for size in [full, full - 13, full / 2, 0] {
                let data = random(size);
                let fast = decode_texture(&data, format, width, height).expect("tiled size");
                for y in 0..height {
                    for x in 0..width {
                        assert_eq!(fast[(y * width + x) as usize], sample_texel(&data, format, width, x, y), "{format:?} {x},{y} of {size}");
                    }
                }
            }
        }
        assert!(decode_texture(&[0; 64], TextureFormat::Rgba8, 12, 8).is_none());
        assert!(decode_texture(&[0; 64], TextureFormat::Etc1, 8, 8).is_none());
    }

    #[test]
    #[ignore]
    fn decode_speed() {
        use TextureFormat::*;
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for side in [256u32, 512] {
            for format in [Etc1, Etc1A4, Rgba8, Rgb565, Rgba4, La8] {
                let data: Vec<u8> = (0..side * side * format.bits_per_pixel() / 8)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed >> 24) as u8
                    })
                    .collect();
                let runs = 40;
                let best = (0..5)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        for _ in 0..runs {
                            let data = std::hint::black_box(&data[..]);
                            let out = if matches!(format, Etc1 | Etc1A4) { decode_etc1_texture(data, format, side, side) } else { decode_texture(data, format, side, side) };
                            std::hint::black_box(out);
                        }
                        start.elapsed().as_secs_f64() * 1e6 / runs as f64
                    })
                    .fold(f64::MAX, f64::min);
                println!("{format:?} {side}: {best:.1} us");
            }
        }
    }

    #[test]
    fn a4_and_l4_expand_to_full_range() {
        assert_eq!(decode_nibble(TextureFormat::A4, 0xF), [0, 0, 0, 0xFF]);
        assert_eq!(decode_nibble(TextureFormat::A4, 0x0), [0, 0, 0, 0x00]);
        assert_eq!(decode_nibble(TextureFormat::L4, 0xF), [0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(decode_bytes(TextureFormat::A8, &[0x80]), [0, 0, 0, 0x80]);
    }

    #[allow(clippy::too_many_arguments)]
    fn build_diff_block(
        r0: u8,
        g0: u8,
        b0: u8,
        dr: i8,
        dg: i8,
        db: i8,
        table0: u8,
        table1: u8,
        flip: bool,
        pixel_bits: u32,
    ) -> [u8; 8] {
        let three = |d: i8| (d as i32 & 0x7) as u32;
        let high = ((r0 as u32 & 0x1F) << 27)
            | (three(dr) << 24)
            | ((g0 as u32 & 0x1F) << 19)
            | (three(dg) << 16)
            | ((b0 as u32 & 0x1F) << 11)
            | (three(db) << 8)
            | ((table0 as u32 & 0x7) << 5)
            | ((table1 as u32 & 0x7) << 2)
            | (1 << 1)
            | (flip as u32);
        let mut block = [0u8; 8];
        block[0..4].copy_from_slice(&pixel_bits.to_le_bytes());
        block[4..8].copy_from_slice(&high.to_le_bytes());
        block
    }

    #[test]
    fn etc1_flat_block_is_uniform() {
        let block = build_diff_block(16, 16, 16, 0, 0, 0, 0, 0, false, 0);

        let mut colors = std::collections::HashSet::new();
        for y in 0..4 {
            for x in 0..4 {
                colors.insert(decode_etc1_block(&block, x, y));
            }
        }
        assert_eq!(colors.len(), 1, "a flat block must decode to one color");
    }

    #[test]
    fn etc1_unflipped_splits_left_and_right() {
        let block = build_diff_block(4, 4, 4, 3, 3, 3, 0, 0, false, 0);
        let left = decode_etc1_block(&block, 0, 0);
        let right = decode_etc1_block(&block, 3, 0);
        assert_ne!(left, right, "differing base colors must differ left vs right");
        assert_eq!(decode_etc1_block(&block, 0, 0), decode_etc1_block(&block, 1, 0));
        assert_eq!(decode_etc1_block(&block, 2, 0), decode_etc1_block(&block, 3, 0));
    }

    #[test]
    fn etc1_flipped_splits_top_and_bottom() {
        let block = build_diff_block(4, 4, 4, 3, 3, 3, 0, 0, true, 0);
        let top = decode_etc1_block(&block, 0, 0);
        let bottom = decode_etc1_block(&block, 0, 3);
        assert_ne!(top, bottom, "differing base colors must differ top vs bottom");
        assert_eq!(decode_etc1_block(&block, 0, 0), decode_etc1_block(&block, 0, 1));
        assert_eq!(decode_etc1_block(&block, 0, 2), decode_etc1_block(&block, 0, 3));
    }

    #[test]
    fn etc1_blocks_are_laid_out_in_row_major_tiles() {
        let width = 32;
        let height = 8;
        let mut data = vec![0u8; (width * height / 2) as usize];
        for block in 0..(data.len() / 8) {
            let gray = (block as u8) * 2;
            let raw = build_diff_block(gray, gray, gray, 0, 0, 0, 0, 0, false, 0);
            data[block * 8..block * 8 + 8].copy_from_slice(&raw);
        }
        let gray_at = |x: u32, y: u32| sample_etc1(&data, TextureFormat::Etc1, width, x, y)[0];
        let block_gray = |n: usize| sample_etc1(&data[n * 8..], TextureFormat::Etc1, 8, 0, 0)[0];
        assert_eq!(gray_at(8, 0), block_gray(4));
        assert_eq!(gray_at(12, 0), block_gray(5));
        assert_eq!(gray_at(8, 4), block_gray(6));
        assert_eq!(gray_at(12, 4), block_gray(7));
    }
}
