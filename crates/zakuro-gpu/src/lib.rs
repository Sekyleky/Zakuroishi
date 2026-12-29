pub mod backend;
pub mod blend;
#[cfg(feature = "vulkan")]
mod device;
#[cfg(feature = "vulkan")]
mod instance;
#[cfg(feature = "vulkan")]
pub mod hitch;
mod pattern;
pub mod proctex;
pub mod fog;
pub mod format;
mod interpolation;
pub mod lighting;
pub mod pack;
pub mod perf;
pub mod raster;
pub mod registers;
mod right_eye;
mod prepare;
pub mod renderer;
pub mod shader;
pub mod state;
pub mod tev;
pub mod threads;
pub mod texture;
mod redraw;
mod upscale;

use format::ColorFormat;
pub use interpolation::Matches;
use registers::*;
pub use backend::{layout, place, GpuScreen, Overlay, OverlayMesh, OverlayTexture, OverlayVertex, PictureEffect, PresentError, Presenter, ScreenFilter, ScreenImage, ScreenLayout, ScreenOrientation, Shown, Stereo, StereoMode, Viewport};
pub use renderer::{DrawCall, Renderer, RendererKind, SoftwareRenderer};
#[cfg(feature = "vulkan")]
pub use device::SharedDevice;
pub use upscale::TextureUpscale;
pub use prepare::*;
#[cfg(feature = "vulkan")]
pub use raster::hardware::{take_caller_stats, take_gpu_time, take_wait_stats, GPU_TIMING, GPU_WAITING};

pub static PIPELINES_COMPILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static PROGRAMS_COMPILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub static WARM_LEFT: [std::sync::atomic::AtomicUsize; 3] = [const { std::sync::atomic::AtomicUsize::new(0) }; 3];
pub static WARM_QUEUED: [std::sync::atomic::AtomicUsize; 3] = [const { std::sync::atomic::AtomicUsize::new(0) }; 3];

pub static DRAW_PIPELINES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
pub static BLENDS_ELIDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub static FRAME_NS: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];
pub const FRAME_PARTS: [&str; 8] = ["gpu", "decode", "vertices", "upload", "submit", "flush", "pack", "readback"];
pub static FRAME_WORK: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];
pub const FRAME_WORK_NAMES: [&str; 7] = ["decoded", "uploaded", "uploaded_bytes", "replaced", "replaced_bytes", "interpreted_batches", "readbacks"];
fn count(slot: usize, add: u64) {
    FRAME_WORK[slot].fetch_add(add, std::sync::atomic::Ordering::Relaxed);
}
pub struct Timed(usize, std::time::Instant);
pub fn timed(slot: usize) -> Timed { Timed(slot, std::time::Instant::now()) }
impl Drop for Timed {
    fn drop(&mut self) {
        FRAME_NS[self.0].fetch_add(self.1.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

pub static TEXTURE_WORK: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];
const TEXTURE_WORK_NAMES: [&str; 16] = ["uploaded", "destroyed", "sweeps_capped", "replaced_early", "cache_evicted", "own_allocs", "own_alloc_us", "block_allocs", "block_alloc_us", "block_frees", "staging_made", "copies_put_off", "block_requests", "block_hits", "block_misses", "block_failures"];
fn tally(slot: usize, add: u64) {
    TEXTURE_WORK[slot].fetch_add(add, std::sync::atomic::Ordering::Relaxed);
}
pub fn texture_work() -> String {
    let counts = TEXTURE_WORK_NAMES.iter().zip(&TEXTURE_WORK);
    counts.map(|(name, n)| format!("{name}={}", n.load(std::sync::atomic::Ordering::Relaxed))).collect::<Vec<_>>().join(" ")
}

pub type Drawn = Box<dyn FnOnce() -> Result<Vec<(u32, Vec<u8>)>, String> + Send>;

pub trait GpuMemory {
    fn read(&mut self, addr: u32, out: &mut [u8]);
    fn write(&mut self, addr: u32, data: &[u8]);

    fn slice(&mut self, _addr: u32, _len: usize) -> Option<&[u8]> {
        None
    }

    fn mapped(&mut self, _addr: u32, _len: u32) -> bool {
        true
    }

    fn slice_mut(&mut self, _addr: u32, _len: usize) -> Option<&mut [u8]> {
        None
    }

    fn read_u32(&mut self, addr: u32) -> u32 {
        let mut buf = [0u8; 4];
        self.read(addr, &mut buf);
        u32::from_le_bytes(buf)
    }

    fn translate(&self, paddr: u32) -> u32 {
        paddr
    }

    fn guard(&mut self, _addr: u32, _len: u32) {}

    fn guard_writes(&mut self, _addr: u32, _len: u32) {}

    fn writes(&self) -> Option<u64> {
        None
    }

    fn watch(&mut self, _addr: u32, _len: u32) -> Option<u64> {
        None
    }

    fn unchanged(&mut self, _addr: u32, _len: u32, _watch: u64) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct FramebufferConfig {
    pub address_a_left: u32,
    pub address_a_right: u32,
    pub address_b_left: u32,
    pub address_b_right: u32,
    pub stride: u32,
    pub format: u32,
    pub active: u32,
}

impl FramebufferConfig {
    pub fn address_left(&self) -> u32 {
        if self.active == 0 {
            self.address_a_left
        } else {
            self.address_b_left
        }
    }

    pub fn address_right(&self) -> u32 {
        if self.active == 0 {
            self.address_a_right
        } else {
            self.address_b_right
        }
    }

    pub fn color_format(&self) -> ColorFormat {
        ColorFormat::from_raw(self.format & 7)
    }

    pub fn is_stereo(&self) -> bool {
        let right = self.address_right();
        right != 0 && right != self.address_left()
    }
}

#[derive(Default)]
struct Immediate {
    attributes: [shader::Vec4; 16],
    next_attribute: usize,
    vertices: Vec<[shader::Vec4; 16]>,
}

pub type Picture = (std::sync::Arc<Vec<u8>>, u32);

pub type FilmedScreen = (std::sync::Arc<Vec<u8>>, u32, u32);
pub type Filmed = (u64, [FilmedScreen; 2]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRef {
    pub(crate) addr: u32,
    pub(crate) size: (u32, u32),
    pub(crate) format: ColorFormat,
    pub(crate) batch: u64,
    pub(crate) rows: (u32, u32),
    pub(crate) columns: u32,
}

pub struct Gpu {
    pub external: Box<[u32]>,
    pub internal: Box<[u32]>,
    pub vertex_shader: shader::ShaderUnit,
    pub geometry_shader: shader::ShaderUnit,
    fixed_attributes: [shader::Vec4; 16],
    fixed_attribute_staging: [u32; 3],
    fixed_attribute_words: usize,
    immediate: Immediate,
    pending_jump: Option<(u32, u32)>,

    pub framebuffers: [FramebufferConfig; 2],
    pub skip_unseen_right_eye: bool,
    pub right_eye_shown: bool,
    pub right_eye_skipped: u64,
    right_eye: right_eye::RightEye,
    right_eye_always_drawn: bool,

    pub command_lists: u64,
    pub draw_calls: u64,
    pub fills: u64,
    pub transfers: u64,
    pub vertices_drawn: u64,
    pub busy: std::time::Duration,
    resources: raster::Resources,
    interpolation: Option<interpolation::Interpolation>,
    scout: Option<Box<Gpu>>,
    scouting: bool,
    ahead: std::collections::VecDeque<Option<raster::Handed>>,
}

const EXTERNAL_REGISTER_WORDS: usize = 0x1000;
const INTERNAL_REGISTER_WORDS: usize = 0x300;

impl Default for Gpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Gpu {
    pub fn new() -> Gpu {
        Gpu {
            external: vec![0; EXTERNAL_REGISTER_WORDS].into_boxed_slice(),
            internal: vec![0; INTERNAL_REGISTER_WORDS].into_boxed_slice(),
            vertex_shader: shader::ShaderUnit::new(),
            geometry_shader: shader::ShaderUnit::new(),
            fixed_attributes: [[0.0, 0.0, 0.0, 1.0]; 16],
            fixed_attribute_staging: [0; 3],
            fixed_attribute_words: 0,
            immediate: Immediate::default(),
            pending_jump: None,
            framebuffers: [FramebufferConfig::default(); 2],
            skip_unseen_right_eye: false,
            right_eye_shown: true,
            right_eye_skipped: 0,
            right_eye: right_eye::RightEye::default(),
            right_eye_always_drawn: false,
            command_lists: 0,
            draw_calls: 0,
            fills: 0,
            transfers: 0,
            vertices_drawn: 0,
            busy: std::time::Duration::ZERO,
            resources: raster::Resources::default(),
            interpolation: None,
            scout: None,
            scouting: false,
            ahead: std::collections::VecDeque::new(),
        }
    }

    pub fn write_external(&mut self, gsp_offset: u32, value: u32) {
        let Some(index) = external_index(gsp_offset) else {
            return;
        };
        if index >= self.external.len() {
            return;
        }
        self.external[index] = value;
        let byte_offset = index * 4;
        if log::log_enabled!(log::Level::Trace)
            && (LCD_TOP_BASE..LCD_BOTTOM_BASE + 0x100).contains(&byte_offset)
        {
            log::trace!("GPU reg 0x1EF00{byte_offset:03X} = 0x{value:08X}");
        }
        self.on_external_write(byte_offset, value);
    }

    pub fn read_external(&self, gsp_offset: u32) -> u32 {
        external_index(gsp_offset)
            .and_then(|index| self.external.get(index).copied())
            .unwrap_or(0)
    }

    fn on_external_write(&mut self, byte_offset: usize, value: u32) {
        for (screen, base) in [(0usize, LCD_TOP_BASE), (1, LCD_BOTTOM_BASE)] {
            let relative = byte_offset.wrapping_sub(base);
            let config = &mut self.framebuffers[screen];
            match relative {
                LCD_FB_A_LEFT => config.address_a_left = value,
                LCD_FB_A_RIGHT => config.address_a_right = value,
                LCD_FB_B_LEFT => config.address_b_left = value,
                LCD_FB_B_RIGHT => config.address_b_right = value,
                LCD_FB_FORMAT => config.format = value,
                LCD_FB_STRIDE => config.stride = value,
                LCD_FB_SELECT => config.active = value & 1,
                _ => {}
            }
        }
    }

    pub fn set_view(&mut self, view: Option<raster::View>) {
        self.resources.view = view;
    }

    pub fn view(&self) -> Option<raster::View> {
        self.resources.view
    }

    pub fn set_framebuffer(
        &mut self,
        screen: u32,
        active: u32,
        left: u32,
        right: u32,
        stride: u32,
        format: u32,
    ) {
        let base = match screen {
            0 => LCD_TOP_BASE,
            1 => LCD_BOTTOM_BASE,
            _ => return,
        };
        if self.skip_unseen_right_eye {
            let lines = if screen == 0 { 400 } else { 320 };
            self.watch_right_eye(|eye| eye.given(screen == 0, left, right, stride.saturating_mul(lines)));
            if self.right_eye.holds_no_picture(left) {
                return;
            }
        }
        let (left_offset, right_offset) = if active == 0 {
            (LCD_FB_A_LEFT, LCD_FB_A_RIGHT)
        } else {
            (LCD_FB_B_LEFT, LCD_FB_B_RIGHT)
        };
        for (offset, value) in [
            (left_offset, left),
            (right_offset, right),
            (LCD_FB_STRIDE, stride),
            (LCD_FB_FORMAT, format),
            (LCD_FB_SELECT, active),
        ] {
            let index = (base + offset) / 4;
            if index < self.external.len() {
                self.external[index] = value;
            }
            self.on_external_write(base + offset, value);
        }
    }

    pub fn set_right_eye_title(&mut self, program_id: u64) {
        self.right_eye_always_drawn = right_eye::always_drawn(program_id);
    }

    pub fn follow_right_eye_copies(&mut self, follow: bool) {
        self.right_eye.follows_copies = follow;
    }

    pub fn right_eye_captured(&mut self) {
        self.right_eye.pause();
    }

    fn watch_right_eye<R>(&mut self, see: impl FnOnce(&mut right_eye::RightEye) -> R) -> R {
        let seen = see(&mut self.right_eye);
        self.right_eye_always_drawn |= self.right_eye.is_off();
        seen
    }

    fn skips_draw(&mut self) -> bool {
        if !self.skip_unseen_right_eye {
            return false;
        }
        let target = (self.internal[REG_COLOR_BUFFER_ADDRESS] & 0x0FFF_FFFF) << 3;
        let skip = self.takes_draw_as_unseen(target);
        for (unit, (base, format)) in [(0x081, 0x08E), (0x091, 0x096), (0x099, 0x09E)].into_iter().enumerate() {
            if self.internal[REG_TEXTURE_CONFIG] & (1 << unit) != 0 {
                let size = self.internal[base + 1];
                let bits = texture::TextureFormat::from_raw(self.internal[format]).bits_per_pixel();
                let bytes = (size & 0x7FF) * ((size >> 16) & 0x7FF) * bits / 8;
                let address = (self.internal[base + 4] & 0x0FFF_FFFF) << 3;
                self.watch_right_eye(|eye| eye.sampled_by_draw_into(target, address..address.saturating_add(bytes)));
            }
        }
        let skip = skip && !self.right_eye_always_drawn;
        self.right_eye_skipped += u64::from(skip);
        skip
    }

    fn takes_draw_as_unseen(&mut self, target: u32) -> bool {
        let dimensions = self.internal[REG_FRAMEBUFFER_DIMENSIONS];
        let format = ColorFormat::from_color_buffer((self.internal[REG_COLOR_BUFFER_FORMAT] >> 16) & 7);
        let pixels = (dimensions & 0x7FF) * (((dimensions >> 12) & 0x3FF) + 1);
        let color = target..target.saturating_add(pixels * format.bytes_per_pixel() as u32);
        let uses_depth = self.internal[REG_DEPTH_COLOR_MASK] & (1 | 1 << 12) != 0;
        let depth = uses_depth.then(|| {
            let start = (self.internal[REG_DEPTH_BUFFER_ADDRESS] & 0x0FFF_FFFF) << 3;
            start..start.saturating_add(pixels * [2, 3, 3, 4][self.internal[REG_DEPTH_BUFFER_FORMAT] as usize & 3])
        });
        let lines = (raster::read_float24(&self.internal, REG_VIEWPORT_HEIGHT) * 2.0).round();
        let unshown = !self.right_eye_shown && !self.right_eye_always_drawn && self.interpolation.is_none();
        self.watch_right_eye(|eye| eye.skips_draw(color, depth, lines, unshown))
    }

    fn put_left_pictures_once_off<M: GpuMemory>(&mut self, memory: &mut M) {
        if self.right_eye_always_drawn {
            self.put_left_pictures_in_left_out_ones(memory);
        }
    }

    fn guard_right_pictures<M: GpuMemory>(&mut self, memory: &mut M) {
        for picture in self.right_eye.take_unwatched() {
            memory.guard(memory.translate(picture.start), picture.end - picture.start);
        }
    }

    fn put_left_pictures_in_left_out_ones<M: GpuMemory>(&mut self, memory: &mut M) {
        for picture in self.right_eye.take_left_out_pictures() {
            let Some(left) = picture.left_picture else { continue };
            let length = picture.at.end - picture.at.start;
            let (from, to) = (memory.translate(left), memory.translate(picture.at.start));
            self.write_back(memory, from, length);
            self.write_back(memory, to, length);
            let width = if picture.rows.width == 0 { length } else { picture.rows.width };
            let mut row = vec![0; width as usize];
            for at in (0..length).step_by((width + picture.rows.gap) as usize) {
                let row = &mut row[..width.min(length - at) as usize];
                memory.read(from + at, row);
                memory.write(to + at, row);
            }
        }
    }

    pub fn memory_fill<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        start: u32,
        end: u32,
        value: u32,
        width: u32,
    ) {
        if end <= start {
            return;
        }
        if self.skip_unseen_right_eye {
            self.right_eye.filled(&(start..end));
        }
        let length = (end - start) as usize;
        let address = memory.translate(start);
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            if let Err(error) = hardware.before_fill(memory, address, length as u32, if matches!(width, 2 | 3) { width } else { 4 }) {
                log::error!("the GPU could not write back a buffer, {error}");
            }
        }

        let bytes = value.to_le_bytes();
        let pattern = &bytes[..if matches!(width, 2 | 3) { width as usize } else { 4 }];
        log::debug!(
            "memory fill: 0x{start:08X}..0x{end:08X} with 0x{value:08X} ({width}-byte pattern)"
        );
        let mut buffer = std::mem::take(&mut self.resources.fill);
        match memory.slice_mut(address, length) {
            Some(range) => pattern::fill(range, pattern),
            None => {
                buffer.resize(length, 0);
                repeat(pattern, &mut buffer);
                memory.write(address, &buffer);
            }
        }
        self.fills += 1;
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            let filled = match memory.slice(address, length) {
                Some(range) => range,
                None => &buffer[..],
            };
            if let Err(error) = hardware.filled(address, filled) {
                log::error!("the GPU could not clear a buffer, {error}");
            }
        }
        self.resources.fill = buffer;
    }

    pub fn display_transfer<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        input_paddr: u32,
        output_paddr: u32,
        input_dimensions: u32,
        output_dimensions: u32,
        flags: u32,
    ) {
        if self.skip_unseen_right_eye {
            let size = |dimensions: u32, format: u32| (dimensions & 0xFFFF) * (dimensions >> 16) * ColorFormat::from_raw(format & 7).bytes_per_pixel() as u32;
            let input = input_paddr..input_paddr.saturating_add(size(input_dimensions, flags >> 8));
            let output = output_paddr..output_paddr.saturating_add(size(output_dimensions, flags >> 12));
            let left_out = self.watch_right_eye(|eye| eye.transferred(input, output));
            self.guard_right_pictures(memory);
            if left_out {
                log::debug!("display transfer of a picture left undrawn for the right eye's left out");
                return;
            }
            self.put_left_pictures_once_off(memory);
        }
        let input_width = input_dimensions & 0xFFFF;
        let input_height = input_dimensions >> 16;

        let flip_vertically = flags & 1 != 0;
        let input_linear = flags & (1 << 1) != 0;
        let output_tiled = input_linear != (flags & (1 << 5) != 0);
        let input_format = ColorFormat::from_raw((flags >> 8) & 7);
        let output_format = ColorFormat::from_raw((flags >> 12) & 7);
        let downscale = (flags >> 24) & 3;

        let input_bpp = input_format.bytes_per_pixel();
        let output_bpp = output_format.bytes_per_pixel();

        let (scale_x, scale_y) = match downscale {
            1 => (2u32, 1u32),
            2 => (2, 2),
            _ => (1, 1),
        };
        let output_width = (output_dimensions & 0xFFFF) / scale_x;
        let output_height = (output_dimensions >> 16) / scale_y;

        let copy_width = output_width.min(input_width / scale_x);
        let copy_height = output_height.min(input_height / scale_y);

        let crop = flags & (1 << 2) != 0;
        let skew = if flip_vertically && crop {
            input_width.saturating_sub(output_dimensions & 0xFFFF) * output_height.saturating_sub(1) * output_bpp as u32
        } else {
            0
        };
        let output_paddr = output_paddr.wrapping_add(skew);
        let (input_base, output_base) = (memory.translate(input_paddr), memory.translate(output_paddr));

        log::debug!(
            "display transfer: 0x{input_paddr:08X} {input_width}x{input_height} \
             {input_format:?} {} -> 0x{output_paddr:08X} {output_width}x{output_height} \
             {output_format:?} {} (flags 0x{flags:08X})",
            if input_linear { "linear" } else { "tiled" },
            if output_tiled { "tiled" } else { "linear" },
        );

        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            let transfer = raster::hardware::Transfer {
                input: input_base,
                output: output_base,
                input_width,
                output_width,
                output_height,
                copy: (copy_width, copy_height),
                scale: (scale_x, scale_y),
                flip: flip_vertically,
                input_linear,
                output_tiled,
                input_format,
                output_format,
            };
            match hardware.display_transfer(memory, &transfer) {
                Ok(true) => {
                    self.transfers += 1;
                    return;
                }
                Ok(false) => {}
                Err(error) => log::error!("the GPU could not transfer a buffer, {error}"),
            }
        }
        self.write_back(memory, input_base, input_width * input_height * 4);
        self.write_back(memory, output_base, output_width * output_height * 4);
        if copy_width == 0 || copy_height == 0 {
            return;
        }

        let mut input = vec![0u8; (input_width * input_height) as usize * input_bpp];
        memory.read(input_base, &mut input);
        let mut output = vec![0u8; (output_width * output_height) as usize * output_bpp];
        memory.read(output_base, &mut output);

        let whole_tiles = [copy_width, copy_height, input_width, output_width].iter().all(|n| n % 8 == 0);
        if input_format == ColorFormat::Rgba8
            && output_format == ColorFormat::Rgba8
            && !input_linear
            && output_tiled
            && !flip_vertically
            && (scale_x, scale_y) == (2, 2)
            && whole_tiles
            && copy_width * 2 <= input_width
            && copy_height * 2 <= input_height
        {
            halve_tiles(&input, input_width, &mut output, output_width, (copy_width, copy_height));
            memory.write(output_base, &output);
            self.transfers += 1;
            return;
        }

        let trace_pixels = std::env::var("ZAKURO_TRACE_PIXELS").is_ok();
        let mut distinct = std::collections::HashSet::new();

        if (scale_x, scale_y) == (1, 1) && !trace_pixels {
            let from = Buffer { width: input_width, tiled: !input_linear, format: input_format };
            let to = Buffer { width: output_width, tiled: output_tiled, format: output_format };
            let flip = flip_vertically.then_some(output_height);
            convert(&input, from, &mut output, to, (copy_width, copy_height), flip);
            memory.write(output_base, &output);
            self.transfers += 1;
            return;
        }

        for y in 0..copy_height {
            let out_y = if flip_vertically { output_height - 1 - y } else { y };
            for x in 0..copy_width {
                let dst = if output_tiled {
                    morton(x, out_y, output_width, output_bpp)
                } else {
                    (out_y * output_width + x) as usize * output_bpp
                };
                if dst + output_bpp > output.len() {
                    continue;
                }

                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for dy in 0..scale_y {
                    for dx in 0..scale_x {
                        let src_x = x * scale_x + dx;
                        let src_y = y * scale_y + dy;
                        let src = if input_linear {
                            (src_y * input_width + src_x) as usize * input_bpp
                        } else {
                            morton(src_x, src_y, input_width, input_bpp)
                        };
                        if src + input_bpp > input.len() {
                            continue;
                        }
                        let sample = input_format.decode(&input[src..src + input_bpp]);
                        for (total, value) in sum.iter_mut().zip(sample) {
                            *total += value as u32;
                        }
                        count += 1;
                    }
                }
                if count == 0 {
                    continue;
                }
                let pixel = sum.map(|total| ((total + count / 2) / count) as u8);
                if trace_pixels {
                    distinct.insert(pixel);
                }
                output_format.encode(pixel, &mut output[dst..dst + output_bpp]);
            }
        }
        if trace_pixels {
            log::debug!(
                "display transfer input 0x{input_paddr:08X}: {} distinct pixel(s), sample {:?}",
                distinct.len(),
                distinct.iter().take(5).collect::<Vec<_>>()
            );
        }

        memory.write(output_base, &output);
        self.transfers += 1;
    }

    pub fn texture_copy<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        input_paddr: u32,
        output_paddr: u32,
        size: u32,
        input_gap: u32,
        output_gap: u32,
    ) {
        let input_width = (input_gap & 0xFFFF) * 16;
        let input_skip = (input_gap >> 16) * 16;
        let span = |width: u32, skip: u32| if width == 0 { size } else { size + size.div_ceil(width) * skip };
        if self.skip_unseen_right_eye {
            let from = input_paddr..input_paddr.saturating_add(span(input_width, input_skip));
            let to = output_paddr..output_paddr.saturating_add(span((output_gap & 0xFFFF) * 16, (output_gap >> 16) * 16));
            let rows = right_eye::Rows::new((output_gap & 0xFFFF) * 16, (output_gap >> 16) * 16);
            self.watch_right_eye(|eye| eye.copied(&from, &to, rows));
            self.guard_right_pictures(memory);
            self.put_left_pictures_once_off(memory);
        }
        let (input, output) = (memory.translate(input_paddr), memory.translate(output_paddr));
        let output_width = (output_gap & 0xFFFF) * 16;
        let output_skip = (output_gap >> 16) * 16;

        log::debug!(
            "texture copy: 0x{input_paddr:08X} -> 0x{output_paddr:08X} size 0x{size:X}"
        );

        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            let copy = raster::hardware::TileCopy {
                input,
                output,
                size,
                input_line: (input_width, input_skip),
                output_line: (output_width, output_skip),
            };
            match hardware.texture_copy(memory, &copy) {
                Ok(true) => {
                    self.transfers += 1;
                    return;
                }
                Ok(false) => {}
                Err(error) => log::error!("the GPU could not copy a texture, {error}"),
            }
        }
        self.write_back(memory, input, span(input_width, input_skip));
        self.write_back(memory, output, span(output_width, output_skip));

        let (mut src, mut dst) = (input, output);

        if input_width == 0 || output_width == 0 {
            let mut buffer = vec![0u8; size as usize];
            memory.read(src, &mut buffer);
            memory.write(dst, &buffer);
            self.transfers += 1;
            return;
        }

        let (mut input_left, mut output_left, mut remaining) = (input_width, output_width, size);
        let mut buffer = Vec::new();
        while remaining > 0 {
            let run = input_left.min(output_left).min(remaining);
            buffer.resize(run as usize, 0);
            memory.read(src, &mut buffer);
            memory.write(dst, &buffer);
            (src, dst, remaining) = (src + run, dst + run, remaining - run);
            (input_left, output_left) = (input_left - run, output_left - run);
            if input_left == 0 {
                (input_left, src) = (input_width, src + input_skip);
            }
            if output_left == 0 {
                (output_left, dst) = (output_width, dst + output_skip);
            }
        }
        self.transfers += 1;
    }

    pub fn process_command_list<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        paddr: u32,
        size: u32,
    ) {
        let start = std::time::Instant::now();
        if self.right_eye_shown {
            self.put_left_pictures_in_left_out_ones(memory);
        }
        self.resources.textures.begin_list();
        if self.resources.hands_out() && memory.writes().is_some() {
            self.scout(memory, paddr, size);
        }
        self.run_command_list(memory, renderer, paddr, size);
        self.ahead.clear();
        self.busy += start.elapsed();
    }

    fn scout<M: GpuMemory>(&mut self, memory: &mut M, paddr: u32, size: u32) {
        let mut scout = self.scout.take().unwrap_or_else(|| Box::new(Gpu { scouting: true, ..Gpu::new() }));
        scout.internal.copy_from_slice(&self.internal);
        scout.set_view(self.view());
        scout.vertex_shader.clone_from(&self.vertex_shader);
        scout.geometry_shader.clone_from(&self.geometry_shader);
        scout.fixed_attributes = self.fixed_attributes;
        scout.fixed_attribute_staging = self.fixed_attribute_staging;
        scout.fixed_attribute_words = self.fixed_attribute_words;
        scout.immediate.attributes = self.immediate.attributes;
        scout.immediate.next_attribute = self.immediate.next_attribute;
        scout.immediate.vertices.clear();
        scout.skip_unseen_right_eye = self.skip_unseen_right_eye;
        if self.skip_unseen_right_eye {
            scout.right_eye_shown = self.right_eye_shown || self.interpolation.is_some();
            scout.right_eye_always_drawn = self.right_eye_always_drawn;
            scout.right_eye = self.right_eye.rehearsal();
        }
        scout.run_command_list(memory, &mut SoftwareRenderer::default(), paddr, size);
        std::mem::swap(&mut self.ahead, &mut scout.ahead);
        raster::Handed::start(&self.ahead);
        self.scout = Some(scout);
    }

    #[cfg(feature = "vulkan")]
    pub fn release_image_reserve(&mut self) {
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.release_image_reserve();
        }
    }

    #[cfg(feature = "vulkan")]
    pub fn enable_hardware_renderer(
        &mut self,
        scale: u32,
        device: Option<std::sync::Arc<SharedDevice>>,
        title: Option<u64>,
    ) -> Result<String, String> {
        let kept = title.and_then(raster::hardware::pipeline_cache);
        let mut hardware = match device {
            Some(device) => raster::hardware::Hardware::with_device(device, true, kept)?,
            None => raster::hardware::Hardware::with_device(std::sync::Arc::new(raster::hardware::own_device()?), false, kept)?,
        };
        let scale = hardware.set_scale(scale) as f32 / 2.0;
        let shaded = if hardware.shades() { "" } else { ", vertices shaded on the CPU," };
        let direct = if hardware.direct() { ", shown straight from the GPU," } else { "" };
        let name = format!("{} at {scale}x{shaded}{direct}", hardware.name());
        self.resources.hardware = Some(hardware);
        self.resources.textures.set_upscale(backend::renderer_options().map_or(TextureUpscale::Off, |options| options.texture_upscale));
        self.resources.textures.set_redraw(backend::renderer_options().is_some_and(|options| options.redraw_text));
        Ok(name)
    }

    pub fn set_texture_pack(&mut self, pack: Option<std::sync::Arc<pack::Pack>>) -> bool {
        #[cfg(feature = "vulkan")]
        let pack = pack.filter(|_| self.resources.hardware.is_some());
        #[cfg(not(feature = "vulkan"))]
        let pack = pack.filter(|_| false);
        let drawn = pack.is_some();
        self.resources.textures.set_pack(pack);
        drawn
    }

    pub fn draws_on_gpu(&self) -> bool {
        #[cfg(feature = "vulkan")]
        if self.resources.hardware.is_some() {
            return true;
        }
        false
    }

    pub fn shows_directly(&self) -> bool {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_ref() {
            return hardware.direct();
        }
        false
    }

    pub fn screen_image(&mut self, screen: ScreenRef) -> Option<GpuScreen> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            match hardware.screen_image(screen) {
                Ok(image) => return image,
                Err(error) => log::error!("the GPU could not show a screen, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = screen;
        None
    }

    pub fn set_in_background(&self, in_background: bool) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_ref() {
            hardware.set_in_background(in_background);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = in_background;
    }

    pub fn set_interpolation(&mut self, on: bool) -> bool {
        let on = on && self.shows_directly();
        if !on {
            self.set_twins(false);
        }
        self.interpolation = on.then(Default::default);
        on
    }

    pub fn interpolates(&self) -> bool {
        self.interpolation.is_some()
    }

    pub fn set_twins(&mut self, twins: bool) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.set_twins(twins && self.interpolation.is_some());
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = twins;
    }

    pub fn refresh_done(&mut self) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.refresh_done();
        }
    }

    pub fn frame_done(&mut self) -> Option<Matches> {
        self.interpolation.as_mut().map(interpolation::Interpolation::frame_done)
    }

    pub fn between_image(&mut self, screen: ScreenRef) -> Option<GpuScreen> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            match hardware.between_image(screen) {
                Ok(image) => return image,
                Err(error) => log::error!("the GPU could not show a picture in between, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = screen;
        None
    }

    pub fn film(&mut self, at: u64, screens: [Result<GpuScreen, FilmedScreen>; 2]) -> Option<Filmed> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            return hardware.film(at, screens).unwrap_or_else(|error| {
                log::error!("the GPU could not film the screens, {error}");
                None
            });
        }
        let [Err(top), Err(bottom)] = screens else { return None };
        Some((at, [top, bottom]))
    }

    pub fn film_end(&mut self) {
        #[cfg(feature = "vulkan")]
        if let Some(Err(error)) = self.resources.hardware.as_mut().map(|hardware| hardware.film_end()) {
            log::error!("the GPU could not finish filming, {error}");
        }
    }

    pub fn upright_picture(&mut self, screen: ScreenRef, between: bool) -> Option<Picture> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            return hardware.upright_picture(screen, between);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (screen, between);
        None
    }

    pub fn scale(&self) -> u32 {
        (self.scale2() / 2).max(1)
    }

    pub fn scaled(&self, size: u32) -> u32 {
        size * self.scale2() / 2
    }

    fn scale2(&self) -> u32 {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_ref() {
            return hardware.scale2();
        }
        2
    }

    pub fn scaled_screen(&mut self, addr: u32, size: (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            return hardware.screen(addr, size, stride, format, guest);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (addr, size, stride, format, guest);
        None
    }

    pub fn scaled_picture(&mut self, screen: ScreenRef) -> Option<Picture> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            match hardware.picture(screen) {
                Ok(picture) => return picture,
                Err(error) => log::error!("the GPU could not show a screen, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = screen;
        None
    }

    #[track_caller]
    pub fn sync_memory<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) {
        let all_of_memory = len == u32::MAX;
        if self.skip_unseen_right_eye && !all_of_memory {
            self.watch_right_eye(|eye| eye.touched_by_cpu(&(addr..addr.saturating_add(len)), |paddr| memory.translate(paddr)));
        }
        if all_of_memory || self.right_eye_always_drawn {
            self.put_left_pictures_in_left_out_ones(memory);
        }
        self.write_back(memory, addr, len);
    }

    #[track_caller]
    fn write_back<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            if let Err(error) = hardware.sync(memory, addr, len) {
                log::error!("the GPU could not write back a buffer, {error}");
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (memory, addr, len);
    }

    #[track_caller]
    pub fn sync_depth<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) {
        if self.skip_unseen_right_eye {
            self.watch_right_eye(|eye| eye.read_by_cpu(&(addr..addr.saturating_add(len)), |paddr| memory.translate(paddr)));
            self.put_left_pictures_once_off(memory);
        }
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            if let Err(error) = hardware.sync_depth(memory, addr, len) {
                log::error!("the GPU could not write back a buffer, {error}");
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (memory, addr, len);
    }

    fn run_command_list<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        paddr: u32,
        size: u32,
    ) {
        let mut words = std::mem::take(&mut self.resources.words);
        read_command_buffer(memory, paddr, size, &mut words);
        let mut jumps = 0u32;
        self.pending_jump = None;

        let mut index = 0usize;
        while index + 1 < words.len() {
            let data = words[index];
            let header = words[index + 1];
            index += 2;

            let register = (header & 0xFFFF) as usize;
            let mask = (header >> 16) & 0xF;
            let extra = ((header >> 20) & 0xFF) as usize;
            let consecutive = header & 0x8000_0000 != 0;

            if register >= self.internal.len() {
                log::debug!(
                    "command list stops at word {}/{}: register 0x{register:04X} is out of range",
                    index - 2,
                    words.len()
                );
                break;
            }

            let burst = &words[index..(index + extra).min(words.len())];
            self.run_command(memory, renderer, register, mask, consecutive, data, burst);
            index += burst.len();

            if !extra.is_multiple_of(2) {
                index += 1;
            }
            index = index.min(words.len());

            if let Some((address, size)) = self.pending_jump.take() {
                jumps += 1;
                if jumps > 0x10000 {
                    log::warn!("command list jumps more than {jumps} times; stopping");
                    break;
                }
                read_command_buffer(memory, address, size, &mut words);
                index = 0;
            }
        }
        self.resources.words = words;

        self.flush_immediate(memory);
        self.command_lists += 1;
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn run_command<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        register: usize,
        mask: u32,
        consecutive: bool,
        first: u32,
        burst: &[u32],
    ) {
        let plain = PLAIN_UNTIL[register] as usize - register;
        if plain > 0 {
            self.flush_immediate(memory);
            let bits = BYTE_MASKS[mask as usize];
            if !consecutive {
                let value = burst.last().copied().unwrap_or(first);
                let slot = &mut self.internal[register];
                *slot = (*slot & !bits) | (value & bits);
                return;
            }
            let count = plain.min(burst.len() + 1);
            let slots = &mut self.internal[register..register + count];
            slots[0] = (slots[0] & !bits) | (first & bits);
            for (slot, &value) in slots[1..].iter_mut().zip(burst) {
                *slot = (*slot & !bits) | (value & bits);
            }
            for (i, &value) in burst.iter().enumerate().skip(count - 1) {
                self.write_internal(memory, renderer, register + 1 + i, value, mask);
            }
            return;
        }
        if mask == 0xF && self.write_port(memory, renderer, register, consecutive, first, burst) {
            return;
        }
        self.write_internal(memory, renderer, register, first, mask);
        for (i, &value) in burst.iter().enumerate() {
            let target = if consecutive { register + 1 + i } else { register };
            self.write_internal(memory, renderer, target, value, mask);
        }
    }

    fn write_port<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        register: usize,
        consecutive: bool,
        first: u32,
        burst: &[u32],
    ) -> bool {
        let last = if consecutive { register + burst.len() } else { register };
        let words = || std::iter::once(&first).chain(burst);
        match register {
            REG_VS_BLOCK..=REG_VS_BLOCK_END | REG_GS_BLOCK..=REG_GS_BLOCK_END => {
                let vertex = register >= REG_VS_BLOCK;
                let block = if vertex { REG_VS_BLOCK } else { REG_GS_BLOCK };
                let (offset, end) = (register - block, last - block);
                match offset {
                    SHADER_UNIFORM_INDEX if !consecutive => {
                        self.flush_immediate(memory);
                        let (unit, _) = self.units(vertex);
                        unit.set_float_uniform_index(burst.last().copied().unwrap_or(first));
                    }
                    SHADER_UNIFORM_INDEX if end <= SHADER_UNIFORM_DATA_END => {
                        self.flush_immediate(memory);
                        let (unit, _) = self.units(vertex);
                        unit.set_float_uniform_index(first);
                        unit.upload_float_uniforms(burst);
                    }
                    SHADER_UNIFORM_DATA..=SHADER_UNIFORM_DATA_END if end <= SHADER_UNIFORM_DATA_END => {
                        self.flush_immediate(memory);
                        let (unit, _) = self.units(vertex);
                        unit.upload_float_uniform(first);
                        unit.upload_float_uniforms(burst);
                    }
                    SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END if end <= SHADER_PROGRAM_DATA_END => {
                        self.flush_immediate(memory);
                        let mirror = vertex && self.internal[REG_VS_COM_MODE] & 1 == 0;
                        let (unit, other) = self.units(vertex);
                        for &word in words() {
                            unit.upload_program(word);
                            if mirror {
                                other.upload_program(word);
                            }
                            if vertex {
                                renderer.upload_shader_code(word);
                            }
                        }
                    }
                    SHADER_DESCRIPTOR_DATA..=SHADER_DESCRIPTOR_DATA_END if end <= SHADER_DESCRIPTOR_DATA_END => {
                        self.flush_immediate(memory);
                        let mirror = vertex && self.internal[REG_VS_COM_MODE] & 1 == 0;
                        let (unit, other) = self.units(vertex);
                        for &word in words() {
                            unit.upload_descriptor(word);
                            if mirror {
                                other.upload_descriptor(word);
                            }
                            if vertex {
                                renderer.upload_shader_operand_descriptor(word);
                            }
                        }
                    }
                    _ => return false,
                }
            }
            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END if last <= lighting::REG_TABLE_DATA_END && self.scouting => {
                self.flush_immediate(memory);
                self.pass_table_words(register, 1 + burst.len());
            }
            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END if last <= lighting::REG_TABLE_DATA_END => {
                self.flush_immediate(memory);
                self.resources.light_tables.write_all(&mut self.internal, [std::slice::from_ref(&first), burst]);
            }
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END if last <= proctex::REG_TABLE_DATA_END && self.scouting => {
                self.flush_immediate(memory);
                self.pass_table_words(register, 1 + burst.len());
            }
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END if last <= proctex::REG_TABLE_DATA_END => {
                self.flush_immediate(memory);
                for &word in words() {
                    self.resources.proctex_tables.write(&mut self.internal, word);
                }
            }
            fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END if last <= fog::REG_TABLE_DATA_END && self.scouting => {
                self.flush_immediate(memory);
                self.pass_table_words(register, 1 + burst.len());
            }
            fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END if last <= fog::REG_TABLE_DATA_END => {
                self.flush_immediate(memory);
                for &word in words() {
                    self.resources.fog_table.write(&mut self.internal, word);
                }
            }
            _ => return false,
        }
        if consecutive {
            self.internal[register] = first;
            self.internal[register + 1..=last].copy_from_slice(burst);
        } else {
            self.internal[register] = burst.last().copied().unwrap_or(first);
        }
        true
    }

    fn pass_table_words(&mut self, register: usize, count: usize) {
        let (register, wrapping_bits) = match register {
            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END => (lighting::REG_TABLE_INDEX, 0xFF),
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END => (proctex::REG_TABLE_INDEX, 0xFF),
            _ => (fog::REG_TABLE_INDEX, u32::MAX),
        };
        let index = &mut self.internal[register];
        *index = (*index & !wrapping_bits) | (index.wrapping_add(count as u32) & wrapping_bits);
    }

    fn units(&mut self, vertex: bool) -> (&mut shader::ShaderUnit, &mut shader::ShaderUnit) {
        if vertex {
            (&mut self.vertex_shader, &mut self.geometry_shader)
        } else {
            (&mut self.geometry_shader, &mut self.vertex_shader)
        }
    }

    fn prepare_shaders(&mut self) {
        self.vertex_shader.prepare();
        if self.internal[REG_GEOSTAGE_CONFIG] & 0x3 == 2 {
            self.geometry_shader.prepare();
        }
    }

    #[inline]
    fn flush_immediate<M: GpuMemory>(&mut self, memory: &mut M) {
        if !self.immediate.vertices.is_empty() {
            self.draw_immediate(memory);
        }
    }

    #[inline(never)]
    fn draw<M: GpuMemory>(&mut self, memory: &mut M, renderer: &mut dyn Renderer, indexed: bool) {
        if self.scouting {
            if self.skips_draw() {
                self.ahead.push_back(None);
                return;
            }
            self.prepare_shaders();
            let handed = raster::hand_out(
                &self.internal,
                &self.vertex_shader,
                &self.geometry_shader,
                &self.fixed_attributes,
                memory,
                &mut self.resources,
                indexed,
            );
            self.ahead.push_back(handed);
            return;
        }
        if self.skips_draw() {
            self.ahead.pop_front();
            return;
        }
        self.put_left_pictures_once_off(memory);
        self.draw_calls += 1;
        renderer.draw(DrawCall {
            indexed,
            registers: &self.internal,
        });
        self.prepare_shaders();
        let handed = self.ahead.pop_front().flatten();
        let geometry = self.internal[REG_GEOSTAGE_CONFIG] & 0x3 == 2;
        let twins = self.resources.twins();
        let between = match self.interpolation.as_mut() {
            Some(interpolation) => interpolation.draw(&self.internal, &self.vertex_shader, geometry.then_some(&self.geometry_shader), twins),
            None => None,
        };
        self.resources.set_pass(if between.is_some() { raster::Pass::Twinned } else { raster::Pass::Real });
        let vertices = raster::draw(
            &self.internal,
            &self.vertex_shader,
            &self.geometry_shader,
            &self.fixed_attributes,
            memory,
            &mut self.resources,
            indexed,
            handed.zip(Some(&self.ahead)),
        );
        if let Some(mut between) = between {
            self.swap_uniforms(&mut between);
            self.resources.set_pass(raster::Pass::Twin);
            raster::draw(
                &self.internal,
                &self.vertex_shader,
                &self.geometry_shader,
                &self.fixed_attributes,
                memory,
                &mut self.resources,
                indexed,
                None,
            );
            self.swap_uniforms(&mut between);
            if let Some(interpolation) = &mut self.interpolation {
                interpolation.give_back(between);
            }
        }
        self.resources.set_pass(raster::Pass::Real);
        self.vertices_drawn += vertices as u64;
    }

    fn swap_uniforms(&mut self, uniforms: &mut interpolation::Uniforms) {
        std::mem::swap(&mut *self.vertex_shader.float_uniforms, uniforms);
    }

    #[inline(never)]
    fn draw_immediate<M: GpuMemory>(&mut self, memory: &mut M) {
        let vertices = std::mem::take(&mut self.immediate.vertices);
        if self.skips_draw() || self.scouting {
            return;
        }
        self.put_left_pictures_once_off(memory);
        self.draw_calls += 1;
        self.vertices_drawn += vertices.len() as u64;
        self.prepare_shaders();
        raster::draw_immediate(
            &self.internal,
            &self.vertex_shader,
            &self.geometry_shader,
            memory,
            &mut self.resources,
            &vertices,
        );
    }

    fn write_internal<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        register: usize,
        value: u32,
        mask: u32,
    ) {
        if register >= self.internal.len() {
            return;
        }

        if !(REG_FIXED_ATTRIBUTE_DATA..=REG_FIXED_ATTRIBUTE_DATA_END).contains(&register) {
            self.flush_immediate(memory);
        }

        let write_mask = BYTE_MASKS[mask as usize & 0xF];
        let old = self.internal[register];
        let new = (old & !write_mask) | (value & write_mask);
        self.internal[register] = new;

        match register {
            REG_DRAW_ARRAYS | REG_DRAW_ELEMENTS => self.draw(memory, renderer, register == REG_DRAW_ELEMENTS),

            REG_CMDBUF_JUMP0 | REG_CMDBUF_JUMP1 => {
                let channel = register - REG_CMDBUF_JUMP0;
                let size = (self.internal[REG_CMDBUF_SIZE0 + channel] & 0x1F_FFFF) * 8;
                let address = (self.internal[REG_CMDBUF_ADDR0 + channel] & 0x1FFF_FFFF) * 8;
                self.pending_jump = Some((address, size));
            }

            REG_FIXED_ATTRIBUTE_INDEX => {
                self.fixed_attribute_words = 0;
                self.immediate.next_attribute = 0;
            }
            REG_FIXED_ATTRIBUTE_DATA..=REG_FIXED_ATTRIBUTE_DATA_END => {
                self.fixed_attribute_staging[self.fixed_attribute_words] = new;
                self.fixed_attribute_words += 1;
                if self.fixed_attribute_words == 3 {
                    self.fixed_attribute_words = 0;
                    let [a, b, c] = self.fixed_attribute_staging;
                    let attribute = [
                        shader::isa::decode_float24(c & 0x00FF_FFFF),
                        shader::isa::decode_float24(((b & 0xFFFF) << 8) | (c >> 24)),
                        shader::isa::decode_float24(((a & 0xFF) << 16) | (b >> 16)),
                        shader::isa::decode_float24(a >> 8),
                    ];
                    let index = (self.internal[REG_FIXED_ATTRIBUTE_INDEX] & 0xF) as usize;
                    if index < 15 {
                        self.fixed_attributes[index] = attribute;
                        self.internal[REG_FIXED_ATTRIBUTE_INDEX] =
                            (self.internal[REG_FIXED_ATTRIBUTE_INDEX] & !0xF) | (index as u32 + 1);
                    } else {
                        let immediate = &mut self.immediate;
                        immediate.attributes[immediate.next_attribute] = attribute;
                        let last = (self.internal[REG_VS_ATTRIBUTE_COUNT] & 0xF) as usize;
                        if immediate.next_attribute < last {
                            immediate.next_attribute += 1;
                        } else {
                            immediate.next_attribute = 0;
                            immediate.vertices.push(immediate.attributes);
                        }
                    }
                }
            }

            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END if self.scouting => self.pass_table_words(register, 1),
            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END => {
                self.resources.light_tables.write(&mut self.internal, new);
            }
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END if self.scouting => self.pass_table_words(register, 1),
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END => {
                self.resources.proctex_tables.write(&mut self.internal, new);
            }
            fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END if self.scouting => self.pass_table_words(register, 1),
            fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END => {
                self.resources.fog_table.write(&mut self.internal, new);
            }
            REG_GS_BLOCK..=REG_GS_BLOCK_END => {
                configure_shader(&mut self.geometry_shader, register - REG_GS_BLOCK, new);
            }
            REG_VS_BLOCK..=REG_VS_BLOCK_END => {
                let offset = register - REG_VS_BLOCK;
                configure_shader(&mut self.vertex_shader, offset, new);
                let program = matches!(
                    offset,
                    SHADER_PROGRAM_INDEX..=SHADER_PROGRAM_DATA_END
                        | SHADER_DESCRIPTOR_INDEX..=SHADER_DESCRIPTOR_DATA_END
                );
                if program && self.internal[REG_VS_COM_MODE] & 1 == 0 {
                    configure_shader(&mut self.geometry_shader, offset, new);
                }
                match offset {
                    SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END => renderer.upload_shader_code(new),
                    SHADER_DESCRIPTOR_DATA..=SHADER_DESCRIPTOR_DATA_END => {
                        renderer.upload_shader_operand_descriptor(new)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn repeat(pattern: &[u8], bytes: &mut [u8]) {
    let first = pattern.len().min(bytes.len());
    bytes[..first].copy_from_slice(&pattern[..first]);
    let mut done = first;
    while done < bytes.len() {
        let more = done.min(bytes.len() - done);
        bytes.copy_within(..more, done);
        done += more;
    }
}

fn read_command_buffer<M: GpuMemory>(memory: &mut M, paddr: u32, size: u32, words: &mut Vec<u32>) {
    let addr = memory.translate(paddr);
    words.clear();
    match memory.slice(addr, size as usize) {
        Some(bytes) => words.extend(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c))),
        None => {
            let mut bytes = vec![0u8; size as usize];
            memory.read(addr, &mut bytes);
            words.extend(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)));
        }
    }
}

const REG_GS_BLOCK_END: usize = REG_GS_BLOCK + SHADER_BLOCK_SIZE - 1;
const REG_VS_BLOCK_END: usize = REG_VS_BLOCK + SHADER_BLOCK_SIZE - 1;

const BYTE_MASKS: [u32; 16] = {
    let mut masks = [0; 16];
    let mut mask = 0;
    while mask < 16 {
        let mut byte = 0;
        while byte < 4 {
            if mask & (1 << byte) != 0 {
                masks[mask] |= 0xFF << (byte * 8);
            }
            byte += 1;
        }
        mask += 1;
    }
    masks
};

static PLAIN_UNTIL: [u16; INTERNAL_REGISTER_WORDS] = {
    let mut until = [0; INTERNAL_REGISTER_WORDS];
    let mut end = INTERNAL_REGISTER_WORDS;
    let mut register = INTERNAL_REGISTER_WORDS;
    while register > 0 {
        register -= 1;
        if !plain(register) {
            end = register;
        }
        until[register] = end as u16;
    }
    until
};

const fn plain(register: usize) -> bool {
    match register {
        REG_DRAW_ARRAYS | REG_DRAW_ELEMENTS | REG_CMDBUF_JUMP0 | REG_CMDBUF_JUMP1 => false,
        REG_FIXED_ATTRIBUTE_INDEX..=REG_FIXED_ATTRIBUTE_DATA_END => false,
        lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END
        | proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END
        | fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END => false,
        REG_GS_BLOCK..=REG_GS_BLOCK_END => !configures_shader(register - REG_GS_BLOCK),
        REG_VS_BLOCK..=REG_VS_BLOCK_END => !configures_shader(register - REG_VS_BLOCK),
        _ => true,
    }
}

const fn configures_shader(offset: usize) -> bool {
    matches!(
        offset,
        SHADER_BOOL_UNIFORMS
            | SHADER_INT_UNIFORMS..=SHADER_INT_UNIFORMS_END
            | SHADER_ENTRY_POINT
            | SHADER_UNIFORM_INDEX..=SHADER_UNIFORM_DATA_END
            | SHADER_PROGRAM_INDEX..=SHADER_PROGRAM_DATA_END
            | SHADER_DESCRIPTOR_INDEX..=SHADER_DESCRIPTOR_DATA_END
    )
}

fn configure_shader(unit: &mut shader::ShaderUnit, offset: usize, value: u32) {
    match offset {
        SHADER_BOOL_UNIFORMS => unit.bool_uniforms = (value & 0xFFFF) as u16,
        SHADER_INT_UNIFORMS..=SHADER_INT_UNIFORMS_END => {
            unit.int_uniforms[offset - SHADER_INT_UNIFORMS] = value.to_le_bytes();
        }
        SHADER_ENTRY_POINT => unit.entry_point = value & (shader::PROGRAM_SIZE as u32 - 1),
        SHADER_UNIFORM_INDEX => unit.set_float_uniform_index(value),
        SHADER_UNIFORM_DATA..=SHADER_UNIFORM_DATA_END => unit.upload_float_uniform(value),
        SHADER_PROGRAM_INDEX => {
            unit.program_write_offset = value as usize & (shader::PROGRAM_SIZE - 1);
        }
        SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END => unit.upload_program(value),
        SHADER_DESCRIPTOR_INDEX => {
            unit.descriptor_write_offset = value as usize & (shader::DESCRIPTOR_SIZE - 1);
        }
        SHADER_DESCRIPTOR_DATA..=SHADER_DESCRIPTOR_DATA_END => unit.upload_descriptor(value),
        _ => {}
    }
}

#[inline]
fn morton(x: u32, y: u32, width: u32, bytes_per_pixel: usize) -> usize {
    format::morton_offset(x, y, width, bytes_per_pixel as u32) as usize
}

fn halve_tiles(input: &[u8], input_width: u32, output: &mut [u8], output_width: u32, (width, height): (u32, u32)) {
    for y in (0..height).step_by(8) {
        for x in (0..width).step_by(8) {
            let tile = morton(x, y, output_width, 4);
            for quarter in 0..4 {
                let (dx, dy) = (quarter & 1, quarter >> 1);
                let from = morton(x * 2 + dx * 8, y * 2 + dy * 8, input_width, 4);
                let to = tile + (dx as usize * 16 + dy as usize * 32) * 4;
                let pixels = input[from..from + 256].as_chunks::<16>().0;
                for (four, out) in pixels.iter().zip(output[to..to + 64].as_chunks_mut::<4>().0) {
                    for (channel, value) in out.iter_mut().enumerate() {
                        let sum: u32 = (0..4).map(|pixel| four[pixel * 4 + channel] as u32).sum();
                        *value = ((sum + 2) / 4) as u8;
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Buffer {
    width: u32,
    tiled: bool,
    format: ColorFormat,
}

impl Buffer {
    #[inline]
    fn offset(self, x: u32, y: u32, bytes_per_pixel: usize) -> usize {
        if self.tiled {
            morton(x, y, self.width, bytes_per_pixel)
        } else {
            (y * self.width + x) as usize * bytes_per_pixel
        }
    }
}

fn convert(input: &[u8], from: Buffer, output: &mut [u8], to: Buffer, size: (u32, u32), flip: Option<u32>) {
    fn pixels<const IN: usize, const OUT: usize>(
        (input, from): (&[u8], Buffer),
        (output, to): (&mut [u8], Buffer),
        (width, height): (u32, u32),
        flip: Option<u32>,
        decode: impl Fn(&[u8]) -> [u8; 4],
        encode: impl Fn([u8; 4], &mut [u8]),
    ) {
        for y in 0..height {
            let out_y = flip.map_or(y, |height| height - 1 - y);
            for x in 0..width {
                let (src, dst) = (from.offset(x, y, IN), to.offset(x, out_y, OUT));
                if let (Some(pixel), Some(out)) = (input.get(src..src + IN), output.get_mut(dst..dst + OUT)) {
                    encode(decode(pixel), out);
                }
            }
        }
    }
    fn into<const IN: usize>(input: (&[u8], Buffer), output: (&mut [u8], Buffer), size: (u32, u32), flip: Option<u32>, decode: impl Fn(&[u8]) -> [u8; 4]) {
        use ColorFormat::*;
        match output.1.format {
            Rgba8 => pixels::<IN, 4>(input, output, size, flip, decode, |p, o| Rgba8.encode(p, o)),
            Rgb8 => pixels::<IN, 3>(input, output, size, flip, decode, |p, o| Rgb8.encode(p, o)),
            Rgb565 => pixels::<IN, 2>(input, output, size, flip, decode, |p, o| Rgb565.encode(p, o)),
            Rgb5A1 => pixels::<IN, 2>(input, output, size, flip, decode, |p, o| Rgb5A1.encode(p, o)),
            Rgba4 => pixels::<IN, 2>(input, output, size, flip, decode, |p, o| Rgba4.encode(p, o)),
        }
    }
    use ColorFormat::*;
    let (input, output) = ((input, from), (output, to));
    match from.format {
        Rgba8 => into::<4>(input, output, size, flip, |p| Rgba8.decode(p)),
        Rgb8 => into::<3>(input, output, size, flip, |p| Rgb8.decode(p)),
        Rgb565 => into::<2>(input, output, size, flip, |p| Rgb565.decode(p)),
        Rgb5A1 => into::<2>(input, output, size, flip, |p| Rgb5A1.decode(p)),
        Rgba4 => into::<2>(input, output, size, flip, |p| Rgba4.decode(p)),
    }
}

fn external_index(gsp_offset: u32) -> Option<usize> {
    let byte_offset = gsp_offset.checked_sub(0x0040_0000)?;
    Some(byte_offset as usize / 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn transfer_speed() {
        const OUTPUT: u32 = 0x10_0000;
        let formats = [ColorFormat::Rgba8, ColorFormat::Rgb8, ColorFormat::Rgb565, ColorFormat::Rgb5A1, ColorFormat::Rgba4];
        let (width, height) = (240u32, 400u32);
        let size = width | height << 16;
        let input: Vec<u8> = (0..width * height * 4).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for (from, to) in [(0, 0), (0, 1), (1, 1), (2, 2), (3, 4), (4, 3)] {
            let (input_format, output_format) = (formats[from as usize], formats[to as usize]);
            for flags in [0u32, 2, 1] {
                let flags = flags | from << 8 | to << 12;
                let (input_tiled, output_tiled) = (flags & 2 == 0, flags & 2 != 0);
                let plain = |out: &mut [u8]| {
                    let (ib, ob) = (input_format.bytes_per_pixel(), output_format.bytes_per_pixel());
                    for y in 0..height {
                        let out_y = if flags & 1 != 0 { height - 1 - y } else { y };
                        for x in 0..width {
                            let src = if input_tiled { morton(x, y, width, ib) } else { (y * width + x) as usize * ib };
                            let dst = if output_tiled { morton(x, out_y, width, ob) } else { (out_y * width + x) as usize * ob };
                            output_format.encode(input_format.decode(&input[src..src + ib]), &mut out[dst..dst + ob]);
                        }
                    }
                };
                let mut memory = FlatMemory(vec![0; 2 * OUTPUT as usize]);
                memory.0[..input.len()].copy_from_slice(&input);
                let mut gpu = Gpu::new();
                gpu.display_transfer(&mut memory, 0, OUTPUT, size, size, flags);
                let bytes = (width * height) as usize * output_format.bytes_per_pixel();
                let mut expected = vec![0u8; bytes];
                plain(&mut expected);
                assert!(expected == memory.0[OUTPUT as usize..][..bytes], "flags 0x{flags:X}");
                let start = std::time::Instant::now();
                for _ in 0..100 {
                    gpu.display_transfer(&mut memory, 0, OUTPUT, size, size, std::hint::black_box(flags));
                }
                println!("transfer 0x{flags:X}: {:.1} us", start.elapsed().as_secs_f64() * 1e6 / 100.0);
            }
        }
    }

    #[derive(Clone)]
    struct FlatMemory(Vec<u8>);

    impl GpuMemory for FlatMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            let start = addr as usize;
            out.copy_from_slice(&self.0[start..start + out.len()]);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            let start = addr as usize;
            self.0[start..start + data.len()].copy_from_slice(data);
        }
    }

    #[test]
    fn a_texture_copy_keeps_each_sides_lines() {
        let before: Vec<u8> = (0..1024).map(|i| if i < 192 { i as u8 } else { 0xEE }).collect();
        let mut memory = FlatMemory(before.clone());
        Gpu::new().texture_copy(&mut memory, 0, 256, 96, 1 << 16 | 1, 1 << 16 | 3);
        let mut expected = before;
        for (run, from) in (0..6).map(|run| (run, run * 32)) {
            let to = 256 + run * 16 + run / 3 * 16;
            expected.copy_within(from..from + 16, to);
        }
        assert_eq!(memory.0, expected);
    }

    #[test]
    fn a_texture_copy_into_one_long_line_stays_in_it() {
        let before: Vec<u8> = (0..0x44_0000).map(|i| (i % 251) as u8).collect();
        let mut memory = FlatMemory(before.clone());
        Gpu::new().texture_copy(&mut memory, 0, 0x2_0000, 0x2_0000, 0x100, 0x2000);
        let mut expected = before;
        expected.copy_within(0..0x2_0000, 0x2_0000);
        assert!(memory.0 == expected);
    }

    fn float24(value: f32) -> u32 {
        if value == 0.0 {
            return 0;
        }
        let bits = value.to_bits();
        let sign = bits >> 31;
        let exponent = ((bits >> 23) & 0xFF) + 63 - 127;
        (sign << 23) | (exponent << 16) | ((bits >> 7) & 0xFFFF)
    }

    fn pack(v: [f32; 4]) -> [u32; 3] {
        let [x, y, z, w] = v.map(float24);
        [(w << 8) | (z >> 16), ((z & 0xFFFF) << 16) | (y >> 8), ((y & 0xFF) << 24) | x]
    }

    const COLOR_BUFFER: u32 = 0x1000;

    fn gpu_for_immediate_draws(memory: &mut FlatMemory, renderer: &mut dyn Renderer) -> Gpu {
        let mut gpu = Gpu::new();
        let mov = 0x13 << 26;
        gpu.vertex_shader.program[..3]
            .copy_from_slice(&[mov, mov | (1 << 21) | (1 << 12), 0x22 << 26]);
        gpu.vertex_shader.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);

        let mut write = |register: usize, value: u32| {
            gpu.write_internal(memory, renderer, register, value, 0xF)
        };
        write(REG_SHADER_OUTPUT_TOTAL, 2);
        write(REG_SHADER_OUTPUT_MAP, 0x0302_0100);
        write(REG_SHADER_OUTPUT_MAP + 1, 0x0B0A_0908);
        write(REG_VS_INPUT_REGISTER_MAP_LOW, 0x10);
        write(REG_VS_ATTRIBUTE_COUNT, 1);
        write(REG_VIEWPORT_WIDTH, float24(4.0));
        write(REG_VIEWPORT_HEIGHT, float24(4.0));
        write(REG_COLOR_BUFFER_ADDRESS, COLOR_BUFFER >> 3);
        write(REG_FRAMEBUFFER_DIMENSIONS, 8 | (7 << 12) | 1 << 24);
        write(REG_COLOR_BUFFER_WRITE, 0xF);
        write(REG_DEPTH_COLOR_MASK, 0xF << 8);
        write(REG_LOGIC_OP, 3);
        gpu
    }

    fn send_vertex(gpu: &mut Gpu, memory: &mut FlatMemory, renderer: &mut SoftwareRenderer, attributes: &[[f32; 4]]) {
        for attribute in attributes {
            for (i, word) in pack(*attribute).into_iter().enumerate() {
                gpu.write_internal(memory, renderer, REG_FIXED_ATTRIBUTE_DATA + i, word, 0xF);
            }
        }
    }

    #[test]
    fn halving_tiles_matches_halving_pixels() {
        let (input_width, input_height, output_width) = (64u32, 32u32, 48u32);
        let mut seed = 7u32;
        let input: Vec<u8> = (0..input_width * input_height * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 16) as u8
            })
            .collect();
        let size = (32, 16);
        let mut output = vec![0xAB; (output_width * 16 * 4) as usize];
        let mut expected = output.clone();
        for y in 0..size.1 {
            for x in 0..size.0 {
                let at = morton(x, y, output_width, 4);
                for channel in 0..4 {
                    let sum: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                        .iter()
                        .map(|&(dx, dy)| input[morton(x * 2 + dx, y * 2 + dy, input_width, 4) + channel] as u32)
                        .sum();
                    expected[at + channel] = ((sum + 2) / 4) as u8;
                }
            }
        }
        halve_tiles(&input, input_width, &mut output, output_width, size);
        assert_eq!(output, expected);
    }

    #[test]
    fn immediate_mode_vertices_are_drawn() {
        let mut memory = FlatMemory(vec![0; 0x2000]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut renderer);

        gpu.write_internal(&mut memory, &mut renderer, REG_FIXED_ATTRIBUTE_INDEX, 0xF, 0xF);
        let red = [1.0, 0.0, 0.0, 1.0];
        for position in [[-1.0, -1.0, 0.0, 1.0], [3.0, -1.0, 0.0, 1.0], [-1.0, 3.0, 0.0, 1.0]] {
            send_vertex(&mut gpu, &mut memory, &mut renderer, &[position, red]);
        }
        assert_eq!(gpu.draw_calls, 0, "nothing is drawn until the state moves on");

        gpu.write_internal(&mut memory, &mut renderer, 0x245, 1, 0xF);
        assert_eq!(gpu.draw_calls, 1);
        assert_eq!(gpu.vertices_drawn, 3);
        for pixel in memory.0[COLOR_BUFFER as usize..][..8 * 8 * 4].chunks(4) {
            assert_eq!(ColorFormat::Rgba8.decode(pixel), [255, 0, 0, 255]);
        }
    }

    #[test]
    fn fixed_attributes_below_fifteen_are_defaults_not_vertices() {
        let mut memory = FlatMemory(vec![0; 0x2000]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut renderer);

        gpu.write_internal(&mut memory, &mut renderer, REG_FIXED_ATTRIBUTE_INDEX, 2, 0xF);
        send_vertex(&mut gpu, &mut memory, &mut renderer, &[[0.5, 0.25, 0.0, 1.0]]);
        assert_eq!(gpu.fixed_attributes[2], [0.5, 0.25, 0.0, 1.0]);
        assert_eq!(gpu.internal[REG_FIXED_ATTRIBUTE_INDEX] & 0xF, 3);
        gpu.write_internal(&mut memory, &mut renderer, 0x245, 1, 0xF);
        assert_eq!(gpu.draw_calls, 0);
    }

    #[test]
    fn a_geometry_shader_expands_a_point() {
        let mut memory = FlatMemory(vec![0; 0x2000]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut renderer);

        let mov = |dest: u32, source: u32| (0x13 << 26) | (dest << 21) | (source << 12);
        let setemit = |slot: u32, primitive: bool| (0x2B << 26) | (slot << 24) | ((primitive as u32) << 23);
        let emit = 0x2A << 26;
        let program = [
            setemit(0, false),
            mov(0, 0x20),
            mov(1, 1),
            emit,
            setemit(1, false),
            mov(0, 0x21),
            emit,
            setemit(2, true),
            mov(0, 0x22),
            emit,
            0x22 << 26,
        ];
        gpu.geometry_shader.program[..program.len()].copy_from_slice(&program);
        gpu.geometry_shader.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        gpu.geometry_shader.float_uniforms[0] = [-1.0, -1.0, 0.0, 1.0];
        gpu.geometry_shader.float_uniforms[1] = [3.0, -1.0, 0.0, 1.0];
        gpu.geometry_shader.float_uniforms[2] = [-1.0, 3.0, 0.0, 1.0];

        let mut write = |register: usize, value: u32| {
            gpu.write_internal(&mut memory, &mut renderer, register, value, 0xF)
        };
        write(REG_GEOSTAGE_CONFIG, 2);
        write(REG_VS_COM_MODE, 1);
        write(REG_VS_OUTPUT_TOTAL, 1);
        write(REG_GS_BLOCK + SHADER_INPUT_CONFIG, 1);
        write(REG_GS_BLOCK + SHADER_INPUT_MAP_LOW, 0x10);
        write(REG_PRIMITIVE_CONFIG, 3 << 8);
        write(REG_FIXED_ATTRIBUTE_INDEX, 0xF);

        let green = [0.0, 1.0, 0.0, 1.0];
        send_vertex(&mut gpu, &mut memory, &mut renderer, &[[0.0, 0.0, 0.0, 1.0], green]);
        gpu.write_internal(&mut memory, &mut renderer, 0x245, 1, 0xF);

        for pixel in memory.0[COLOR_BUFFER as usize..][..8 * 8 * 4].chunks(4) {
            assert_eq!(ColorFormat::Rgba8.decode(pixel), [0, 255, 0, 255]);
        }
    }

    #[test]
    fn the_geometry_unit_mirrors_the_vertex_program_by_default() {
        let mut memory = FlatMemory(vec![0; 0x100]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = Gpu::new();
        let mut write = |register: usize, value: u32| {
            gpu.write_internal(&mut memory, &mut renderer, register, value, 0xF)
        };
        write(REG_VS_BLOCK + SHADER_PROGRAM_INDEX, 0);
        write(REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0x1234_5678);
        write(REG_VS_COM_MODE, 1);
        write(REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0x9ABC_DEF0);
        assert_eq!(gpu.vertex_shader.program[..2], [0x1234_5678, 0x9ABC_DEF0]);
        assert_eq!(gpu.geometry_shader.program[..2], [0x1234_5678, 0]);
    }

    fn command(register: usize, value: u32) -> [u32; 2] {
        [value, register as u32 | (0xF << 16)]
    }

    #[test]
    fn command_buffers_jump_into_each_other() {
        const MAIN: u32 = 0x100;
        const RETURN: u32 = 0x140;
        const SUB: u32 = 0x200;
        let mut memory = FlatMemory(vec![0; 0x400]);
        let mut write_words = |address: u32, words: &[u32]| {
            for (i, word) in words.iter().enumerate() {
                let at = address as usize + i * 4;
                memory.0[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        };
        let main: Vec<u32> = [
            command(REG_CMDBUF_ADDR0, SUB >> 3),
            command(REG_CMDBUF_SIZE0, 32 >> 3),
            command(REG_CMDBUF_ADDR0 + 1, RETURN >> 3),
            command(REG_CMDBUF_SIZE0 + 1, 8 >> 3),
            command(REG_CMDBUF_JUMP0, 1),
            command(0x0101, 0xDEAD),
        ]
        .concat();
        write_words(MAIN, &main);
        write_words(RETURN, &command(0x0102, 0x2222));
        let sub: Vec<u32> = [
            command(0x0100, 0x1111),
            command(REG_CMDBUF_JUMP1, 1),
            [0, 0],
            [0, 0],
        ]
        .concat();
        write_words(SUB, &sub);

        let mut gpu = Gpu::new();
        let mut renderer = SoftwareRenderer::default();
        gpu.process_command_list(&mut memory, &mut renderer, MAIN, main.len() as u32 * 4);
        assert_eq!(gpu.internal[0x0100], 0x1111, "the sub-buffer ran");
        assert_eq!(gpu.internal[0x0102], 0x2222, "the jump back ran");
        assert_eq!(gpu.internal[0x0101], 0, "a jump does not return");
    }

    struct WholeMemory(Vec<u8>);

    impl GpuMemory for WholeMemory {
        fn read(&mut self, _addr: u32, _out: &mut [u8]) {
            unreachable!("read in one piece")
        }

        fn write(&mut self, _addr: u32, _data: &[u8]) {
            unreachable!("written in one piece")
        }

        fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            self.0.get_mut(addr as usize..addr as usize + len)
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.0.get(addr as usize..addr as usize + len)
        }
    }

    #[test]
    fn fills_repeat_their_pattern() {
        for (width, pattern) in [(2, &[0x11u8, 0x22][..]), (3, &[0x11, 0x22, 0x33]), (4, &[0x11, 0x22, 0x33, 0x44])] {
            let mut expected = vec![0xEE; 0x200];
            for (byte, &value) in expected[0x100..0x100 + 101].iter_mut().zip(pattern.iter().cycle()) {
                *byte = value;
            }
            let mut flat = FlatMemory(vec![0xEE; 0x200]);
            Gpu::new().memory_fill(&mut flat, 0x100, 0x100 + 101, 0x4433_2211, width);
            assert_eq!(flat.0, expected, "{width} bytes through a copy");
            let mut whole = WholeMemory(vec![0xEE; 0x200]);
            Gpu::new().memory_fill(&mut whole, 0x100, 0x100 + 101, 0x4433_2211, width);
            assert_eq!(whole.0, expected, "{width} bytes in place");
        }
    }

    #[test]
    fn a_burst_of_uniforms_lands_like_single_writes() {
        let data = REG_VS_BLOCK + SHADER_UNIFORM_DATA;
        let header = |extra: u32, consecutive: bool| data as u32 | (0xF << 16) | (extra << 20) | ((consecutive as u32) << 31);
        let [a, b] = [pack([1.0, 2.0, 3.0, 4.0]), pack([5.0, 6.0, 7.0, 8.0])];
        let wide = [12.0f32, 11.0, 10.0, 9.0].map(f32::to_bits);
        let list: Vec<u32> = [
            &command(REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 5)[..],
            &[a[0], header(5, false), a[1], a[2], b[0], b[1], b[2], 0],
            &command(REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0x8000_0009),
            &[wide[0], header(3, true), wide[1], wide[2], wide[3], 0],
        ]
        .concat();
        let mut memory = FlatMemory(vec![0; 0x200]);
        for (i, word) in list.iter().enumerate() {
            memory.0[0x100 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        let mut gpu = Gpu::new();
        let mut renderer = SoftwareRenderer::default();
        gpu.process_command_list(&mut memory, &mut renderer, 0x100, list.len() as u32 * 4);
        assert_eq!(gpu.vertex_shader.float_uniforms[5..7], [[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]]);
        assert_eq!(gpu.vertex_shader.float_uniforms[9], [9.0, 10.0, 11.0, 12.0]);
        assert_eq!(gpu.internal[data..data + 4], wide);
    }

    #[derive(Default)]
    struct Recorder(Vec<Call>);

    #[derive(Debug, PartialEq)]
    enum Call {
        Draw(bool, Vec<u32>),
        Code(u32),
        Descriptor(u32),
    }

    impl Renderer for Recorder {
        fn name(&self) -> &'static str {
            "recorder"
        }

        fn draw(&mut self, call: DrawCall<'_>) {
            self.0.push(Call::Draw(call.indexed, call.registers.to_vec()));
        }

        fn upload_shader_code(&mut self, word: u32) {
            self.0.push(Call::Code(word));
        }

        fn upload_shader_operand_descriptor(&mut self, word: u32) {
            self.0.push(Call::Descriptor(word));
        }
    }

    #[test]
    fn draw_commands_say_whether_they_are_indexed() {
        let list = [command(REG_DRAW_ARRAYS, 1), command(REG_DRAW_ELEMENTS, 1)].concat();
        let mut memory = FlatMemory(vec![0; 0x200]);
        for (i, word) in list.iter().enumerate() {
            memory.0[0x100 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        let mut gpu = Gpu::new();
        let mut renderer = Recorder::default();
        gpu.process_command_list(&mut memory, &mut renderer, 0x100, list.len() as u32 * 4);
        let indexed: Vec<bool> = renderer
            .0
            .iter()
            .filter_map(|call| match call {
                Call::Draw(indexed, _) => Some(*indexed),
                _ => None,
            })
            .collect();
        assert_eq!(indexed, [false, true]);
    }

    fn run_word_by_word(gpu: &mut Gpu, memory: &mut FlatMemory, renderer: &mut dyn Renderer, paddr: u32, size: u32) {
        gpu.resources.textures.begin_list();
        let mut words = Vec::new();
        read_command_buffer(memory, paddr, size, &mut words);
        let mut jumps = 0u32;
        gpu.pending_jump = None;
        let mut index = 0usize;
        while index + 1 < words.len() {
            let data = words[index];
            let header = words[index + 1];
            index += 2;
            let register = (header & 0xFFFF) as usize;
            let mask = (header >> 16) & 0xF;
            let extra = ((header >> 20) & 0xFF) as usize;
            let consecutive = header & 0x8000_0000 != 0;
            if register >= gpu.internal.len() {
                break;
            }
            gpu.write_internal(memory, renderer, register, data, mask);
            for i in 0..extra {
                if index >= words.len() {
                    break;
                }
                let value = words[index];
                index += 1;
                let target = if consecutive { register + i + 1 } else { register };
                gpu.write_internal(memory, renderer, target, value, mask);
            }
            if !extra.is_multiple_of(2) {
                index += 1;
            }
            index = index.min(words.len());
            if let Some((address, size)) = gpu.pending_jump.take() {
                jumps += 1;
                if jumps > 0x10000 {
                    break;
                }
                read_command_buffer(memory, address, size, &mut words);
                index = 0;
            }
        }
        gpu.flush_immediate(memory);
        gpu.command_lists += 1;
    }

    fn state(gpu: &Gpu, memory: &FlatMemory) -> Vec<(String, Vec<u64>)> {
        fn floats<'a>(values: impl IntoIterator<Item = &'a f32>) -> Vec<u64> {
            values.into_iter().map(|value| value.to_bits() as u64).collect()
        }
        fn words<'a>(values: impl IntoIterator<Item = &'a u32>) -> Vec<u64> {
            values.into_iter().map(|&value| value as u64).collect()
        }
        let tables = &gpu.resources;
        let (colors, steps) = tables.proctex_tables.colors();
        let mut parts = vec![
            ("registers".to_string(), words(gpu.internal.iter())),
            ("fixed attributes".into(), floats(gpu.fixed_attributes.as_flattened())),
            (
                "fixed attribute words".into(),
                [words(&gpu.fixed_attribute_staging), vec![gpu.fixed_attribute_words as u64]].concat(),
            ),
            (
                "immediate attributes".into(),
                [floats(gpu.immediate.attributes.as_flattened()), vec![gpu.immediate.next_attribute as u64]].concat(),
            ),
            ("immediate vertices".into(), floats(gpu.immediate.vertices.iter().flat_map(|vertex| vertex.as_flattened()))),
            ("pending jump".into(), gpu.pending_jump.map_or(vec![], |(address, size)| vec![address as u64, size as u64])),
            ("counts".into(), vec![gpu.command_lists, gpu.draw_calls, gpu.vertices_drawn]),
            (
                "light tables".into(),
                [floats(tables.light_tables.entries().as_flattened().as_flattened()), vec![tables.light_tables.generation()]].concat(),
            ),
            (
                "procedural texture tables".into(),
                [
                    floats(tables.proctex_tables.maps().as_flattened().as_flattened()),
                    floats(colors.as_flattened()),
                    floats(steps.as_flattened()),
                    vec![tables.proctex_tables.generation()],
                ]
                .concat(),
            ),
            ("fog table".into(), [floats(tables.fog_table.entries().as_flattened()), vec![tables.fog_table.generation()]].concat()),
            ("memory".into(), memory.0.iter().map(|&byte| byte as u64).collect()),
        ];
        for (name, unit) in [("vertex", &gpu.vertex_shader), ("geometry", &gpu.geometry_shader)] {
            let (index, component, wide, staging, decoded, decoded_before) = unit.cursors();
            parts.extend([
                (format!("{name} program"), words(unit.program.iter())),
                (format!("{name} descriptors"), words(unit.descriptors.iter())),
                (format!("{name} float uniforms"), floats(unit.float_uniforms.as_flattened())),
                (
                    format!("{name} other uniforms"),
                    [words(&unit.int_uniforms.map(u32::from_le_bytes)), vec![unit.bool_uniforms as u64, unit.entry_point as u64]].concat(),
                ),
                (
                    format!("{name} cursors"),
                    vec![
                        unit.program_write_offset as u64,
                        unit.descriptor_write_offset as u64,
                        index as u64,
                        component as u64,
                        wide as u64,
                    ],
                ),
                (format!("{name} staged words"), words(&staging)),
                (format!("{name} programs decoded"), [decoded.into_iter().collect(), decoded_before].concat()),
            ]);
        }
        parts
    }

    const LIST: u32 = 0x2000;

    fn run_both(setup: &dyn Fn(&mut FlatMemory, &mut dyn Renderer) -> Gpu, memory: &FlatMemory, list: &[u32], context: &str) -> Gpu {
        let mut ends = Vec::new();
        let mut gpus = Vec::new();
        for word_by_word in [false, true] {
            let mut memory = memory.clone();
            let mut renderer = Recorder::default();
            let mut gpu = setup(&mut memory, &mut renderer);
            for (i, word) in list.iter().enumerate() {
                memory.0[LIST as usize + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
            }
            let size = list.len() as u32 * 4;
            if word_by_word {
                run_word_by_word(&mut gpu, &mut memory, &mut renderer, LIST, size);
            } else {
                gpu.process_command_list(&mut memory, &mut renderer, LIST, size);
            }
            ends.push((state(&gpu, &memory), renderer.0));
            gpus.push(gpu);
        }
        let [(state, calls), (expected, expected_calls)] = &ends[..] else {
            unreachable!()
        };
        for ((name, ours), (_, theirs)) in state.iter().zip(expected) {
            if ours != theirs {
                let at = ours.iter().zip(theirs).position(|(a, b)| a != b).unwrap_or(ours.len().min(theirs.len()));
                panic!("{context}: {name} differ at {at:#X}, {:X?} where a word at a time gives {:X?}", ours.get(at), theirs.get(at));
            }
        }
        assert_eq!(calls, expected_calls, "{context}: the renderer's calls");
        gpus.swap_remove(0)
    }

    fn push_command(list: &mut Vec<u32>, register: usize, mask: u32, consecutive: bool, words: &[u32]) {
        let (first, rest) = words.split_first().expect("a command has a word");
        let header = register as u32 | (mask << 16) | ((rest.len() as u32) << 20) | ((consecutive as u32) << 31);
        list.extend([*first, header]);
        list.extend(rest);
        if rest.len() % 2 == 1 {
            list.push(0xA5A5_0000 | rest.len() as u32);
        }
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn below(&mut self, n: usize) -> usize {
            self.next() as usize % n
        }

        fn chance(&mut self, percent: usize) -> bool {
            self.below(100) < percent
        }

        fn words(&mut self, count: usize) -> Vec<u32> {
            (0..count).map(|_| self.next()).collect()
        }
    }

    const TARGET: u32 = 0x800;

    fn tame(register: usize, value: u32) -> u32 {
        match register {
            REG_VERTEX_COUNT => 0,
            REG_CMDBUF_SIZE0 | 0x239 => value & 1,
            REG_CMDBUF_ADDR0 | 0x23B => TARGET >> 3,
            REG_FIXED_ATTRIBUTE_INDEX => (value & !0xF) | ((value & 0xF) % 15),
            _ => value,
        }
    }

    fn busy_gpu(seed: u64, memory: &mut FlatMemory) -> Gpu {
        let mut random = Random(seed);
        memory.0[TARGET as usize..][..8].copy_from_slice(&[0x5555_5555u32, 0x000F_0010].map(u32::to_le_bytes).concat());
        let mut gpu = Gpu::new();
        for register in 0..INTERNAL_REGISTER_WORDS {
            gpu.internal[register] = tame(register, random.next());
        }
        for unit in [&mut gpu.vertex_shader, &mut gpu.geometry_shader] {
            for word in unit.program.iter_mut().chain(unit.descriptors.iter_mut()) {
                *word = random.next();
            }
            unit.program_write_offset = random.below(shader::PROGRAM_SIZE + 4);
            unit.descriptor_write_offset = random.below(shader::DESCRIPTOR_SIZE + 4);
            unit.set_float_uniform_index(random.next());
            for _ in 0..random.below(4) {
                unit.upload_float_uniform(random.next());
            }
        }
        gpu
    }

    struct Counted(FlatMemory, u64);

    impl GpuMemory for Counted {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            self.0.read(addr, out);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.1 += 1;
            self.0.write(addr, data);
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.0.0.get(addr as usize..addr as usize + len)
        }

        fn writes(&self) -> Option<u64> {
            Some(self.1)
        }
    }

    fn walk(gpu: &mut Gpu, memory: &mut Counted, paddr: u32, words: usize, ahead: bool) {
        let size = words as u32 * 4;
        if ahead {
            gpu.scout(memory, paddr, size);
        }
        gpu.run_command_list(memory, &mut SoftwareRenderer::default(), paddr, size);
        gpu.ahead.clear();
    }

    fn scouted_state(gpu: &Gpu, memory: &FlatMemory) -> Vec<(String, Vec<u64>)> {
        let not_scouted = |name: &str| name.contains("table") || name.ends_with("programs decoded") || ["counts", "memory"].contains(&name);
        state(gpu, memory).into_iter().filter(|(name, _)| !not_scouted(name)).collect()
    }

    fn scout_and_compare(gpu: &mut Gpu, memory: FlatMemory, list: &[u32], context: &str) {
        let mut memory = Counted(memory, 0);
        memory.write(LIST, &list.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>());
        walk(gpu, &mut memory, LIST, list.len(), true);
        let scout = gpu.scout.as_ref().expect("a scout went ahead");
        for ((name, scouted), (_, walked)) in scouted_state(scout, &memory.0).iter().zip(&scouted_state(gpu, &memory.0)) {
            assert!(scouted == walked, "{context}: {name} differ after the scout");
        }
    }

    #[test]
    fn a_scout_ends_where_the_list_does() {
        let mut random = Random(5);
        for case in 0..4000 {
            let list = random_list(&mut random);
            let cut = if random.chance(50) { list.len() } else { random.below(list.len() + 1) };
            let mut memory = FlatMemory(vec![0; 0x10000]);
            let mut gpu = gpu_for_immediate_draws(&mut memory, &mut SoftwareRenderer::default());
            scout_and_compare(&mut gpu, memory, &list[..cut], &format!("list {case} cut to {cut} words"));
        }
        for register in 0..INTERNAL_REGISTER_WORDS {
            for (mask, extra, consecutive) in [(0xF, 0, false), (0x9, 0, false), (0xF, 3, false), (0x6, 2, false), (0xF, 9, true), (0xA, 5, true)] {
                let words: Vec<u32> =
                    (0..=extra).map(|i| tame(if consecutive { register + i } else { register }, random.next())).collect();
                let mut list = Vec::new();
                push_command(&mut list, register, mask, consecutive, &words);
                let mut memory = FlatMemory(vec![0; 0x3000]);
                let mut gpu = busy_gpu(random.next() as u64, &mut memory);
                scout_and_compare(&mut gpu, memory, &list, &format!("register {register:#05X}, mask {mask:X}, {extra} more"));
            }
        }
    }

    const LIT_VERTICES: u32 = 0x4000;

    fn lit_draws(tables: &[[u32; 256]]) -> Vec<u32> {
        let mut list = Vec::new();
        let mut set = |register: usize, value: u32| list.extend(command(register, value));
        set(0x0C0, 0x0002_0002);
        [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8].map(|stage| set(stage, 0x000F_000F));
        set(lighting::REG_ENABLE, 1);
        set(0x140, 255 << 20 | 255 << 10 | 255);
        set(0x145, 0x3C00);
        set(0x149, 1);
        set(0x1C4, !(1 << 16));
        set(0x1D1, 3);
        set(REG_ATTRIBUTE_BASE, LIT_VERTICES >> 3);
        set(REG_ATTRIBUTE_FORMAT_LOW, 0xF);
        set(REG_ATTRIBUTE_FORMAT_HIGH, 1 << 28 | 1 << 17);
        set(REG_ATTRIBUTE_LOADER, 0);
        set(REG_ATTRIBUTE_LOADER + 1, 0);
        set(REG_ATTRIBUTE_LOADER + 2, 1 << 28 | 16 << 16);
        set(REG_VERTEX_COUNT, 66);
        for (draw, table) in tables.iter().enumerate() {
            push_command(&mut list, lighting::REG_TABLE_INDEX, 0xF, false, &[0]);
            table.chunks(128).for_each(|part| push_command(&mut list, lighting::REG_TABLE_DATA, 0xF, false, part));
            list.extend(command(REG_VERTEX_OFFSET, draw as u32 * 66));
            list.extend(command(REG_DRAW_ARRAYS, 1));
        }
        list
    }

    fn lit_picture(tables: &[[u32; 256]], scouted: bool, hardware: bool) -> Option<Vec<u8>> {
        let mut memory = FlatMemory(vec![0; 0x10000]);
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut SoftwareRenderer::default());
        if hardware {
            #[cfg(feature = "vulkan")]
            gpu.enable_hardware_renderer(1, None, None).ok()?;
            #[cfg(not(feature = "vulkan"))]
            return None;
        }
        for draw in 0..tables.len() {
            let left = draw as f32 * 2.0 / tables.len() as f32 - 1.0;
            let corners = [[left, -3.0], [left, 3.0], [left + 6.0, 0.0]];
            let vertices: Vec<u8> = corners.iter().cycle().take(66).flat_map(|&[x, y]| [x, y, -0.5, 1.0]).flat_map(f32::to_le_bytes).collect();
            memory.write(LIT_VERTICES + draw as u32 * 66 * 16, &vertices);
        }
        let list = lit_draws(tables);
        memory.write(LIST, &list.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>());
        if scouted {
            let mut counted = Counted(memory, 0);
            walk(&mut gpu, &mut counted, LIST, list.len(), true);
            memory = counted.0;
        } else {
            gpu.process_command_list(&mut memory, &mut SoftwareRenderer::default(), LIST, list.len() as u32 * 4);
        }
        gpu.write_back_all(&mut memory);
        Some(memory.0[COLOR_BUFFER as usize..][..8 * 8 * 4].to_vec())
    }

    #[test]
    fn tables_written_between_draws_light_the_same_after_a_scout() {
        let tables = [[0x400; 256], [0xFFF; 256], [0x400; 256], [0x800; 256]];
        for hardware in [false, true] {
            let Some(expected) = lit_picture(&tables, false, hardware) else { continue };
            let shades: std::collections::BTreeSet<_> = expected.as_chunks::<4>().0.iter().collect();
            assert!(shades.len() >= 3, "each table shows, on the GPU: {hardware}, {shades:?}");
            assert!(lit_picture(&tables, true, hardware).unwrap() == expected, "the picture after a scout, on the GPU: {hardware}");
        }
    }

    #[test]
    #[ignore]
    fn command_walk_speed() {
        const DRAWS: usize = 150;
        let frame = |tables: usize, seed: u64, draws: bool| {
            let mut random = Random(seed);
            let mut list = Vec::new();
            for _ in 0..DRAWS {
                for block in 0..12 {
                    let words = random.words(8);
                    push_command(&mut list, 0x0C0 + block * 8, 0xF, true, &words[..6]);
                }
                let uniforms = random.words(1 + 40 * 4).iter().map(|word| word >> 4).collect::<Vec<_>>();
                push_command(&mut list, REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[0x8000_0000]);
                push_command(&mut list, REG_VS_BLOCK + SHADER_UNIFORM_DATA, 0xF, false, &uniforms[1..]);
                for table in 0..tables {
                    push_command(&mut list, lighting::REG_TABLE_INDEX, 0xF, false, &[(table as u32) << 8]);
                    for _ in 0..2 {
                        push_command(&mut list, lighting::REG_TABLE_DATA, 0xF, false, &random.words(128));
                    }
                }
                if draws {
                    push_command(&mut list, REG_VERTEX_COUNT, 0xF, false, &[64]);
                    push_command(&mut list, REG_DRAW_ARRAYS, 0xF, false, &[1]);
                }
            }
            list
        };
        for (name, ahead, frames) in [
            ("no tables", true, vec![frame(0, 1, false)]),
            ("no tables, with draws", true, vec![frame(0, 1, true)]),
            ("tables as before", true, vec![repeat_first_draw(frame(2, 1, false), DRAWS)]),
            ("tables new every draw", true, vec![frame(2, 1, false), frame(2, 2, false)]),
            ("tables as before, one walk", false, vec![repeat_first_draw(frame(2, 1, false), DRAWS)]),
            ("tables new every draw, one walk", false, vec![frame(2, 1, false), frame(2, 2, false)]),
        ] {
            let mut memories: Vec<_> = frames
                .iter()
                .map(|list| {
                    let mut memory = Counted(FlatMemory(vec![0; 0x100_0000]), 0);
                    memory.write(LIST, &list.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>());
                    memory
                })
                .collect();
            let mut gpu = Gpu::new();
            let mut times: Vec<_> = (0..201)
                .map(|run| {
                    let at = run % frames.len();
                    let start = std::time::Instant::now();
                    walk(&mut gpu, &mut memories[at], LIST, frames[at].len(), ahead);
                    start.elapsed()
                })
                .collect();
            times.sort();
            eprintln!("command_walk_speed, {name}: {:?} a frame, median of 201, {:?} the tenth best", times[100], times[10]);
        }
    }

    fn repeat_first_draw(mut list: Vec<u32>, draws: usize) -> Vec<u32> {
        let stride = list.len() / draws;
        let (first, rest) = list.split_at_mut(stride);
        rest.chunks_mut(stride).for_each(|draw| draw.copy_from_slice(first));
        list
    }

    #[test]
    fn every_register_takes_commands_as_single_writes() {
        let shapes = [
            (0xF, 0, false),
            (0x9, 0, false),
            (0xF, 3, false),
            (0x6, 2, false),
            (0x0, 1, false),
            (0xF, 4, true),
            (0xF, 9, true),
            (0xA, 5, true),
            (0x0, 2, true),
        ];
        let mut random = Random(1);
        for register in 0..INTERNAL_REGISTER_WORDS {
            for (shape, &(mask, extra, consecutive)) in shapes.iter().enumerate() {
                let seed = random.next() as u64;
                let words: Vec<u32> =
                    (0..=extra).map(|i| tame(if consecutive { register + i } else { register }, random.next())).collect();
                let mut list = Vec::new();
                push_command(&mut list, register, mask, consecutive, &words);
                let memory = FlatMemory(vec![0; 0x3000]);
                run_both(&|memory, _| busy_gpu(seed, memory), &memory, &list, &format!("register {register:#05X}, shape {shape}"));
            }
        }
    }

    fn instruction(random: &mut Random) -> u32 {
        match random.below(4) {
            0 => 0x21 << 26,
            1 => 0x22 << 26,
            _ => (0x13 << 26) | ((random.below(4) as u32) << 21) | ((random.below(0x80) as u32) << 12),
        }
    }

    fn block_words(random: &mut Random, offset: usize, count: usize, consecutive: bool) -> Vec<u32> {
        (0..count)
            .map(|i| {
                let offset = if consecutive { offset + i } else { offset };
                if (SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END).contains(&offset) {
                    instruction(random)
                } else {
                    random.next()
                }
            })
            .collect()
    }

    fn random_list(random: &mut Random) -> Vec<u32> {
        let mut list = Vec::new();
        for _ in 0..1 + random.below(24) {
            let mask = if random.chance(80) { 0xF } else { random.below(16) as u32 };
            let block = if random.chance(70) { REG_VS_BLOCK } else { REG_GS_BLOCK };
            let consecutive = random.chance(40);
            match random.below(12) {
                0 => {
                    let (start, end) = [(0x000, 0x03F), (0x200, 0x227), (0x2DE, 0x2FF)][random.below(3)];
                    let register = start + random.below(end - start + 1);
                    let room = if consecutive && end != 0x2FF { end - register } else { 40 };
                    let count = 1 + random.below(room + 1);
                    let words = random.words(count);
                    push_command(&mut list, register, mask, consecutive, &words);
                }
                1 => {
                    let index = random.next() & 0x8000_007F;
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, 0xF, false, &[index]);
                    let offset = SHADER_UNIFORM_DATA + random.below(8);
                    let count = if consecutive { 1 + random.below(SHADER_PROGRAM_DATA_END - offset + 1) } else { 1 + random.below(70) };
                    let words = block_words(random, offset, count, consecutive);
                    push_command(&mut list, block + offset, mask, consecutive, &words);
                }
                2 => {
                    let count = 1 + random.below(14);
                    let words = block_words(random, SHADER_UNIFORM_INDEX, count, true);
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, mask, true, &words);
                }
                3 => {
                    let count = 1 + random.below(4);
                    let words = random.words(count);
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, mask, false, &words);
                }
                4 => {
                    push_command(&mut list, REG_VS_COM_MODE, 0xF, false, &[random.next() & 1]);
                    let start = random.next() & 0xFFF;
                    push_command(&mut list, block + SHADER_PROGRAM_INDEX, 0xF, false, &[start]);
                    let offset = SHADER_PROGRAM_DATA + random.below(8);
                    let count = if consecutive { 1 + random.below(SHADER_PROGRAM_DATA_END - offset + 1) } else { 1 + random.below(90) };
                    let words: Vec<u32> = (0..count).map(|_| instruction(random)).collect();
                    push_command(&mut list, block + offset, mask, consecutive, &words);
                }
                5 => {
                    push_command(&mut list, REG_VS_COM_MODE, 0xF, false, &[random.next() & 1]);
                    let start = random.next() & 0x7F;
                    push_command(&mut list, block + SHADER_DESCRIPTOR_INDEX, 0xF, false, &[start]);
                    let offset = SHADER_DESCRIPTOR_DATA + random.below(8);
                    let count = if consecutive { 1 + random.below(SHADER_BLOCK_SIZE + 3 - offset) } else { 1 + random.below(40) };
                    push_command(&mut list, block + offset, mask, consecutive, &random.words(count));
                }
                6 => {
                    let (index, data) = [
                        (lighting::REG_TABLE_INDEX, lighting::REG_TABLE_DATA),
                        (proctex::REG_TABLE_INDEX, proctex::REG_TABLE_DATA),
                        (fog::REG_TABLE_INDEX, fog::REG_TABLE_DATA),
                    ][random.below(3)];
                    push_command(&mut list, index, 0xF, false, &[random.next() & 0x1FFF]);
                    let offset = random.below(8);
                    let count = if consecutive { 1 + random.below(8 - offset) } else { 1 + random.below(130) };
                    push_command(&mut list, data + offset, mask, consecutive, &random.words(count));
                }
                7 => {
                    if random.chance(50) {
                        let count = 1 + random.below(5);
                        let words = random.words(count);
                        push_command(&mut list, block + SHADER_BOOL_UNIFORMS, mask, true, &words);
                    } else {
                        push_command(&mut list, block + SHADER_ENTRY_POINT, mask, false, &[random.next()]);
                    }
                }
                8 => {
                    let mut words = vec![random.below(15) as u32];
                    for _ in 0..random.below(4) {
                        let value = [0.5, -2.0, 0.25, 1.0].map(|c: f32| c * (1 + random.below(8)) as f32);
                        words.extend(pack(value));
                    }
                    if consecutive && words.len() <= 4 {
                        push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, mask, true, &words);
                    } else {
                        push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, 0xF, false, &words[..1]);
                        if words.len() > 1 {
                            push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, mask, false, &words[1..]);
                        }
                    }
                }
                9 => {
                    let register = if random.chance(50) { REG_DRAW_ARRAYS } else { REG_DRAW_ELEMENTS };
                    push_command(&mut list, register, mask, false, &[random.next()]);
                }
                10 => {
                    let count = 1 + random.below(9);
                    let words = random.words(count);
                    push_command(&mut list, REG_VS_BLOCK - 2, mask, true, &words);
                }
                _ => {
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, 0xF, false, &[random.next() & 0x8000_007F]);
                    for _ in 0..random.below(9) {
                        push_command(&mut list, block + SHADER_UNIFORM_DATA + random.below(8), mask, false, &[random.next()]);
                    }
                }
            }
            if random.chance(30) {
                let mut words = Vec::new();
                for _ in 0..1 + random.below(6) {
                    let position = [random.below(5) as f32 - 2.0, random.below(5) as f32 - 2.0, 0.5, 1.0];
                    let color = [random.below(2) as f32, random.below(2) as f32, 1.0, 1.0];
                    words.extend(pack(position));
                    words.extend(pack(color));
                }
                words.truncate(words.len() - if random.chance(20) { random.below(6) } else { 0 });
                if random.chance(50) {
                    push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, 0xF, false, &[0xF]);
                }
                push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, 0xF, false, &words);
            }
        }
        list
    }

    #[test]
    fn random_lists_run_as_single_writes() {
        let mut random = Random(2);
        for case in 0..400 {
            let list = random_list(&mut random);
            let memory = FlatMemory(vec![0; 0x10000]);
            let setup = |memory: &mut FlatMemory, renderer: &mut dyn Renderer| gpu_for_immediate_draws(memory, renderer);
            run_both(&setup, &memory, &list, &format!("list {case}"));
            let cut = random.below(list.len() + 1);
            run_both(&setup, &memory, &list[..cut], &format!("list {case} cut to {cut} words"));
        }
    }

    #[test]
    fn a_list_cut_anywhere_runs_as_single_writes() {
        let mut list = Vec::new();
        push_command(&mut list, 0x0010, 0xF, true, &[1, 2, 3, 4]);
        push_command(&mut list, 0x0020, 0x3, false, &[5, 6, 7]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, true, &[0x8000_0002, 1, 2, 3, 4, 5]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_UNIFORM_DATA, 0xF, false, &[6, 7, 8, 9, 10, 11, 12]);
        push_command(&mut list, REG_GS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[3, 4]);
        push_command(&mut list, REG_GS_BLOCK + SHADER_UNIFORM_DATA + 2, 0xF, true, &[13, 14, 15, 16]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0xF, false, &[0x21 << 26, 0x22 << 26, 0x21 << 26]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_DESCRIPTOR_DATA + 1, 0xF, true, &[17, 18, 19]);
        push_command(&mut list, lighting::REG_TABLE_DATA, 0xF, false, &[20, 21, 22, 23, 24]);
        push_command(&mut list, proctex::REG_TABLE_DATA + 3, 0xF, true, &[25, 26, 27]);
        push_command(&mut list, fog::REG_TABLE_DATA, 0xF, false, &[28, 29]);
        push_command(&mut list, 0x02FE, 0xF, true, &[30, 31, 32, 33]);
        for cut in 0..=list.len() {
            let memory = FlatMemory(vec![0; 0x3000]);
            run_both(&|memory, _| busy_gpu(3, memory), &memory, &list[..cut], &format!("cut to {cut} words"));
        }
    }

    #[test]
    fn every_shape_draws_the_vertices_waiting_first() {
        let mov = 0x13 << 26;
        let identity = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        let shapes: [(usize, u32, bool, &[u32]); 17] = [
            (0x0010, 0xF, false, &[1]),
            (0x0010, 0x0, false, &[1]),
            (0x0010, 0x3, false, &[1, 2, 3]),
            (0x0010, 0xF, true, &[1, 2, 3]),
            (lighting::REG_TABLE_DATA - 2, 0xF, true, &[1, 2, 3]),
            (REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[2]),
            (REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[2, 3]),
            (REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, true, &[2, 1, 2, 3]),
            (REG_VS_BLOCK + SHADER_UNIFORM_DATA, 0xF, false, &[1, 2, 3]),
            (REG_GS_BLOCK + SHADER_UNIFORM_DATA + 1, 0xF, true, &[1, 2, 3]),
            (REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0xF, false, &[mov]),
            (REG_GS_BLOCK + SHADER_PROGRAM_DATA, 0xF, false, &[mov, mov]),
            (REG_VS_BLOCK + SHADER_DESCRIPTOR_DATA, 0xF, false, &[identity]),
            (REG_GS_BLOCK + SHADER_DESCRIPTOR_DATA + 2, 0xF, true, &[1, 2]),
            (lighting::REG_TABLE_DATA, 0xF, false, &[1, 2]),
            (proctex::REG_TABLE_DATA + 1, 0xF, true, &[1, 2]),
            (fog::REG_TABLE_DATA, 0xF, false, &[1]),
        ];
        let triangle = |red: f32| {
            let corners = [[-1.0, -1.0, 0.0, 1.0], [3.0, -1.0, 0.0, 1.0], [-1.0, 3.0, 0.0, 1.0]];
            corners.iter().flat_map(|&corner| [pack(corner), pack([red, 0.0, 1.0, 1.0])]).flatten().collect::<Vec<u32>>()
        };
        for (register, mask, consecutive, words) in shapes {
            let mut list = Vec::new();
            push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, 0xF, false, &[0xF]);
            push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, 0xF, false, &triangle(1.0));
            push_command(&mut list, register, mask, consecutive, words);
            push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, 0xF, false, &triangle(0.0));
            let memory = FlatMemory(vec![0; 0x3000]);
            let setup = |memory: &mut FlatMemory, renderer: &mut dyn Renderer| gpu_for_immediate_draws(memory, renderer);
            let context = format!("register {register:#05X}");
            let gpu = run_both(&setup, &memory, &list, &context);
            assert_eq!((gpu.draw_calls, gpu.vertices_drawn), (2, 6), "{context}");
        }
    }

    #[test]
    fn a_run_of_state_ending_in_a_jump_takes_it() {
        const SUB: u32 = 0x2800;
        const RETURN: u32 = 0x2C00;
        let mut sub = Vec::new();
        push_command(&mut sub, REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, true, &[0x8000_0004, 1, 2, 3, 4]);
        push_command(&mut sub, 0x0030, 0xF, true, &[5, 6, 7]);
        push_command(&mut sub, REG_CMDBUF_SIZE0, 0xF, true, &[0, 1, 0, RETURN >> 3, 0, 1]);
        push_command(&mut sub, 0x0031, 0xF, false, &[0xDEAD]);
        let mut back = Vec::new();
        push_command(&mut back, 0x0032, 0xF, true, &[8]);
        let mut list = Vec::new();
        push_command(&mut list, 0x0020, 0xF, true, &[9, 10, 11]);
        let size = (sub.len() as u32 * 4).div_ceil(8);
        push_command(&mut list, REG_CMDBUF_SIZE0, 0xF, true, &[size, 0, SUB >> 3, 0, 1]);
        push_command(&mut list, 0x0033, 0xF, false, &[0xDEAD]);
        let mut memory = FlatMemory(vec![0; 0x3000]);
        for (address, words) in [(SUB, &sub), (RETURN, &back)] {
            for (i, word) in words.iter().enumerate() {
                memory.0[address as usize + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
            }
        }
        run_both(&|_, _| Gpu::new(), &memory, &list, "jumps");
        let mut gpu = Gpu::new();
        let mut renderer = SoftwareRenderer::default();
        for (i, word) in list.iter().enumerate() {
            memory.0[LIST as usize + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        gpu.process_command_list(&mut memory, &mut renderer, LIST, list.len() as u32 * 4);
        assert_eq!(gpu.internal[0x20..0x23], [9, 10, 11]);
        assert_eq!(gpu.internal[0x30..0x34], [5, 6, 8, 0], "both lists ran");
        assert_eq!(gpu.vertex_shader.float_uniforms[4].map(f32::to_bits), [4, 3, 2, 1]);
    }

    #[test]
    fn byte_masks_cover_the_bytes_their_bits_name() {
        for (mask, bits) in BYTE_MASKS.iter().enumerate() {
            for byte in 0..4 {
                assert_eq!(bits >> (byte * 8) & 0xFF, if mask & (1 << byte) != 0 { 0xFF } else { 0 }, "mask {mask:X}");
            }
        }
    }

    fn right_eye_frames(shown: bool, read_back: bool) -> (u64, u64) {
        const LINEAR: [u32; 3] = [0x100_0000, 0x110_0000, 0x120_0000];
        let mut gpu = Gpu::new();
        gpu.skip_unseen_right_eye = true;
        gpu.right_eye_shown = shown;
        gpu.internal[REG_COLOR_BUFFER_ADDRESS] = 0x20_0000;
        gpu.set_framebuffer(0, 0, LINEAR[0], LINEAR[1], 720, 1);
        gpu.set_framebuffer(1, 0, LINEAR[2], 0, 720, 1);
        let target = 0x20_0000 << 3;
        for frame in 0..10 {
            if read_back && frame == 7 {
                gpu.internal[REG_TEXTURE_CONFIG] = 1;
                gpu.internal[0x082] = 8 | (8 << 16);
                gpu.internal[0x085] = LINEAR[1] >> 3;
            }
            for (lines_half, output) in [(200.0f32, LINEAR[0]), (200.0, LINEAR[1]), (160.0, LINEAR[2])] {
                gpu.internal[REG_VIEWPORT_HEIGHT] = float24(lines_half);
                if !gpu.skips_draw() {
                    gpu.draw_calls += 1;
                }
                gpu.right_eye.filled(&(target..target + 0x100));
                gpu.right_eye.transferred(target..target + 0x100, output..output + 0x100);
            }
        }
        (gpu.draw_calls, gpu.right_eye_skipped)
    }

    #[test]
    fn with_a_3d_output_on_the_right_eye_is_never_skipped() {
        assert_eq!(right_eye_frames(true, false), (30, 0));
        assert_eq!(right_eye_frames(false, false), (25, 5));
    }

    #[test]
    fn reading_the_right_eyes_buffer_back_stops_the_skipping() {
        assert_eq!(right_eye_frames(false, true), (28, 2));
    }

    mod scenes {
        use super::*;

        const DRAWN: u32 = 0x1_0000;
        const OWN: u32 = 0x1_4000;
        const COPY: u32 = 0x1_8000;
        const LEFT: [u32; 2] = [0x2_0000, 0x2_4000];
        const RIGHT: [u32; 2] = [0x2_8000, 0x2_C000];
        const BOTTOM: [u32; 2] = [0x3_0000, 0x3_4000];
        const LINE: u32 = 8 * 4;
        const BYTES: u32 = LINE * 400;

        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Skip {
            Off,
            Strict,
            Following,
        }

        type Pictures = Vec<[Vec<u8>; 2]>;

        struct Stage {
            gpu: Gpu,
            memory: FlatMemory,
            frame: u32,
            _shared_queue: Option<std::sync::MutexGuard<'static, ()>>,
        }

        fn shared_queue() -> std::sync::MutexGuard<'static, ()> {
            static IN_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            IN_USE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        #[cfg(feature = "vulkan")]
        fn gpu_device() -> Option<std::sync::Arc<SharedDevice>> {
            static DEVICE: std::sync::OnceLock<Option<std::sync::Arc<SharedDevice>>> = std::sync::OnceLock::new();
            DEVICE.get_or_init(|| SharedDevice::new().ok().map(std::sync::Arc::new)).clone()
        }

        impl Stage {
            fn new(skip: Skip, hardware: bool) -> Option<Stage> {
                let _shared_queue = hardware.then(shared_queue);
                let mut memory = FlatMemory(vec![0; 0x4_0000]);
                let mut gpu = gpu_for_immediate_draws(&mut memory, &mut SoftwareRenderer::default());
                gpu.skip_unseen_right_eye = skip != Skip::Off;
                gpu.follow_right_eye_copies(skip == Skip::Following);
                gpu.right_eye_shown = false;
                if hardware {
                    #[cfg(feature = "vulkan")]
                    gpu.enable_hardware_renderer(1, Some(gpu_device()?), None).ok()?;
                    #[cfg(not(feature = "vulkan"))]
                    return None;
                }
                Some(Stage { gpu, memory, frame: 0, _shared_queue })
            }

            fn list(target: u32, lines: f32, colors: &[[f32; 4]]) -> Vec<u32> {
                let mut list = Vec::new();
                list.extend(command(REG_COLOR_BUFFER_ADDRESS, target >> 3));
                list.extend(command(REG_VIEWPORT_HEIGHT, float24(lines / 2.0)));
                list.extend(command(REG_FRAMEBUFFER_DIMENSIONS, 8 | ((lines as u32 - 1) << 12) | (1 << 24)));
                for (size, color) in (2..).zip(colors) {
                    list.extend(command(REG_FIXED_ATTRIBUTE_INDEX, 0xF));
                    let far = 4.0 / size as f32 - 1.0;
                    for position in [[-1.0, -1.0, 0.0, 1.0], [far, -1.0, 0.0, 1.0], [-1.0, far, 0.0, 1.0]] {
                        for (i, word) in [position, *color].map(pack).as_flattened().iter().enumerate() {
                            list.extend(command(REG_FIXED_ATTRIBUTE_DATA + i % 3, *word));
                        }
                    }
                    list.extend(command(0x245, 1));
                }
                list
            }

            fn write(&mut self, list: &[u32]) {
                for (word, at) in list.iter().zip(self.memory.0.as_chunks_mut::<4>().0) {
                    *at = word.to_le_bytes();
                }
            }

            fn draw(&mut self, target: u32, lines: f32, seed: u32) {
                let shade = |n: u32| ((self.frame * 37 + seed * 91 + n * 53) % 256) as f32 / 255.0;
                let colors: Vec<[f32; 4]> = (0..3).map(|n| [shade(n), shade(n + 5), shade(n + 9), 1.0]).collect();
                let list = Self::list(target, lines, &colors);
                self.write(&list);
                self.gpu.process_command_list(&mut self.memory, &mut SoftwareRenderer::default(), 0, list.len() as u32 * 4);
            }

            fn send(&mut self, from: u32, to: u32, lines: u32) {
                let size = 8 | (lines << 16);
                self.gpu.display_transfer(&mut self.memory, from, to, size, size, 0);
            }

            fn clear(&mut self, target: u32) {
                self.gpu.memory_fill(&mut self.memory, target, target + BYTES, 0xFF20_4060, 4);
            }

            fn top(&mut self, target: u32, seed: u32, to: [u32; 2]) {
                self.clear(target);
                self.draw(target, 400.0, seed);
                self.send(target, to[self.back()], 400);
            }

            fn bottom(&mut self) {
                self.clear(DRAWN);
                self.draw(DRAWN, 320.0, 3);
                self.send(DRAWN, BOTTOM[self.back()], 320);
            }

            fn back(&self) -> usize {
                self.frame as usize % 2
            }

            fn save_at_once(&mut self) {
                self.gpu.write_back_all(&mut self.memory);
            }

            fn save_later(&mut self) {
                let Some(drawn) = self.gpu.write_back_later(&mut self.memory) else { return };
                for (at, bytes) in drawn().unwrap() {
                    self.memory.0[at as usize..at as usize + bytes.len()].copy_from_slice(&bytes);
                }
            }

            fn show(&mut self, stereo: bool) -> [Vec<u8>; 2] {
                self.show_after(stereo, Stage::save_at_once)
            }

            fn show_after(&mut self, stereo: bool, save: fn(&mut Stage)) -> [Vec<u8>; 2] {
                let at = self.back();
                let right = if stereo { RIGHT[at] } else { LEFT[at] };
                self.gpu.set_framebuffer(0, at as u32, LEFT[at], right, LINE, 0);
                self.gpu.set_framebuffer(1, at as u32, BOTTOM[at], 0, LINE, 0);
                save(self);
                self.frame += 1;
                [0, 1].map(|screen| {
                    let shown = self.gpu.framebuffers[screen].address_left() as usize;
                    self.memory.0[shown..shown + BYTES as usize].to_vec()
                })
            }
        }

        fn shared_buffer(stage: &mut Stage) -> bool {
            stage.top(DRAWN, 1, LEFT);
            stage.top(DRAWN, 2, RIGHT);
            stage.bottom();
            true
        }

        fn own_buffer(stage: &mut Stage) -> bool {
            stage.top(DRAWN, 1, LEFT);
            stage.top(OWN, 2, RIGHT);
            stage.bottom();
            true
        }

        fn flat_for_a_while(stage: &mut Stage) -> bool {
            if !(8..14).contains(&stage.frame) {
                return shared_buffer(stage);
            }
            stage.top(DRAWN, 1, LEFT);
            stage.bottom();
            false
        }

        fn bottom_shows_a_copy_of_the_drawn_right_eye(stage: &mut Stage) -> bool {
            stage.top(DRAWN, 1, LEFT);
            stage.top(DRAWN, 2, RIGHT);
            stage.gpu.texture_copy(&mut stage.memory, DRAWN, COPY, BYTES, 0, 0);
            stage.send(COPY, BOTTOM[stage.back()], 400);
            true
        }

        fn bottom_shows_the_right_eyes_buffer(stage: &mut Stage) -> bool {
            stage.top(DRAWN, 1, LEFT);
            stage.top(DRAWN, 2, RIGHT);
            let at = stage.back();
            stage.send(RIGHT[at], BOTTOM[at], 400);
            true
        }

        fn bottom_shows_what_the_cpu_read_from_the_right_eye(stage: &mut Stage) -> bool {
            stage.top(DRAWN, 1, LEFT);
            stage.top(DRAWN, 2, RIGHT);
            let at = stage.back();
            stage.gpu.sync_depth(&mut stage.memory, RIGHT[at], BYTES);
            let read = RIGHT[at] as usize..(RIGHT[at] + BYTES) as usize;
            stage.gpu.sync_memory(&mut stage.memory, BOTTOM[at], BYTES);
            stage.memory.0.copy_within(read, BOTTOM[at] as usize);
            true
        }

        fn right_eye_sent_to_the_left_later(stage: &mut Stage) -> bool {
            stage.top(DRAWN, 1, LEFT);
            stage.top(DRAWN, 2, RIGHT);
            if stage.frame.is_multiple_of(3) {
                stage.send(DRAWN, LEFT[stage.back()], 400);
            }
            stage.bottom();
            true
        }

        fn frozen_background(stage: &mut Stage) -> bool {
            for (seed, to, copy) in [(1, LEFT, COPY), (2, RIGHT, COPY + 0x4000)] {
                stage.clear(DRAWN);
                if stage.frame % 8 >= 4 {
                    stage.gpu.texture_copy(&mut stage.memory, copy, DRAWN, BYTES, 0, 0);
                }
                stage.draw(DRAWN, 400.0, seed);
                stage.gpu.texture_copy(&mut stage.memory, DRAWN, copy, BYTES, 0, 0);
                stage.send(DRAWN, to[stage.back()], 400);
            }
            stage.bottom();
            true
        }

        fn never_cleared(stage: &mut Stage) -> bool {
            for (seed, lines, to) in [(1, 400, LEFT), (2, 400, RIGHT), (3, 320, BOTTOM)] {
                stage.draw(DRAWN, lines as f32, seed);
                stage.send(DRAWN, to[stage.back()], lines);
            }
            true
        }

        type Scene = fn(&mut Stage) -> bool;

        const SCENES: [(&str, &[Skip], Scene); 9] = [
            ("shared buffer", &[Skip::Strict, Skip::Following], shared_buffer),
            ("own buffer", &[Skip::Strict, Skip::Following], own_buffer),
            ("flat for a while", &[Skip::Strict, Skip::Following], flat_for_a_while),
            ("frozen background", &[Skip::Following], frozen_background),
            ("never cleared", &[], never_cleared),
            ("copy of the drawn right eye", &[], bottom_shows_a_copy_of_the_drawn_right_eye),
            ("transfer of the right eye's buffer", &[], bottom_shows_the_right_eyes_buffer),
            ("CPU read of the right eye's buffer", &[], bottom_shows_what_the_cpu_read_from_the_right_eye),
            ("right eye sent to the left later", &[], right_eye_sent_to_the_left_later),
        ];

        fn play(scene: Scene, skip: Skip, hardware: bool) -> Option<(Pictures, u64)> {
            let mut stage = Stage::new(skip, hardware)?;
            let pictures = (0..24)
                .map(|_| {
                    let stereo = scene(&mut stage);
                    stage.show(stereo)
                })
                .collect();
            Some((pictures, stage.gpu.right_eye_skipped))
        }

        fn same_pictures(hardware: bool) {
            for (name, skips, scene) in SCENES {
                let Some((drawn, none)) = play(scene, Skip::Off, hardware) else { return };
                assert_eq!(none, 0);
                assert!(drawn.windows(2).all(|pair| pair[0] != pair[1]), "{name}: every frame looks different");
                for skip in [Skip::Strict, Skip::Following] {
                    let (left_out, skipped) = play(scene, skip, hardware).unwrap();
                    assert_eq!(skipped > 0, skips.contains(&skip), "{name}, {skip:?}: {skipped} draws left out");
                    for (frame, (drawn, left_out)) in drawn.iter().zip(&left_out).enumerate() {
                        assert!(drawn[0] == left_out[0], "{name}, {skip:?}: the top screen of frame {frame}");
                        assert!(drawn[1] == left_out[1], "{name}, {skip:?}: the bottom screen of frame {frame}");
                    }
                }
            }
        }

        #[test]
        fn both_screens_look_the_same_with_the_right_eye_left_out() {
            same_pictures(false);
        }

        #[cfg(feature = "vulkan")]
        #[test]
        fn both_screens_look_the_same_with_the_right_eye_left_out_on_the_gpu() {
            same_pictures(true);
        }

        #[test]
        fn a_reload_does_not_forget_that_the_right_eye_is_read() {
            let mut stage = Stage::new(Skip::Following, false).unwrap();
            let play = |stage: &mut Stage, scene: Scene| {
                for _ in 0..8 {
                    let stereo = scene(stage);
                    stage.show(stereo);
                }
                stage.gpu.right_eye_skipped
            };
            assert!(play(&mut stage, shared_buffer) > 0);
            stage.gpu.sync_depth(&mut stage.memory, RIGHT[0], 4);
            let skipped = stage.gpu.right_eye_skipped;
            stage.gpu.forget_drawing();
            assert_eq!(play(&mut stage, shared_buffer), skipped);
        }

        fn saved_right_pictures_are_the_left_ones(hardware: bool, save: fn(&mut Stage)) {
            let Some(mut stage) = Stage::new(Skip::Following, hardware) else { return };
            for _ in 0..9 {
                let at = stage.back();
                frozen_background(&mut stage);
                let [shown, _] = stage.show_after(true, save);
                let bytes = |start: u32| &stage.memory.0[start as usize..(start + BYTES) as usize];
                let left_out = stage.gpu.right_eye_skipped > 0;
                assert!(bytes(LEFT[at]) == shown);
                assert_eq!(bytes(RIGHT[at]) == bytes(LEFT[at]), left_out);
                assert_eq!(bytes(COPY + 0x4000) == bytes(COPY), left_out);
            }
            assert!(stage.gpu.right_eye_skipped > 0);
        }

        #[test]
        fn a_saved_memory_holds_no_picture_left_undrawn() {
            saved_right_pictures_are_the_left_ones(false, Stage::save_at_once);
            saved_right_pictures_are_the_left_ones(false, Stage::save_later);
        }

        #[cfg(feature = "vulkan")]
        #[test]
        fn a_saved_memory_holds_no_picture_left_undrawn_on_the_gpu() {
            saved_right_pictures_are_the_left_ones(true, Stage::save_at_once);
            saved_right_pictures_are_the_left_ones(true, Stage::save_later);
        }

        #[test]
        fn a_3d_output_turned_on_shows_no_picture_left_undrawn() {
            let mut stage = Stage::new(Skip::Following, false).unwrap();
            while stage.gpu.right_eye_skipped == 0 {
                frozen_background(&mut stage);
                stage.gpu.set_framebuffer(0, stage.back() as u32, LEFT[stage.back()], RIGHT[stage.back()], LINE, 0);
                stage.frame += 1;
            }
            let at = 1 - stage.back();
            let bytes = |stage: &Stage, start: u32| stage.memory.0[start as usize..(start + BYTES) as usize].to_vec();
            assert!(bytes(&stage, RIGHT[at]) != bytes(&stage, LEFT[at]));
            stage.gpu.right_eye_shown = true;
            stage.write(&[]);
            stage.gpu.process_command_list(&mut stage.memory, &mut SoftwareRenderer::default(), 0, 0);
            assert!(bytes(&stage, RIGHT[at]) == bytes(&stage, LEFT[at]));
        }

        #[test]
        fn a_game_that_reads_a_picture_left_undrawn_gets_the_left_one() {
            for write in [false, true] {
                let mut stage = Stage::new(Skip::Following, false).unwrap();
                while stage.gpu.right_eye_skipped == 0 {
                    shared_buffer(&mut stage);
                    stage.gpu.set_framebuffer(0, stage.back() as u32, LEFT[stage.back()], RIGHT[stage.back()], LINE, 0);
                    stage.frame += 1;
                }
                let at = 1 - stage.back();
                if write {
                    stage.gpu.sync_memory(&mut stage.memory, RIGHT[at], 4);
                } else {
                    stage.gpu.sync_depth(&mut stage.memory, RIGHT[at], 4);
                }
                let bytes = |start: u32| &stage.memory.0[start as usize..(start + BYTES) as usize];
                assert!(bytes(RIGHT[at]) == bytes(LEFT[at]));
                assert!(stage.gpu.right_eye_always_drawn);
            }
        }

        #[test]
        fn draws_to_be_left_out_are_not_handed_out() {
            let mut stage = Stage::new(Skip::Following, false).unwrap();
            for _ in 0..8 {
                shared_buffer(&mut stage);
                stage.show(true);
            }
            let mut list = Stage::list(DRAWN, 400.0, &[]);
            list.extend(command(REG_VERTEX_COUNT, 3000));
            list.extend(command(REG_DRAW_ARRAYS, 1));
            list.extend(command(REG_DRAW_ARRAYS, 1));
            let handed = |stage: &mut Stage| {
                stage.write(&list);
                stage.gpu.scout(&mut stage.memory, 0, list.len() as u32 * 4);
                stage.gpu.ahead.drain(..).map(|handed| handed.is_some()).collect::<Vec<_>>()
            };
            assert_eq!(handed(&mut stage), [true, true], "the left eye's");
            stage.top(DRAWN, 1, LEFT);
            assert_eq!(handed(&mut stage), [false, false], "the right eye's");
        }
    }

    #[test]
    fn a_right_eyes_buffers_are_guarded_against_cpu_reads() {
        struct Guarded(FlatMemory, Vec<(u32, u32)>);
        impl GpuMemory for Guarded {
            fn read(&mut self, addr: u32, out: &mut [u8]) {
                self.0.read(addr - 0x100_0000, out);
            }
            fn write(&mut self, addr: u32, data: &[u8]) {
                self.0.write(addr - 0x100_0000, data);
            }
            fn translate(&self, paddr: u32) -> u32 {
                paddr + 0x100_0000
            }
            fn guard(&mut self, addr: u32, len: u32) {
                self.1.push((addr, len));
            }
        }
        let mut memory = Guarded(FlatMemory(vec![0; 0x1000]), Vec::new());
        let mut gpu = Gpu::new();
        gpu.skip_unseen_right_eye = true;
        gpu.set_framebuffer(0, 0, 0x400, 0x800, 1, 0);
        let size = 8 | (8 << 16);
        gpu.display_transfer(&mut memory, 0x100, 0x400, size, size, 0);
        assert!(memory.1.is_empty(), "the left eye's");
        gpu.display_transfer(&mut memory, 0x100, 0x800, size, size, 0);
        assert_eq!(memory.1, [(0x100_0800, 0x100)]);
        gpu.sync_depth(&mut memory, 0x100_0800, 4);
        gpu.display_transfer(&mut memory, 0x100, 0x800, size, size, 0);
        assert_eq!(memory.1.len(), 1, "nothing to watch once it is off");
    }

    #[test]
    fn a_downscaling_transfer_averages_each_block() {
        let mut memory = FlatMemory(vec![0; 0x200]);
        let reds = [[0u8, 100, 200, 0], [100, 0, 0, 200]];
        for (y, row) in reds.iter().enumerate() {
            for (x, red) in row.iter().enumerate() {
                let at = 0x100 + (y * 4 + x) * 4;
                ColorFormat::Rgba8.encode([*red, 0, 0, 255], &mut memory.0[at..at + 4]);
            }
        }
        let mut gpu = Gpu::new();
        let flags = (1 << 1) | (1 << 5) | (2 << 24);
        gpu.display_transfer(&mut memory, 0x100, 0x180, 4 | (2 << 16), 4 | (2 << 16), flags);
        let red_at = |i: usize| ColorFormat::Rgba8.decode(&memory.0[0x180 + i * 4..0x184 + i * 4])[0];
        assert_eq!([red_at(0), red_at(1)], [50, 100]);
    }

    #[test]
    fn a_flipped_cropped_transfer_starts_its_output_later() {
        let mut memory = FlatMemory(vec![0; 0x400]);
        for x in 0..4 {
            ColorFormat::Rgba8.encode([255, 0, 0, 255], &mut memory.0[0x100 + x * 4..0x104 + x * 4]);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut memory.0[0x110 + x * 4..0x114 + x * 4]);
        }
        let mut gpu = Gpu::new();
        let flags = 1 | (1 << 1) | (1 << 2) | (1 << 5) | (1 << 12);
        gpu.display_transfer(&mut memory, 0x100, 0x200, 4 | (2 << 16), 2 | (2 << 16), flags);
        let pixel = |at: usize| ColorFormat::Rgb8.decode(&memory.0[at..at + 3]);
        let start = 0x200 + 2 * 3;
        assert_eq!(pixel(start), [0, 255, 0, 255], "the flipped output begins with the input's last line");
        assert_eq!(pixel(start + 2 * 3), [255, 0, 0, 255]);
        assert_eq!(&memory.0[0x200..start], &[0; 6], "nothing before where it starts");
    }
}
