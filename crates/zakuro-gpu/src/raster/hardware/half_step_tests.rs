use super::super::tests::{float24, target_registers};
use super::super::{rasterize, Resources, Vertex, Vertices};
use super::*;

const COLOR: u32 = 0x08_0000;
const DEPTH: u32 = 0x18_0000;
const LINEAR: u32 = 0x20_0000;
const OUTPUT: u32 = 0x28_0000;
const PICTURE: u32 = 0x30_0000;
const ALL: usize = 0x34_0000;
const SCREENS: [(u32, u32); 2] = [(240, 400), (240, 320)];
const ODD_SCALES: [u32; 4] = [3, 5, 7, 15];

struct Bytes(Vec<u8>);

impl GpuMemory for Bytes {
    fn read(&mut self, addr: u32, out: &mut [u8]) {
        out.copy_from_slice(&self.0[addr as usize..addr as usize + out.len()]);
    }
    fn write(&mut self, addr: u32, data: &[u8]) {
        self.0[addr as usize..addr as usize + data.len()].copy_from_slice(data);
    }
}

struct Console {
    memory: Bytes,
    resources: Resources,
    size: (u32, u32),
}

impl Console {
    fn new((scale, half_step): (u32, bool), size: (u32, u32), depth_blits: bool) -> Option<Console> {
        let mut hardware = Hardware::with_device(Arc::new(own_device().ok()?), true, None).ok()?;
        hardware.half_step = half_step;
        hardware.depth_blits &= depth_blits;
        assert_eq!(hardware.set_scale(scale), scale * 2 + half_step as u32);
        Some(Console { memory: Bytes(vec![0; ALL]), resources: Resources { hardware: Some(hardware), ..Default::default() }, size })
    }

    fn gpu(&mut self) -> &mut Hardware {
        self.resources.hardware.as_mut().unwrap()
    }

    fn draw(&mut self, corners: [[f32; 2]; 3], z: f32, rgba: Vec4, window: Option<[u32; 4]>, textured: bool) {
        let (width, height) = self.size;
        let [left, bottom, right, top] = window.unwrap_or([0, 0, width, height]);
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24((right - left) as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24((top - bottom) as f32 / 2.0);
        registers[REG_VIEWPORT_XY] = left | bottom << 16;
        registers[REG_FRAMEBUFFER_DIMENSIONS] = width | ((height - 1) << 12) | 1 << 24;
        registers[REG_COLOR_BUFFER_ADDRESS] = COLOR >> 3;
        registers[REG_DEPTH_BUFFER_ADDRESS] = DEPTH >> 3;
        registers[REG_DEPTH_COLOR_MASK] = 1 | 6 << 4 | 0xF << 8 | 1 << 12;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        if textured {
            registers[REG_TEXTURE_CONFIG] = 1;
            registers[REG_TEXTURE0_DIMENSIONS] = 64 | 64 << 16;
            registers[REG_TEXTURE0_ADDRESS] = PICTURE >> 3;
            registers[0x0C0] = 0x3 | 0x3 << 16;
            for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                registers[stage] = 0xF | 0xF << 16;
            }
        }
        let texcoords = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let shaded = std::array::from_fn::<_, 3, _>(|i| Vertex {
            clip: [corners[i][0] * 2.0 / width as f32 - 1.0, corners[i][1] * 2.0 / height as f32 - 1.0, z, 1.0],
            color: rgba,
            texcoords: [texcoords[i], [0.0; 2], [0.0; 2]],
            quaternion: [0.0, 0.0, 0.0, 1.0],
            view: [0.0; 3],
            texcoord0_w: 1.0,
        })
        .into_iter()
        .collect();
        rasterize(&registers, &mut self.memory, &mut self.resources, Vertices::Shaded(&shaded));
    }

    fn rectangle(&mut self, [left, bottom, right, top]: [u32; 4], z: f32, rgba: Vec4) {
        let [l, b, r, t] = [left, bottom, right, top].map(|v| v as f32);
        self.draw([[l, b], [r, b], [l, t]], z, rgba, None, false);
        self.draw([[r, b], [r, t], [l, t]], z, rgba, None, false);
    }

    fn cover(&mut self, window: Option<[u32; 4]>, z: f32, rgba: Vec4) {
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        self.draw([[0.0, 0.0], [width * 2.0, 0.0], [0.0, height * 2.0]], z, rgba, window, false);
    }

    fn flushed(&mut self, addr: u32, len: u32) -> Vec<u8> {
        self.resources.hardware.as_mut().unwrap().flush(&mut self.memory).unwrap();
        self.memory.0[addr as usize..][..len as usize].to_vec()
    }

    fn transfer(&mut self, transfer: &Transfer) {
        assert!(self.resources.hardware.as_mut().unwrap().display_transfer(&mut self.memory, transfer).unwrap());
    }

    fn big_pixels(&mut self, addr: u32) -> (Vec<[u8; 4]>, u32) {
        let (width, height) = self.size;
        let guest = self.memory.0[addr as usize..][..(width * height * 4) as usize].to_vec();
        let screen = self.gpu().screen(addr, (width, height), width, ColorFormat::Rgba8, &guest).expect("the GPU holds it");
        let (pixels, across) = self.gpu().upright_pixels(screen, false).unwrap();
        (pixels.as_chunks::<4>().0.to_vec(), across)
    }
}

fn numbers(seed: u32) -> impl FnMut(u32) -> u32 {
    let mut state = seed.wrapping_mul(0x9E37_79B9) | 1;
    move |most| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) % most
    }
}

fn shown((width, height): (u32, u32)) -> Transfer {
    Transfer {
        input: COLOR,
        output: LINEAR,
        input_width: width,
        output_width: width,
        output_height: height,
        copy: (width, height),
        scale: (1, 1),
        flip: false,
        input_linear: false,
        output_tiled: false,
        input_format: ColorFormat::Rgba8,
        output_format: ColorFormat::Rgba8,
    }
}

fn noise(len: u32, seed: u32) -> Vec<u8> {
    let mut random = numbers(seed);
    (0..len).map(|_| random(256) as u8).collect()
}

fn texel_under(pixel: u32, scale2: u32) -> u32 {
    (2 * pixel + 1) / scale2
}

fn middle_pixel(texel: u32, scale2: u32) -> u32 {
    (2 * texel + 1) * scale2 / 4
}

#[test]
fn half_a_step_is_added_within_the_limits() {
    assert_eq!([0, 1, 2, 3, 7].map(|scale| scale2_for(scale, true, true, 16384)), [2, 3, 5, 7, 15]);
    assert_eq!([8, 9, u32::MAX].map(|scale| scale2_for(scale, true, true, 16384)), [16; 3]);
    assert_eq!([0, 3, 4].map(|scale| scale2_for(scale, true, false, 4096)), [2, 7, 8]);
    assert_eq!(scale2_for(1, true, true, 1024), 2);
}

#[test]
fn every_pixel_belongs_to_one_texel() {
    for scale2 in ODD_SCALES {
        for size in 1..=1024 {
            let pixels = scaled(size, scale2);
            assert_eq!((0..size).map(|texel| span(texel, texel + 1, scale2)).sum::<u32>(), pixels);
            for texel in [0, size / 3, size / 2, size - 1] {
                let owned = scaled(texel, scale2)..scaled(texel + 1, scale2);
                assert!(owned.contains(&middle_pixel(texel, scale2)), "texel {texel} of {size}");
                assert!(owned.clone().all(|pixel| texel_under(pixel, scale2) == texel), "texel {texel} of {size}");
            }
            let parts: Vec<_> = evenly_scaled_parts(size, scale2).collect();
            assert_eq!((parts[0].0, parts.last().unwrap().1), (0, size));
            for (start, end) in parts {
                for texel in start..end {
                    let (from, to) = (scaled(start, scale2), scaled(end, scale2));
                    let blitted = from + (2 * (texel - start) + 1) * (to - from) / (2 * (end - start));
                    assert_eq!(texel_under(blitted, scale2), texel, "texel {texel} of {size}");
                }
            }
        }
    }
}

#[test]
fn transferred_rows_land_on_their_own_texels() {
    for scale2 in ODD_SCALES {
        for source_height in 1..=26u32 {
            for output_height in 1..=source_height {
                for copied in 1..=output_height {
                    for row in 0..=source_height - copied {
                        for flip in [false, true] {
                            if flip && copied < output_height {
                                continue;
                            }
                            let transfer = Transfer { flip, copy: (8, copied), output_height, ..shown((8, 8)) };
                            let end = transfer_source_end(&transfer, source_height, row, scale2);
                            let output = scaled(output_height, scale2);
                            for y in 0..copied {
                                let at = output - 1 - middle_pixel(output_height - 1 - y, scale2);
                                assert!(at < span(output_height - copied, output_height, scale2));
                                let from = if flip { scaled(copied, scale2) as i32 - 1 - at as i32 } else { at as i32 };
                                let read = u32::try_from(end - 1 - from).unwrap();
                                let wanted = if flip { row + copied - 1 - y } else { row + y };
                                let found = source_height - 1 - texel_under(read, scale2);
                                assert_eq!(found, wanted, "row {y}, {transfer_shape:?}", transfer_shape = (source_height, output_height, copied, row, flip, scale2));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn whole_and_half_scales_measure_spans_as_before() {
    for scale2 in [1, 2, 4, 6, 16] {
        for (start, end) in [(0, 1), (1, 2), (3, 8), (7, 240)] {
            assert_eq!(span(start, end, scale2), scaled(end - start, scale2));
        }
        assert_eq!(evenly_scaled_parts(239, scale2).collect::<Vec<_>>(), [(0, 239)]);
    }
}

#[test]
fn depth_scaled_by_halves_comes_back_the_same() {
    for scale2 in 2..=16 {
        for (width, height) in [(1, 1), (5, 3), (8, 7), (24, 16)] {
            let words: Vec<u32> = (0..width * height).map(|i| i * 0x1_2345).collect();
            let stencil: Vec<u8> = (0..width * height).map(|i| (i * 7) as u8).collect();
            let up = scale_up(&words, width, height, scale2);
            assert_eq!(up.len() as u32, scaled(width, scale2) * scaled(height, scale2));
            let mut data: Vec<u8> = up.iter().flat_map(|word| word.to_le_bytes()).collect();
            data.extend(scale_up(&stencil, width, height, scale2));
            let mut expected: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            expected.extend(&stencil);
            assert!(scale_down_depth(&data, width, height, scale2) == expected, "{width}x{height} at {scale2} halves");
        }
    }
}

#[test]
fn uploads_and_transfers_of_any_size_come_back_exactly() {
    for (width, height) in [(240, 400), (240, 320), (33, 31), (37, 24), (1, 5)] {
        for (scale, half_step) in [(1, true), (2, true), (2, false)] {
            let Some(mut console) = Console::new((scale, half_step), (width, height), true) else { return };
            let picture = noise(width * height * 4, width + height);
            let row = width * 4;
            for (flip, first, copied, output_height) in
                [(false, 0, height, height), (true, 0, height, height), (false, 1, height - 1, height - 1), (true, 1, height - 1, height - 1), (false, 1, height - 2, height - 1), (true, 2, height - 3, height - 3)]
            {
                console.gpu().forget();
                console.memory.0[LINEAR as usize..][..picture.len()].copy_from_slice(&picture);
                console.memory.0[OUTPUT as usize..][..picture.len()].fill(0);
                let whole = Transfer { input: LINEAR, output: OUTPUT, input_linear: true, ..shown((width, height)) };
                console.gpu().begin().unwrap();
                let hardware = console.resources.hardware.as_mut().unwrap();
                hardware.surface(&mut console.memory, LINEAR, (width, height), Kind::Color(ColorFormat::Rgba8), false).unwrap();
                console.transfer(&Transfer { flip, input: LINEAR + first * row, copy: (width, copied), output_height, ..whole });
                let moved = console.flushed(OUTPUT, output_height * row);
                for y in 0..copied {
                    let from = if flip { first + copied - 1 - y } else { first + y };
                    let [got, wanted] = [&moved[(y * row) as usize..][..row as usize], &picture[(from * row) as usize..][..row as usize]];
                    assert!(got == wanted, "{width}x{height} at {scale}, half {half_step}, flip {flip}, row {y} of {copied} from {first}");
                }
            }
        }
    }
}

#[test]
fn neighbouring_viewports_and_rectangles_leave_no_seam() {
    for size in SCREENS {
        for scale in [1, 2] {
            let Some(mut console) = Console::new((scale, true), size, true) else { return };
            let edges = |most: u32, seed: u32| {
                let mut random = numbers(seed);
                let mut edges = vec![0];
                while edges.last().unwrap() + 9 < most {
                    edges.push(edges.last().unwrap() + 1 + random(9));
                }
                edges.push(most);
                edges
            };
            for (windowed, layer) in [(true, -0.2), (false, -0.6)] {
                console.cover(None, layer, [1.0, 0.0, 1.0, 1.0]);
                for columns in edges(size.0, 3).windows(2) {
                    for rows in edges(size.1, 5).windows(2).step_by(3) {
                        let area = [columns[0], rows[0], columns[1], rows[1]];
                        match windowed {
                            true => console.cover(Some(area), layer - 0.2, [0.0, 1.0, 0.0, 1.0]),
                            false => console.rectangle(area, layer - 0.2, [0.0, 1.0, 0.0, 1.0]),
                        }
                    }
                }
                console.transfer(&shown(size));
                let (pixels, across) = console.big_pixels(LINEAR);
                let mut painted = 0;
                for line in pixels.chunks(across as usize) {
                    assert!(line == &pixels[..across as usize], "a line differs, windowed {windowed}");
                    painted += line.iter().filter(|pixel| pixel[1] == 255).count();
                }
                let wanted: u32 = edges(size.1, 5).windows(2).step_by(3).map(|rows| span(rows[0], rows[1], scale * 2 + 1)).sum();
                assert_eq!(painted as u32, wanted * scaled(size.0, scale * 2 + 1), "windowed {windowed}");
            }
        }
    }
}

fn play(console: &mut Console, seed: u32) {
    let mut random = numbers(seed);
    let (width, height) = console.size;
    console.memory.write(PICTURE, &noise(64 * 64 * 4, seed));
    console.cover(None, -0.01, [0.2, 0.3, 0.4, 1.0]);
    for at in 0..40 {
        let rgba = [random(256), random(256), random(256), 255].map(|c| c as f32 / 255.0);
        let z = -((random(90) + 5) as f32) / 100.0;
        let (x, y) = (random(width), random(height));
        let area = [x, y, (x + 1 + random(60)).min(width), (y + 1 + random(60)).min(height)];
        match at % 4 {
            0 => console.rectangle(area, z, rgba),
            1 => console.draw([[0.0, 0.0], [width as f32 * 2.0, 0.0], [0.0, height as f32 * 2.0]], z, rgba, Some(area), false),
            2 => {
                let [x, y] = [x, y].map(|v| v as f32);
                console.draw([[x, y], [x + 128.0, y], [x, y + 128.0]], z, rgba, None, true);
            }
            _ => {
                let corners = std::array::from_fn(|_| [random(width) as f32, random(height) as f32]);
                console.draw(corners, z, rgba, None, false);
            }
        }
    }
}

fn apart(a: &[u8], b: &[u8]) -> f64 {
    let far = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(a, b)| a.iter().zip(b.iter()).any(|(a, b)| a.abs_diff(*b) > 2));
    far.count() as f64 * 4.0 / a.len() as f64
}

#[test]
fn scenes_fall_between_the_whole_scales() {
    for size in SCREENS {
        let len = size.0 * size.1 * 4;
        for seed in 0..6 {
            let mut read = Vec::new();
            for scale in [(1, false), (1, true), (2, false), (3, false)] {
                let Some(mut console) = Console::new(scale, size, true) else { return };
                play(&mut console, seed);
                console.transfer(&shown(size));
                read.push([COLOR, DEPTH, LINEAR].map(|addr| console.flushed(addr, len)));
            }
            for (at, name) in ["colour", "depth", "screen"].into_iter().enumerate() {
                let [half, two, three] = [1, 2, 3].map(|scale| apart(&read[0][at], &read[scale][at]));
                let between = apart(&read[2][at], &read[1][at]);
                println!("{size:?} seed {seed} {name}: from 1x, 1.5x {half:.4}, 2x {two:.4}, 3x {three:.4}; 1.5x from 2x {between:.4}");
                assert!(half <= two.max(three) * 1.5 + 0.002, "{name}, seed {seed}");
                assert!(between <= two.max(three) * 1.5 + 0.002, "{name}, seed {seed}");
            }
        }
    }
}

#[test]
fn depth_reads_back_alike_with_and_without_depth_blits() {
    let mut read = Vec::new();
    for depth_blits in [true, false] {
        let Some(mut console) = Console::new((1, true), (240, 400), depth_blits) else { return };
        console.memory.write(DEPTH, &noise(240 * 400 * 4, 9));
        play(&mut console, 4);
        let first = console.flushed(DEPTH, 240 * 400 * 4);
        console.gpu().forget();
        console.memory.write(DEPTH, &first);
        console.rectangle([8, 8, 9, 9], -1.0, [1.0; 4]);
        read.push((first, console.flushed(DEPTH, 240 * 400 * 4)));
    }
    assert!(read[0] == read[1]);
    assert!(read[0].0 != read[0].1);
    assert!(apart(&read[0].0, &read[0].1) < 0.0001, "only the one texel drawn last changed");
}

#[test]
fn shrinking_transfers_look_like_the_whole_scales() {
    let size = (240, 400);
    for (flip, scale, output_tiled) in [(false, (2, 2), true), (true, (2, 2), true), (false, (2, 1), true), (false, (2, 2), false), (true, (2, 1), false)] {
        let output = (size.0 / scale.0, size.1 / scale.1);
        let mut read = Vec::new();
        for steps in [(1, false), (1, true), (2, false), (3, false)] {
            let Some(mut console) = Console::new(steps, size, true) else { return };
            play(&mut console, 2);
            console.transfer(&Transfer { flip, scale, output_tiled, copy: output, output_width: output.0, output_height: output.1, ..shown(size) });
            read.push(console.flushed(LINEAR, output.0 * output.1 * 4));
        }
        let error = |scale: usize| {
            let sum: u64 = read[0].iter().zip(&read[scale]).map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum();
            (sum as f64 / read[0].len() as f64).sqrt()
        };
        let [half, two, three] = [1, 2, 3].map(error);
        println!("flip {flip}, scale {scale:?}, tiled {output_tiled}: from 1x, 1.5x {half:.2}, 2x {two:.2}, 3x {three:.2}");
        assert!(half <= two.max(three) * 1.25, "flip {flip}, scale {scale:?}, tiled {output_tiled}");
    }
}

fn literal_group_size(spirv: &[u8]) -> Option<[u32; 3]> {
    const EXECUTION_MODE_OF_SIX_WORDS: u32 = 6 << 16 | 16;
    const LOCAL_SIZE: u32 = 17;
    let words: Vec<u32> = spirv.as_chunks::<4>().0.iter().map(|word| u32::from_le_bytes(*word)).collect();
    let mut rest = &words[5..];
    while let Some(&first) = rest.first() {
        let (instruction, after) = rest.split_at((first >> 16) as usize);
        if let &[EXECUTION_MODE_OF_SIX_WORDS, _, LOCAL_SIZE, x, y, z] = instruction {
            return Some([x, y, z]);
        }
        rest = after;
    }
    None
}

#[test]
fn compute_shaders_state_their_group_size_without_maintenance4() {
    for (name, spirv) in [
        ("transfer", TRANSFER_SPIRV),
        ("transfer_half_step", TRANSFER_HALF_STEP_SPIRV),
        ("depth", DEPTH_SPIRV),
        ("upright", UPRIGHT_SPIRV),
        ("upright_image", UPRIGHT_IMAGE_SPIRV),
    ] {
        assert_eq!(literal_group_size(spirv), Some([8, 8, 1]), "{name}");
    }
}
