use super::super::tests::{float24, target_registers};
use super::super::{rasterize, Resources, Vertex, Vertices};
use super::*;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 128;
const SURFACE: u32 = WIDTH * HEIGHT * 4;
const COLORS: [u32; 2] = [0x10_0000, 0x20_0000];
const DEPTHS: [u32; 2] = [0x18_0000, 0x28_0000];
const SHOWN: [u32; 2] = [0x30_0000, 0x38_0000];
const PICTURES: u32 = 0x3C_0000;
const ALL: usize = 0x40_0000;

struct Bytes(Vec<u8>);

impl GpuMemory for Bytes {
    fn read(&mut self, addr: u32, out: &mut [u8]) {
        out.copy_from_slice(&self.0[addr as usize..addr as usize + out.len()]);
    }
    fn write(&mut self, addr: u32, data: &[u8]) {
        self.0[addr as usize..addr as usize + data.len()].copy_from_slice(data);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Depth {
    Unused,
    Tested,
    Written,
}

#[derive(Clone, Copy)]
struct Drawing {
    color: usize,
    depth: usize,
    uses: Depth,
    masked: bool,
    blended: bool,
    corner: (f32, f32),
    size: f32,
    z: f32,
    rgba: Vec4,
    texture: Option<(u32, (u32, u32))>,
}

struct Console {
    memory: Bytes,
    resources: Resources,
}

impl Console {
    fn new(lean: bool, scale: u32) -> Option<Console> {
        let mut hardware = Hardware::with_device(Arc::new(own_device().ok()?), true, None).ok()?;
        hardware.lean_passes = lean;
        hardware.set_scale(scale);
        Some(Console { memory: Bytes(vec![0; ALL]), resources: Resources { hardware: Some(hardware), ..Default::default() } })
    }

    fn gpu(&mut self) -> &mut Hardware {
        self.resources.hardware.as_mut().unwrap()
    }

    fn fill(&mut self, addr: u32, len: u32, word: u32) {
        let hardware = self.resources.hardware.as_mut().unwrap();
        hardware.before_fill(&mut self.memory, addr, len, 4).unwrap();
        let bytes = word.to_le_bytes().repeat(len as usize / 4);
        self.memory.write(addr, &bytes);
        hardware.filled(addr, &bytes).unwrap();
    }

    fn fill_rows(&mut self, addr: u32, (from, to): (u32, u32), word: u32) {
        self.fill(addr + from * WIDTH * 4, (to - from) * WIDTH * 4, word);
    }

    fn read(&mut self, addr: u32, len: u32) -> Vec<u8> {
        let hardware = self.resources.hardware.as_mut().unwrap();
        hardware.prepare_read(&mut self.memory, addr, len).unwrap();
        self.memory.0[addr as usize..(addr + len) as usize].to_vec()
    }

    fn write(&mut self, addr: u32, bytes: &[u8]) {
        let hardware = self.resources.hardware.as_mut().unwrap();
        hardware.sync(&mut self.memory, addr, bytes.len() as u32).unwrap();
        self.memory.write(addr, bytes);
    }

    fn draw(&mut self, drawing: Drawing) {
        let d = drawing;
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(WIDTH as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(HEIGHT as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = WIDTH | ((HEIGHT - 1) << 12) | 1 << 24;
        registers[REG_COLOR_BUFFER_ADDRESS] = COLORS[d.color] >> 3;
        registers[REG_DEPTH_BUFFER_ADDRESS] = DEPTHS[d.depth] >> 3;
        let depth = match d.uses {
            Depth::Unused => 0,
            Depth::Tested => 1 | 4 << 4,
            Depth::Written => 1 | 4 << 4 | 1 << 12,
        };
        registers[REG_DEPTH_COLOR_MASK] = depth | if d.masked { 0 } else { 0xF << 8 };
        if d.blended {
            registers[REG_COLOR_OPERATION] = 0x100;
            registers[REG_BLEND_FUNC] = 1 << 16 | 1 << 20 | 1 << 24 | 1 << 28;
        }
        if let Some((addr, (width, height))) = d.texture {
            registers[REG_TEXTURE_CONFIG] = 1;
            registers[REG_TEXTURE0_DIMENSIONS] = height | width << 16;
            registers[REG_TEXTURE0_ADDRESS] = addr >> 3;
            registers[0x0C0] = 0x3 | 0x3 << 16;
            for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                registers[stage] = 0xF | 0xF << 16;
            }
        }
        let (x, y) = d.corner;
        let vertex = |x: f32, y: f32, texcoord: [f32; 2]| Vertex {
            clip: [x, y, d.z, 1.0],
            color: d.rgba,
            texcoords: [texcoord, [0.0; 2], [0.0; 2]],
            quaternion: [0.0, 0.0, 0.0, 1.0],
            view: [0.0; 3],
            texcoord0_w: 1.0,
        };
        let shaded = [vertex(x, y, [0.0, 0.0]), vertex(x + d.size, y, [1.0, 0.0]), vertex(x, y + d.size, [0.0, 1.0])].into_iter().collect();
        rasterize(&registers, &mut self.memory, &mut self.resources, Vertices::Shaded(&shaded));
    }

    fn show(&mut self, screen: usize) -> bool {
        let transfer = Transfer {
            input: COLORS[screen],
            output: SHOWN[screen],
            input_width: WIDTH,
            output_width: WIDTH,
            output_height: HEIGHT,
            copy: (WIDTH, HEIGHT),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        let hardware = self.resources.hardware.as_mut().unwrap();
        hardware.display_transfer(&mut self.memory, &transfer).unwrap()
    }

    fn shown(&mut self, screen: usize) -> Vec<u8> {
        let guest = self.memory.0[SHOWN[screen] as usize..][..SURFACE as usize].to_vec();
        let shown = self.gpu().screen(SHOWN[screen], (WIDTH, HEIGHT), WIDTH, ColorFormat::Rgba8, &guest).expect("the GPU holds it");
        self.gpu().upright_picture(shown, false).expect("a picture").0.to_vec()
    }

    fn everything(mut self) -> Vec<u8> {
        self.resources.hardware.as_mut().unwrap().flush(&mut self.memory).unwrap();
        self.memory.0
    }
}

fn plain(color: usize, uses: Depth, at: u32) -> Drawing {
    let (x, y) = ((at * 5 % 7) as f32 / 5.0 - 1.0, (at * 3 % 8) as f32 / 5.0 - 1.0);
    let rgba = [(at * 37 % 256) as f32 / 255.0, (at * 91 % 256) as f32 / 255.0, (at * 53 % 256) as f32 / 255.0, 1.0];
    Drawing { color, depth: color, uses, masked: false, blended: false, corner: (x, y), size: 1.1, z: -((at * 29 % 17) as f32 + 1.0) / 20.0, rgba, texture: None }
}

fn picture_of(seed: u32) -> Vec<u8> {
    (0..256u32).map(|i| (i * 7 + seed * 31) as u8).collect()
}

fn play_frame(console: &mut Console, frame: u32) {
    for screen in 0..2 {
        console.fill(COLORS[screen], SURFACE, 0xFF20_4060 + frame);
        console.fill(DEPTHS[screen], SURFACE, 0x00FF_FFFF);
    }
    for at in 0..6 {
        let picture = PICTURES + (frame * 6 + at) * 256;
        console.write(picture, &picture_of(frame * 6 + at));
        console.draw(plain(0, Depth::Written, frame + at));
        console.draw(Drawing { texture: Some((picture, (8, 8))), ..plain(0, Depth::Tested, frame + at + 9) });
    }
    console.fill_rows(COLORS[0], (0, 32), 0xFF00_FF00);
    console.fill(DEPTHS[0], SURFACE, 0x00FF_FFFF);
    for at in 0..4 {
        console.draw(plain(0, Depth::Written, frame + at + 20));
    }
    assert!(console.show(0));
    for at in 0..5 {
        console.draw(plain(1, Depth::Unused, frame + at + 40));
    }
    assert!(console.show(1));
}

#[test]
fn lean_passes_do_less_tile_work_for_the_same_pictures() {
    for scale in [1, 2, 3] {
        let mut played = Vec::new();
        for lean in [false, true] {
            let Some(mut console) = Console::new(lean, scale) else { return };
            let mut pictures = Vec::new();
            let mut work = Vec::new();
            for frame in 0..4 {
                let before = console.gpu().tile_work();
                play_frame(&mut console, frame);
                let after = console.gpu().tile_work();
                work.push([after.passes - before.passes, after.full_loads - before.full_loads, after.full_stores - before.full_stores]);
                pictures.push((console.shown(0), console.shown(1)));
            }
            assert!(pictures.windows(2).all(|two| two[0] != two[1]), "the pictures move");
            println!("scale {scale}, lean {lean}: passes, full loads, full stores in a frame {:?}", work[3]);
            played.push((pictures, console.everything(), work[3]));
        }
        let ([before, after], same) = ([played[0].2, played[1].2], played[0].0 == played[1].0 && played[0].1 == played[1].1);
        assert!(same, "scale {scale}");
        assert_eq!((after[0], after[1]), (2, 0), "one pass a screen, nothing loaded");
        assert!(before[0] >= 4 * after[0] && before[1] > 0 && after[2] < before[2], "{after:?} against {before:?}");
    }
}

#[test]
fn lean_passes_draw_any_order_of_work_the_same() {
    for seed in 0..24u32 {
        let mut played = Vec::new();
        for lean in [false, true] {
            let Some(mut console) = Console::new(lean, 1 + seed % 3) else { return };
            let mut state = seed.wrapping_mul(0x9E37_79B9) | 1;
            let mut random = move |most: u32| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) % most
            };
            let mut reads = Vec::new();
            for step in 0..160 {
                let which = random(2) as usize;
                let addr = [COLORS[which], DEPTHS[which]][random(2) as usize];
                match random(16) {
                    0 => console.fill(addr, SURFACE, 0x3F00_0000 | step * 0x1357),
                    1 | 2 => {
                        let from = random(15) * 8;
                        let to = from + 8 + random((HEIGHT - from) / 8) * 8;
                        console.fill_rows(addr, (from, to), 0x7F00_0000 | step * 0x2461);
                    }
                    3 => reads.push(vec![console.show(which) as u8]),
                    4 => {
                        let addr = [addr, SHOWN[which]][random(2) as usize];
                        reads.push(console.read(addr + random(64) * 256, 256));
                    }
                    5 => console.write(COLORS[which] + random(64) * 512, &picture_of(step)),
                    6 if random(4) == 0 => console.resources.hardware.as_mut().unwrap().flush(&mut console.memory).unwrap(),
                    _ => {
                        let texture = match random(5) {
                            0 => {
                                let picture = PICTURES + random(200) * 256;
                                console.write(picture, &picture_of(step));
                                Some((picture, (8, 8)))
                            }
                            1 => Some((COLORS[1 - which], (WIDTH, HEIGHT))),
                            _ => None,
                        };
                        let uses = [Depth::Unused, Depth::Tested, Depth::Written][random(3) as usize];
                        let depth = if random(5) == 0 { 1 - which } else { which };
                        console.draw(Drawing { depth, masked: random(6) == 0, blended: random(3) == 0, texture, ..plain(which, uses, step) });
                    }
                }
            }
            played.push((reads, console.everything()));
        }
        assert!(played[0].0 == played[1].0, "what the CPU read, seed {seed}");
        let differs = played[0].1.iter().zip(&played[1].1).position(|(a, b)| a != b);
        assert_eq!(differs, None, "memory, seed {seed}");
    }
}

#[test]
fn a_transfer_is_copied_back_only_once_something_read_one() {
    let Some(mut console) = Console::new(true, 2) else { return };
    let held = |console: &mut Console| {
        let hardware = console.gpu();
        let shown = hardware.surfaces.iter().find(|s| s.addr == SHOWN[0]).unwrap();
        shown.captured().is_some()
    };
    let expected = |console: &mut Console, at: u32| {
        console.fill(COLORS[0], SURFACE, 0xFF00_0000 | at);
        console.draw(plain(0, Depth::Unused, at));
        assert!(console.show(0));
    };
    expected(&mut console, 1);
    assert!(!held(&mut console));
    let hardware = console.resources.hardware.as_mut().unwrap();
    hardware.flush(&mut console.memory).unwrap();
    let saved = console.memory.0[SHOWN[0] as usize..][..SURFACE as usize].to_vec();
    expected(&mut console, 1);
    assert!(!held(&mut console), "a save is not the game reading");
    assert!(console.read(SHOWN[0], SURFACE) == saved);
    expected(&mut console, 2);
    assert!(held(&mut console), "read once, copied from now on");
    assert!(console.read(SHOWN[0], SURFACE) != saved);
}

#[test]
fn clears_wait_past_a_submit_and_an_upload_replaces_them() {
    let mut seen = Vec::new();
    for lean in [false, true] {
        let Some(mut console) = Console::new(lean, 1) else { return };
        for screen in 0..2 {
            console.draw(plain(screen, Depth::Written, 3));
        }
        assert!(console.show(0));
        for screen in 0..2 {
            console.fill(COLORS[screen], SURFACE, 0xFF12_3456);
            console.fill_rows(COLORS[screen], (8, 40), 0xFF65_4321);
        }
        assert!(console.show(0));
        assert_eq!(console.gpu().clears.len() + console.gpu().row_clears.len(), if lean { 2 } else { 0 });
        console.write(COLORS[1] + 512, &[0x55; 512]);
        console.draw(plain(1, Depth::Unused, 4));
        assert!(console.show(1));
        assert!(console.gpu().clears.is_empty() && console.gpu().row_clears.is_empty());
        seen.push(console.everything());
    }
    assert!(seen[0] == seen[1]);
}

#[test]
fn a_pass_covers_the_tiles_its_draws_touch() {
    let ends = |rect: vk::Rect2D| (rect.offset.x, rect.offset.y, rect.extent.width, rect.extent.height);
    let rect = |x: i32, y: i32, width: u32, height: u32| vk::Rect2D { offset: vk::Offset2D { x, y }, extent: vk::Extent2D { width, height } };
    let whole = vk::Extent2D { width: 240, height: 400 };
    assert_eq!(ends(area_around([rect(33, 70, 10, 10)].into_iter(), whole)), (32, 64, 32, 32));
    assert_eq!(ends(area_around([rect(33, 70, 10, 10), rect(200, 10, 40, 5)].into_iter(), whole)), (32, 0, 208, 96));
    assert_eq!(ends(area_around([rect(0, 0, 240, 400)].into_iter(), whole)), (0, 0, 240, 400));
}
