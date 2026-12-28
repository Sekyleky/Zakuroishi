use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::sync::Arc;
use std::thread::{self, ThreadId};

use glow::HasContext;
use glutin_egl_sys::egl;

use super::host::{Draw, Geometry, Input, Shading, Transfer};
use between::{Between, Step};
use super::{color_words, BoundTexture, DepthMap, DrawnTexture, Lod, Screen, Wrap, COLOR_WORDS, TEXTURE_UNIT_BASES};
use crate::blend::LogicOp;
use crate::format::{morton_offset, ColorFormat};
use crate::texture::Packing;
use crate::lighting::Tables;
use crate::proctex;

use crate::registers::*;
use crate::shader::glsl::{self, SEMANTICS};
use crate::shader::{ShaderUnit, DESCRIPTOR_SIZE, FLOAT_UNIFORMS, INPUT_REGISTERS, PROGRAM_SIZE};
use crate::{GpuMemory, Picture, ScreenRef};

mod between;
mod display;
mod filter;
mod prepare;
mod programs;
mod sources;
#[cfg(feature = "vulkan")]
#[cfg_attr(not(test), allow(dead_code))]
mod vk;
#[cfg(feature = "vulkan")]
use vk::{vk, vulkan};

#[cfg(not(feature = "vulkan"))]
fn vulkan() -> bool {
    false
}

static VULKAN_NOTE: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();

pub fn vulkan_note() -> Option<&'static str> {
    #[cfg(feature = "vulkan")]
    if crate::raster::vulkan::FELL_BACK.load(std::sync::atomic::Ordering::Relaxed) && vulkan() {
        return Some("GPU driver failed to load, using the system driver");
    }
    VULKAN_NOTE.get().copied().flatten()
}

pub const VULKAN_BUILT: bool = cfg!(feature = "vulkan");

pub fn vulkan_usable() -> bool {
    VULKAN_BUILT && VULKAN_NOTE.get().is_none()
}

pub fn adreno() -> bool {
    ADRENO.load(std::sync::atomic::Ordering::Relaxed)
}

type Choose = Box<dyn Fn(&str) -> Option<Option<std::path::PathBuf>> + Send + Sync>;

static CHOOSE: std::sync::OnceLock<Choose> = std::sync::OnceLock::new();

pub fn choose_vulkan(choose: impl Fn(&str) -> Option<Option<std::path::PathBuf>> + Send + Sync + 'static) {
    let _ = CHOOSE.set(Box::new(choose));
}

static SHOWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn shown() -> u64 {
    SHOWN.load(std::sync::atomic::Ordering::Acquire)
}

use display::*;
use prepare::Precache;
use programs::*;
use sources::*;
pub use display::{set_filter, set_filter_failed, filter_failed, set_look, Look, ask_frame_rate, asked_frame_rate, clipboard, laid_out, layout_scale, layout_size, held_by_panel, panel_hz, panel_timing, paste, presents, refresh_rate, screen_holds_the_game, second_window, set_presents, set_second_shows_top, set_second_stretched, set_refresh_rate, set_second_window, set_stacked, set_top_crop, set_typing, set_window, stacked, swaps_for, take_held, typed, wait_until_shown, Typed};
pub use programs::{few_compilers_in_play, compiling, compiling_stand_ins, note_compiler_crash, preparing, skip_preparing, take_compile_work, waited_draws};
pub(crate) use programs::{COMPILING, WAITED};

const VERTEX_SIZE: usize = 24 * 4;
const PROCTEX_WORDS: usize = 8;
const FOG_WORDS: usize = 4;
const UNIFORM_WORDS: usize = 12 * 4 + 4 + 3 * 4 + 4 + 328 + PROCTEX_WORDS + COLOR_WORDS + FOG_WORDS;
const TABLES_SIZE: usize = (24 * 256 + 3 * proctex::MAP_ENTRIES + 4 * proctex::COLOR_ENTRIES + crate::fog::ENTRIES) * 8;
const FRAGMENT_CONSTANTS: usize = 30;
const WRITES_DEPTH: u32 = 4;
const PROJECTED: u32 = 1 << 28;
const CUBE: u32 = 1 << 29;
const SHADOW: u32 = 1 << 30;
const SHADOW_WRITE: u32 = 0x400;
const REG_SHADOW: usize = 0x130;
static SHADOW_WRITES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const STAGE_REGISTERS: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
const REG_UPDATE_BUFFER: usize = 0x0E0;
const REG_BUFFER_COLOR: usize = 0x0FD;
const REG_BLEND_COLOR: usize = 0x103;

const COMPARES: [u32; 8] = [glow::NEVER, glow::ALWAYS, glow::EQUAL, glow::NOTEQUAL, glow::LESS, glow::LEQUAL, glow::GREATER, glow::GEQUAL];
const STENCIL_OPS: [u32; 8] = [glow::KEEP, glow::ZERO, glow::REPLACE, glow::INCR, glow::DECR, glow::INVERT, glow::INCR_WRAP, glow::DECR_WRAP];
const FACTORS: [u32; 15] = [
    glow::ZERO,
    glow::ONE,
    glow::SRC_COLOR,
    glow::ONE_MINUS_SRC_COLOR,
    glow::DST_COLOR,
    glow::ONE_MINUS_DST_COLOR,
    glow::SRC_ALPHA,
    glow::ONE_MINUS_SRC_ALPHA,
    glow::DST_ALPHA,
    glow::ONE_MINUS_DST_ALPHA,
    glow::CONSTANT_COLOR,
    glow::ONE_MINUS_CONSTANT_COLOR,
    glow::CONSTANT_ALPHA,
    glow::ONE_MINUS_CONSTANT_ALPHA,
    glow::SRC_ALPHA_SATURATE,
];
const EQUATIONS: [u32; 5] = [glow::FUNC_ADD, glow::FUNC_SUBTRACT, glow::FUNC_REVERSE_SUBTRACT, glow::MIN, glow::MAX];

const TEXTURE_KEEP_FLUSHES: u64 = 600;

const PROGRAM_KEEP_FLUSHES: u64 = 600;

const SURFACE_KEEP_FLUSHES: u64 = 600;
const RETIRE_EVERY: u64 = 60;

const LONGEST_SURFACE: u32 = 1024;

const KEPT_BYTES: u64 = 24 * 400 * 240 * 4;

const ROOM_KEEP_FLUSHES: u64 = 60;

const SURFACE_TRUSTED_FLUSHES: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Color(ColorFormat),
    Depth(u32),
}

impl Kind {
    fn bytes(self) -> u32 {
        match self {
            Kind::Color(format) => format.bytes_per_pixel() as u32,
            Kind::Depth(bytes) => bytes,
        }
    }
}

struct Surface {
    texture: glow::Texture,
    addr: u32,
    width: u32,
    height: u32,
    kind: Kind,
    tiled: bool,
    shadow: Vec<u8>,
    checked: bool,
    dirty: Option<(u32, u32)>,
    screen_batch: u64,
    picture: Option<(u64, Arc<Vec<u8>>)>,
    upright: Option<(glow::Texture, glow::Framebuffer)>,
    packed: Option<(glow::Texture, glow::Framebuffer)>,
    version: u64,
    stale: bool,
    used: u64,
    matched: (u64, u64),
    tail_gap: u32,
}

static VERSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn words_hash(words: &[u32]) -> u64 {
    let step = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    let (blocks, rest) = words.as_chunks::<8>();
    let mut lanes = [words.len() as u64, 1, 2, 3];
    for block in blocks {
        for (lane, &[low, high]) in lanes.iter_mut().zip(block.as_chunks::<2>().0) {
            *lane = step(*lane, low as u64 | (high as u64) << 32);
        }
    }
    let hash = lanes.into_iter().fold(0, step);
    rest.iter().fold(hash, |hash, &word| step(hash, word as u64))
}

fn word_bytes(words: &[u32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}

fn next_version() -> u64 {
    VERSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn drawn_over(s: &Surface, row: u32, height: u32) -> bool {
    s.dirty.is_some_and(|(start, end)| start < row.saturating_add(height) && row < end)
}

impl Surface {
    fn size(&self) -> u32 {
        self.width * self.height * self.kind.bytes()
    }

    fn overlaps(&self, addr: u32, len: u32) -> bool {
        addr < self.addr + self.size() - self.tail_gap && self.addr < addr + len
    }

    fn row_bytes(&self) -> u32 {
        self.width * self.kind.bytes()
    }

    fn dirty_overlaps(&self, addr: u32, len: u32) -> bool {
        self.dirty.is_some_and(|(start, end)| {
            let (from, to) = (self.addr + start * self.row_bytes(), (self.addr + end * self.row_bytes()).min(self.addr + self.size() - self.tail_gap));
            addr < to && from < addr + len
        })
    }

    fn drew(&mut self, (start, end): (u32, u32)) {
        crate::mark_drawn(self.addr, self.size());
        let rows = ((start / 8 * 8).min(self.height), end.div_ceil(8).saturating_mul(8).min(self.height));
        self.dirty = Some(match self.dirty {
            Some((from, to)) => (from.min(rows.0), to.max(rows.1)),
            None => rows,
        });
        self.picture = None;
        self.version = next_version();
    }
}

fn crop(image: Arc<Vec<u8>>, screen: ScreenRef) -> Arc<Vec<u8>> {
    let (row_pixels, rows) = screen.size;
    let (first, count) = screen.rows;
    if first == 0 && count == rows && screen.columns == row_pixels {
        return image;
    }
    let width = rows as usize;
    let (left, right) = (first as usize, (first + count) as usize);
    let (top, bottom) = ((row_pixels - screen.columns) as usize, row_pixels as usize);
    let mut out = Vec::with_capacity((right - left) * (bottom - top) * 4);
    for y in top..bottom {
        out.extend_from_slice(&image[(y * width + left) * 4..(y * width + right) * 4]);
    }
    Arc::new(out)
}

const TIMED: [&str; 23] = ["display_transfer", "picture", "upload", "clear", "read_depth", "write_back", "texture", "upload_tables", "draw", "draw_gl", "surface_rows", "filled", "depth_pass", "stencil_pass", "depth_read", "gpu_pending", "shading_bytes", "push", "gl_draw", "uniform_words", "gl_wait", "respec_fetched", "respec_resident"];
static TIMES: [std::sync::atomic::AtomicU64; 46] = [const { std::sync::atomic::AtomicU64::new(0) }; 46];

struct Timed(usize, std::time::Instant);

impl Drop for Timed {
    fn drop(&mut self) {
        TIMES[self.0 * 2].fetch_add(self.1.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        TIMES[self.0 * 2 + 1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn same(bytes: &[u8], shadow: &[u8], addr: u32) -> bool {
    static WHOLE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    static SPOTTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if !crate::fast_with(crate::speedup::SPOTS) || bytes.len() != shadow.len() || bytes.len() < 64 * 64 {
        return bytes == shadow;
    }
    let mut whole = WHOLE.lock().unwrap();
    if whole.len() >= 3 || whole.contains(&addr) {
        return bytes == shadow;
    }
    let step = (bytes.len() - 64) / 63;
    let spots = (0..64).all(|spot| bytes[spot * step..spot * step + 64] == shadow[spot * step..spot * step + 64]);
    if spots && SPOTTED.fetch_add(0x9E37_79B9, std::sync::atomic::Ordering::Relaxed) < 1 << 28 && bytes != shadow {
        whole.push(addr);
        log::info!("switch: surface at {addr:08X} compared whole, the title changes it where the spots miss ({} bytes){}", bytes.len(), if whole.len() == 3 { ", all of them from now on" } else { "" });
        return false;
    }
    spots
}

fn draw_filter(signature: impl FnOnce() -> String, count: usize) -> (bool, bool) {
    use std::sync::OnceLock;
    static STATS: OnceLock<bool> = OnceLock::new();
    static THIN: OnceLock<String> = OnceLock::new();
    static COUNTS: std::sync::Mutex<Option<(HashMap<String, (u64, u64)>, u64)>> = std::sync::Mutex::new(None);
    let drops = drops();
    let drop = &drops.prefixes;
    let stats = *STATS.get_or_init(|| std::env::var_os("ZAKURO_DRAW_STATS").is_some());
    let thin = THIN.get_or_init(|| std::env::var("ZAKURO_THIN_DRAWS").unwrap_or_default());
    if drop.is_empty() && !stats && thin.is_empty() {
        return (false, false);
    }
    let signature = signature();
    let dropped = drop.iter().any(|(prefix, least)| count > *least && signature.starts_with(prefix.as_str()));
    if stats {
        let mut counts = COUNTS.lock().unwrap();
        let (map, total) = counts.get_or_insert_with(Default::default);
        let entry = map.entry(signature.to_owned()).or_default();
        entry.0 += 1;
        entry.1 += count as u64;
        *total += 1;
        if *total % 20000 == 0 {
            let mut busiest: Vec<_> = map.iter().collect();
            busiest.sort_by_key(|(_, (draws, _))| std::cmp::Reverse(*draws));
            for (signature, (draws, indices)) in busiest.into_iter().take(25) {
                log::info!("draws {draws:6} indices {indices:9} {signature}");
            }
            map.clear();
        }
    }
    (dropped, !thin.is_empty() && signature.starts_with(thin.as_str()))
}

fn unused_outputs(r: &[u32]) -> u32 {
    let mask = if r[REG_COLOR_BUFFER_WRITE] != 0 && LogicOp::read(r) != Some(LogicOp::Noop) { (r[REG_DEPTH_COLOR_MASK] >> 8) & 0xF } else { 0 };
    let (color, alpha) = (mask & 7 != 0, mask & 8 != 0);
    let (color_used, alpha_used) = if r[REG_COLOR_OPERATION] & 0x100 == 0 {
        (color, alpha)
    } else {
        let config = r[REG_BLEND_FUNC];
        let field = |shift: u32| (config >> shift) & 0xF;
        let min_max = |equation: u32| matches!(equation & 7, 3 | 4);
        let reads_alpha = |factor: u32| matches!(factor, 6 | 7 | 14);
        let color_blended = color && !min_max(config);
        (
            color && (min_max(config) || field(16) != 0 || matches!(field(20), 2 | 3)),
            alpha && (min_max(config >> 8) || field(24) != 0 || matches!(field(28), 2 | 3) || reads_alpha(field(28)))
                || color_blended && (reads_alpha(field(16)) || reads_alpha(field(20))),
        )
    };
    let alpha_used = alpha_used || r[REG_ALPHA_TEST] & 1 != 0;
    (!color_used as u32) << 8 | (!alpha_used as u32) << 9
}

struct Drops {
    prefixes: Vec<(String, usize)>,
    depth: Vec<String>,
}

static DROPS: std::sync::RwLock<Option<Arc<Drops>>> = std::sync::RwLock::new(None);

pub fn set_drops(rules: &str) {
    let entries: Vec<&str> = rules.split(',').filter(|entry| !entry.is_empty()).collect();
    let prefixes = entries
        .iter()
        .filter(|entry| !entry.starts_with('@'))
        .map(|entry| match entry.split_once('>') {
            Some((prefix, least)) => (prefix.to_owned(), least.trim().parse().unwrap_or(0)),
            None => ((*entry).to_owned(), 0),
        })
        .collect();
    let depth = entries.iter().filter_map(|entry| entry.strip_prefix("@depth")).map(|rest| rest.strip_prefix(':').unwrap_or(rest).to_owned()).collect();
    *DROPS.write().unwrap() = Some(Arc::new(Drops { prefixes, depth }));
}

fn drops() -> Arc<Drops> {
    if let Some(drops) = DROPS.read().unwrap().as_ref() {
        return drops.clone();
    }
    set_drops(&std::env::var("ZAKURO_DROP_DRAWS").unwrap_or_default());
    drops()
}

fn timed(index: usize) -> Option<Timed> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ON.get_or_init(|| std::env::var_os("ZAKURO_GLES_TIMES").is_some()).then(|| Timed(index, std::time::Instant::now()))
}

static WAITS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());


fn pooled<T: Send + 'static>(worker: &Worker, gl: GlRef, (pool, coming): (&mut Vec<T>, &mut Option<std::sync::mpsc::Receiver<Vec<T>>>), make: fn(&glow::Context) -> Option<T>, waited: &'static str) -> Result<T, String> {
    if let Some(names) = coming.as_ref().and_then(|coming| coming.try_recv().ok()) {
        pool.extend(names);
        *coming = None;
    }
    if pool.len() < 32 && coming.is_none() {
        let (send, receiver) = std::sync::mpsc::channel();
        worker.post_now(move || drop(send.send((0..64).filter_map(|_| make(&gl)).collect::<Vec<_>>())));
        *coming = Some(receiver);
    }
    if pool.is_empty() {
        wait_from(waited);
        let names = coming.take().map(|coming| coming.recv()).ok_or("no names coming")?.map_err(|_| "the GL thread stopped")?;
        pool.extend(names);
    }
    Ok(pool.pop().expect("a name was made"))
}

thread_local! {
    static SYNC_WHY: std::cell::Cell<&'static str> = const { std::cell::Cell::new("sync") };
}

pub(crate) fn sync_why(why: &'static str) {
    SYNC_WHY.with(|cell| cell.set(why));
}

fn left_to_cpu(what: &str, input: u32, len: u32, details: String, surfaces: &[Surface]) {
    static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(s) = surfaces.iter().find(|s| s.dirty_overlaps(input, len)) else { return };
    if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 200 {
        return;
    }
    log::info!(
        "{what} left to the CPU, {len} bytes from {input:08X}, {details}; the drawing there is {:08X} {}x{} {:?} {} rows {:?}",
        s.addr,
        s.width,
        s.height,
        s.kind,
        if s.tiled { "tiled" } else { "linear" },
        s.dirty
    );
}

fn wait_from(name: &'static str) {
    let mut waits = WAITS.lock().unwrap();
    match waits.iter_mut().find(|(n, _)| *n == name) {
        Some(entry) => entry.1 += 1,
        None => waits.push((name, 1)),
    }
}

static DRAW_COUNTS: DrawCounts = DrawCounts::new();
const DRAW_COUNT_FLUSHES: u64 = 3600;

struct DrawCounts {
    draws: std::sync::atomic::AtomicU64,
    alike: std::sync::atomic::AtomicU64,
    transfers: std::sync::atomic::AtomicU64,
    unscaled_transfers: std::sync::atomic::AtomicU64,
    presents: std::sync::atomic::AtomicU64,
}

impl DrawCounts {
    const fn new() -> DrawCounts {
        const ZERO: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        DrawCounts { draws: ZERO, alike: ZERO, transfers: ZERO, unscaled_transfers: ZERO, presents: ZERO }
    }

    fn add(count: &std::sync::atomic::AtomicU64, more: usize) {
        count.fetch_add(more as u64, std::sync::atomic::Ordering::Relaxed);
    }

    fn report(&self) {
        let [draws, alike, transfers, unscaled, presents] = [&self.draws, &self.alike, &self.transfers, &self.unscaled_transfers, &self.presents].map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed));
        log::info!("draw counts: {draws} draws, {alike} like the one before ({}%), {transfers} transfers, {unscaled} unscaled, over {presents} presents", alike * 100 / draws.max(1));
    }
}

fn report_times() {
    log::info!("gl waits: {:?}", std::mem::take(&mut *WAITS.lock().unwrap()));
    let line: Vec<String> = TIMED
        .iter()
        .enumerate()
        .map(|(i, name)| format!("{name} {}ms/{}", TIMES[i * 2].swap(0, std::sync::atomic::Ordering::Relaxed) / 1000, TIMES[i * 2 + 1].swap(0, std::sync::atomic::Ordering::Relaxed)))
        .collect();
    log::info!("gl times: {}", line.join(", "));
    let culled = CULLED.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed));
    if culled[1] > 0 {
        log::info!("culled {} of {} heavy draws", culled[0], culled[1]);
    }
}

fn fnv(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in parts.iter().flat_map(|part| part.bytes().chain([0])) {
        hash = (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn format_index(format: ColorFormat) -> i32 {
    match format {
        ColorFormat::Rgba8 => 0,
        ColorFormat::Rgb8 => 1,
        ColorFormat::Rgb565 => 2,
        ColorFormat::Rgb5A1 => 3,
        ColorFormat::Rgba4 => 4,
    }
}

fn pixel_offset(tiled: bool, x: u32, y: u32, width: u32, bpp: u32) -> usize {
    if tiled {
        morton_offset(x, y, width, bpp) as usize
    } else {
        ((y * width + x) * bpp) as usize
    }
}

fn store_rows<const BPP: usize>(data: &[u8], out: &mut [u8], width: u32, height: u32, tiled: bool, rows: (u32, u32), encode: impl Fn([u8; 4]) -> [u8; BPP]) {
    const SPREAD: [usize; 8] = [0, 1, 4, 5, 16, 17, 20, 21];
    let width = width as usize;
    for y in rows.0..rows.1 {
        let source = &data[(height - 1 - y) as usize * width * 4..][..width * 4];
        if tiled && width.is_multiple_of(8) {
            let row_base = y as usize / 8 * width * 8 + (SPREAD[y as usize & 7] << 1);
            for (tile, pixels) in source.as_chunks::<32>().0.iter().enumerate() {
                let tile_base = row_base + tile * 64;
                for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                    let at = (tile_base + SPREAD[i]) * BPP;
                    out[at..at + BPP].copy_from_slice(&encode(*pixel));
                }
            }
        } else {
            for (x, pixel) in source.as_chunks::<4>().0.iter().enumerate() {
                let at = pixel_offset(tiled, x as u32, y, width as u32, BPP as u32);
                out[at..at + BPP].copy_from_slice(&encode(*pixel));
            }
        }
    }
}

const LIGHTING_BASE: usize = 68;

#[derive(Default)]
struct Cached {
    framebuffer: Option<glow::Framebuffer>,
    program: Option<glow::Program>,
    depth_range: Option<(u32, u32)>,
    scissor: Option<[i32; 4]>,
    color_mask: Option<u32>,
    blend: Option<Option<(u32, u32)>>,
    depth: Option<Option<u32>>,
    depth_mask: Option<bool>,
    stencil: Option<Option<(u32, u32, u32)>>,
    units: [Option<(glow::Texture, Option<glow::Sampler>)>; 6],
    cube: Option<(glow::Texture, glow::Sampler)>,
    active_unit: Option<usize>,
    tables_bound: Option<usize>,
    viewport: Option<[i32; 4]>,
    cull: Option<u32>,
    vertex_array: Option<glow::VertexArray>,
    stride: Option<usize>,
    enabled: Option<u16>,
    constants: [Option<[u32; 4]>; 16],
    resident: Option<(Vec<usize>, Vec<(usize, Attribute)>)>,
    uniforms: Option<u64>,
    shading: Option<u64>,
}

unsafe fn enable_slots(gl: &glow::Context, enabled: &mut Option<u16>, want: u16) {
    let changed = enabled.map_or(u16::MAX, |was| was ^ want);
    for slot in (0..16).filter(|slot| changed & 1 << slot != 0) {
        if want & 1 << slot != 0 {
            gl.enable_vertex_attrib_array(slot);
        } else {
            gl.disable_vertex_attrib_array(slot);
        }
    }
    *enabled = Some(want);
}

unsafe fn constant(gl: &glow::Context, held: &mut [Option<[u32; 4]>; 16], slot: u32, value: [f32; 4]) {
    let bits = Some(value.map(f32::to_bits));
    if held[slot as usize] != bits {
        gl.vertex_attrib_4_f32(slot, value[0], value[1], value[2], value[3]);
        held[slot as usize] = bits;
    }
}

struct Ring {
    buffer: glow::Buffer,
    size: usize,
    offset: usize,
    align: usize,
    laps: u64,
    mapped: Option<(*mut u8, [Option<glow::Fence>; 4])>,
}

fn persistent(gl: &glow::Context) -> bool {
    static PERSISTENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PERSISTENT.get_or_init(|| gl.supported_extensions().contains("GL_EXT_buffer_storage") && !crate::switch("ZAKURO_NO_PERSISTENT", "rings written through GL"))
}

impl Ring {
    fn new(gl: &glow::Context, target: u32, size: usize, align: usize) -> Result<Ring, String> {
        unsafe {
            let mut buffer = gl.create_buffer()?;
            gl.bind_buffer(target, Some(buffer));
            if persistent(gl) {
                let flags = glow::MAP_WRITE_BIT | glow::MAP_PERSISTENT_BIT | glow::MAP_COHERENT_BIT;
                gl.buffer_storage(target, size as i32, None, flags);
                let base = gl.map_buffer_range(target, 0, size as i32, flags);
                if !base.is_null() {
                    return Ok(Ring { buffer, size, offset: 0, align, laps: 0, mapped: Some((base, Default::default())) });
                }
                log::warn!("could not map a buffer for good, GL error {:#x}, written through GL instead: target {target:#x}, {} KiB", gl.get_error(), size >> 10);
                gl.delete_buffer(buffer);
                buffer = gl.create_buffer()?;
                gl.bind_buffer(target, Some(buffer));
            }
            gl.buffer_data_size(target, size as i32, glow::STREAM_DRAW);
            Ok(Ring { buffer, size, offset: 0, align, laps: 0, mapped: None })
        }
    }

    fn push(&mut self, gl: &glow::Context, target: u32, bytes: &[u8]) -> Result<usize, String> {
        self.push_aligned(gl, target, bytes, self.align)
    }

    fn push_aligned(&mut self, gl: &glow::Context, target: u32, bytes: &[u8], align: usize) -> Result<usize, String> {
        let _timed = timed(17);
        if self.mapped.is_some() && !bytes.is_empty() && bytes.len() + align > self.size / 4 {
            let mut bigger = Ring::new(gl, target, ((bytes.len() + align) * 4).next_power_of_two(), self.align)?;
            bigger.laps = self.laps + 1;
            let old = std::mem::replace(self, bigger);
            unsafe {
                if let Some((_, fences)) = old.mapped {
                    fences.into_iter().flatten().for_each(|fence| gl.delete_sync(fence));
                }
                gl.delete_buffer(old.buffer);
            }
            return self.push_aligned(gl, target, bytes, align);
        }
        let mut at = self.offset.div_ceil(align) * align;
        if let Some((base, fences)) = &mut self.mapped {
            let quarter = self.size / 4;
            if bytes.is_empty() {
                return Err(format!("{} bytes for a ring of {}", bytes.len(), self.size));
            }
            if at / quarter != (at + bytes.len() - 1) / quarter {
                at = ((at / quarter + 1) * quarter).div_ceil(align) * align;
            }
            if at + bytes.len() > self.size {
                at = 0;
                self.laps += 1;
            }
            let (open, next) = (self.offset.saturating_sub(1) / quarter, at / quarter);
            unsafe {
                if next != open {
                    if let Some(old) = fences[open].replace(gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0)?) {
                        gl.delete_sync(old);
                    }
                    if let Some(fence) = fences[next].take() {
                        while gl.client_wait_sync(fence, glow::SYNC_FLUSH_COMMANDS_BIT, 100_000_000) == glow::TIMEOUT_EXPIRED {}
                        gl.delete_sync(fence);
                    }
                }
                if target != glow::UNIFORM_BUFFER {
                    gl.bind_buffer(target, Some(self.buffer));
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(at), bytes.len());
            }
            self.offset = at + bytes.len();
            return Ok(at);
        }
        unsafe {
            gl.bind_buffer(target, Some(self.buffer));
            if at + bytes.len() > self.size {
                if bytes.len() > self.size {
                    self.size = bytes.len().next_power_of_two();
                }
                gl.buffer_data_size(target, self.size as i32, glow::STREAM_DRAW);
                at = 0;
                self.laps += 1;
            }
            let access = glow::MAP_WRITE_BIT | glow::MAP_UNSYNCHRONIZED_BIT | glow::MAP_INVALIDATE_RANGE_BIT;
            let mapped = gl.map_buffer_range(target, at as i32, bytes.len() as i32, access);
            if mapped.is_null() {
                return Err("could not map a buffer".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped, bytes.len());
            gl.unmap_buffer(target);
        }
        self.offset = at + bytes.len();
        Ok(at)
    }
}

struct Texture {
    texture: glow::Texture,
    alpha: Option<glow::Texture>,
    token: Arc<()>,
    used: u64,
}

enum Attribute {
    Constant([f32; 4]),
    Array { offset: usize, ty: u32, count: u32, stride: u32 },
}

impl PartialEq for Attribute {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Attribute::Constant(a), Attribute::Constant(b)) => a.map(f32::to_bits) == b.map(f32::to_bits),
            (Attribute::Array { offset: a, ty: b, count: c, stride: d }, Attribute::Array { offset: e, ty: f, count: g, stride: h }) => (a, b, c, d) == (e, f, g, h),
            _ => false,
        }
    }
}

enum Attributes {
    Packed { bytes: Vec<u8>, stride: usize },
    Fetched { bytes: Vec<u8>, slots: Vec<Attribute> },
    Resident { arrays: Vec<Arc<[u8]>>, slots: Vec<(usize, Attribute)>, streamed: u32 },
}

#[derive(Default)]
struct Resident {
    buffers: rustc_hash::FxHashMap<(usize, usize), (glow::Buffer, usize, Arc<[u8]>, u64)>,
    slabs: Vec<(glow::Buffer, usize, *mut u8)>,
    filled: usize,
    bytes: usize,
    draws: u64,
}

const SLAB_BYTES: usize = 4 << 20;

const STREAMED_BYTES: usize = 512 << 10;

const RESIDENT_BYTES: usize = 64 << 20;

fn memory_available_mib() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.split_whitespace().next()?.parse::<u64>().ok()).map(|kib| kib >> 10);
    Some((field("MemAvailable:")?, (field("MemTotal:")? / 5).clamp(128, 256)))
}

fn memory_total_mib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    text.lines().find_map(|line| line.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok()).map(|kib| kib >> 10)
}

fn most_quarters(largest: u32, room_mib: Option<u64>) -> u32 {
    let fits = (largest / LONGEST_SURFACE) as u64;
    let room = room_mib.map_or(u64::MAX, |mib| ((mib << 20) / KEPT_BYTES).isqrt());
    (fits.min(room).max(1) * 4) as u32
}

const RESIDENT_ARRAYS: usize = 2048;

impl Resident {
    fn touch(&mut self, array: &Arc<[u8]>) -> bool {
        let key = (Arc::as_ptr(array) as *const u8 as usize, array.len());
        match self.buffers.get_mut(&key) {
            Some((_, _, _, used)) => { *used = self.draws; true }
            None => false,
        }
    }

    fn buffer(&mut self, gl: &glow::Context, array: &Arc<[u8]>) -> Result<(glow::Buffer, usize), String> {
        let key = (Arc::as_ptr(array) as *const u8 as usize, array.len());
        let draws = self.draws;
        if let Some((buffer, at, _, used)) = self.buffers.get_mut(&key) {
            *used = draws;
            return Ok((*buffer, *at));
        }
        let len = array.len();
        let at = self.filled.next_multiple_of(64);
        if self.slabs.last().is_some_and(|&(_, size, base)| !base.is_null() && at + len <= size) {
            let &(buffer, _, base) = self.slabs.last().expect("a buffer with room");
            unsafe { std::ptr::copy_nonoverlapping(array.as_ptr(), base.add(at), len) };
            self.filled = at + len;
            self.buffers.insert(key, (buffer, at, array.clone(), draws));
            return Ok((buffer, at));
        }
        let packed = persistent(gl);
        let size = if packed { len.max(SLAB_BYTES) } else { len }.next_multiple_of(4096);
        let mut newest = rustc_hash::FxHashMap::<glow::Buffer, u64>::default();
        if self.bytes + size > RESIDENT_BYTES || self.slabs.len() >= RESIDENT_ARRAYS {
            for &(buffer, _, _, used) in self.buffers.values() {
                let newest = newest.entry(buffer).or_default();
                *newest = (*newest).max(used);
            }
        }
        while self.bytes + size > RESIDENT_BYTES || self.slabs.len() >= RESIDENT_ARRAYS {
            let used = |slab: &(glow::Buffer, usize, *mut u8)| newest.get(&slab.0).copied().unwrap_or(0);
            let Some(oldest) = (0..self.slabs.len()).filter(|&index| used(&self.slabs[index]) != draws).min_by_key(|&index| used(&self.slabs[index])) else { break };
            let (buffer, size, _) = self.slabs.remove(oldest);
            self.buffers.retain(|_, (taken, ..)| *taken != buffer);
            self.bytes -= size;
            unsafe { gl.delete_buffer(buffer) };
        }
        let (buffer, base) = unsafe {
            let mut buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            let mut base = std::ptr::null_mut();
            if packed {
                let flags = glow::MAP_WRITE_BIT | glow::MAP_PERSISTENT_BIT | glow::MAP_COHERENT_BIT;
                gl.buffer_storage(glow::ARRAY_BUFFER, size as i32, None, flags);
                base = gl.map_buffer_range(glow::ARRAY_BUFFER, 0, size as i32, flags);
                if base.is_null() {
                    log::warn!("could not map a buffer for arrays, GL error {:#x}, a buffer each instead", gl.get_error());
                    gl.delete_buffer(buffer);
                    buffer = gl.create_buffer()?;
                    gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
                }
            }
            if base.is_null() {
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, array, glow::STATIC_DRAW);
            } else {
                std::ptr::copy_nonoverlapping(array.as_ptr(), base, len);
            }
            (buffer, base)
        };
        self.slabs.push((buffer, size, base));
        (self.bytes, self.filled) = (self.bytes + size, len);
        self.buffers.insert(key, (buffer, 0, array.clone(), draws));
        Ok((buffer, 0))
    }
}

struct Pool<T>(std::sync::Mutex<Vec<Vec<T>>>);

impl<T> Pool<T> {
    const fn new() -> Self {
        Pool(std::sync::Mutex::new(Vec::new()))
    }

    fn take(&self, capacity: usize) -> Vec<T> {
        let mut buffer = self.0.lock().unwrap().pop().unwrap_or_default();
        buffer.reserve(capacity);
        buffer
    }

    fn give(&self, mut buffer: Vec<T>) {
        if buffer.capacity() == 0 || buffer.capacity() * std::mem::size_of::<T>() > 1 << 20 {
            return;
        }
        buffer.clear();
        let mut pool = self.0.lock().unwrap();
        if pool.len() < 64 {
            pool.push(buffer);
        }
    }
}

struct Shared(std::sync::Mutex<Vec<Arc<[u32]>>>);

impl Shared {
    fn copy(&self, words: &[u32]) -> Arc<[u32]> {
        let kept = {
            let mut pool = self.0.lock().unwrap();
            pool.iter().rposition(|kept| kept.len() == words.len()).map(|at| pool.swap_remove(at))
        };
        match kept {
            Some(mut kept) => {
                Arc::get_mut(&mut kept).expect("held by the pool alone").copy_from_slice(words);
                kept
            }
            None => Arc::from(words),
        }
    }

    fn give(&self, mut words: Arc<[u32]>) {
        if Arc::get_mut(&mut words).is_some() {
            let mut pool = self.0.lock().unwrap();
            if pool.len() < 64 {
                pool.push(words);
            }
        }
    }
}

static SHARED: Shared = Shared(std::sync::Mutex::new(Vec::new()));
static WORDS: Pool<u32> = Pool::new();
static BYTES: Pool<u8> = Pool::new();
static ARRAYS: Pool<Arc<[u8]>> = Pool::new();
static SLOTS: Pool<(usize, Attribute)> = Pool::new();

enum Submit {
    Triangles { viewport: [i32; 4], vertices: Vec<u8>, count: i32 },
    Shaded { viewport: [i32; 4], cull: u32, uniforms: Arc<[u32]>, uniforms_hash: u64, attributes: Attributes, indices: Vec<u8>, count: i32, range: (u32, u32), resident_indices: Option<Arc<[u8]>> },
}

struct DrawJob {
    occlusion: Option<(u64, u64)>,
    framebuffer: glow::Framebuffer,
    program: glow::Program,
    fingerprint: u64,
    depth_range: (f32, f32),
    scissor: [i32; 4],
    color_mask: u32,
    blend: Option<(u32, u32)>,
    depth: Option<u32>,
    depth_mask: bool,
    stencil: Option<(u32, u32, bool)>,
    bound: [(glow::Texture, Option<glow::Sampler>); 6],
    cube: Option<(glow::Texture, glow::Sampler)>,
    uniforms: Arc<[u32]>,
    uniforms_hash: u64,
    vertex_array: glow::VertexArray,
    shaded_array: glow::VertexArray,
    geometry: Submit,
    targets: [Option<glow::Texture>; 2],
    sources: [Option<glow::Texture>; 3],
    tables: Option<(u64, Arc<[u8]>)>,
    shadow: Option<glow::Texture>,
}

impl DrawJob {
    fn submit_logged(self, gl: GlRef) {
        #[cfg(feature = "vulkan")]
        if vulkan() {
            if let Err(error) = vk::draw(self) {
                if super::first_time(&error) {
                    log::error!("Vulkan could not draw, {error}");
                }
            }
            return;
        }
        if let Err(error) = self.submit(gl) {
            if super::first_time(&error) {
                log::error!("the GPU could not draw, {error}");
            }
        }
    }

    fn submit(self, gl: GlRef) -> Result<(), String> {
        let _timed_gl = timed(9);
        for source in self.sources.into_iter().chain([self.shadow]).flatten() {
            flush_clears(Some(source));
        }
        local(|local| {
            if let Some((id, bytes)) = &self.tables {
                match local.table_sets.get(id).filter(|(laps, _)| *laps == local.tables.laps) {
                    Some(&(_, at)) => local.tables_at = Some(at),
                    None => match local.tables.push(&gl, glow::SHADER_STORAGE_BUFFER, bytes) {
                        Ok(at) => {
                            local.tables_at = Some(at);
                            if local.table_sets.len() > 1024 {
                                local.table_sets.clear();
                            }
                            local.table_sets.insert(*id, (local.tables.laps, at));
                        }
                        Err(error) => log::error!("could not upload the lighting tables, {error}"),
                    },
                }
            }
            let query = match self.occlusion {
                Some((key, picture)) => match unsafe { local.occlusion.check(&gl, key, picture) } {
                    (false, _) => return Ok(()),
                    (true, query) => query,
                },
                None => None,
            };
            let mut cleared = false;
            let mut i = 0;
            while i < local.clears.len() {
                if !self.targets.contains(&Some(local.clears[i].texture)) {
                    i += 1;
                    continue;
                }
                let clear = local.clears.swap_remove(i);
                unsafe {
                    if !cleared {
                        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
                    }
                    clear_bound(&gl, clear.kind, &clear.pixel);
                }
                cleared = true;
            }
            if std::mem::take(&mut local.disturbed) || cleared {
                let old = std::mem::take(&mut local.cache);
                local.cache = Cached { uniforms: old.uniforms, shading: old.shading, tables_bound: old.tables_bound, stride: old.stride, enabled: old.enabled, constants: old.constants, resident: old.resident, ..Cached::default() };
                if cleared {
                    local.cache.framebuffer = Some(self.framebuffer);
                }
            }
            let cache = &mut local.cache;
            let factor = |raw: u32| FACTORS.get((raw & 0xF) as usize).copied().unwrap_or(glow::ONE);
            let equation = |raw: u32| EQUATIONS.get((raw & 7) as usize).copied().unwrap_or(glow::FUNC_ADD);
            unsafe {
                if cache.framebuffer != Some(self.framebuffer) {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
                    cache.framebuffer = Some(self.framebuffer);
                }
                drawing(self.fingerprint);
                let _drawing = Drawing;
                if cache.program != Some(self.program) {
                    bind_program(&gl, self.program);
                    cache.program = Some(self.program);
                }
                let range = (self.depth_range.0.to_bits(), self.depth_range.1.to_bits());
                if cache.depth_range != Some(range) {
                    gl.depth_range_f32(self.depth_range.0, self.depth_range.1);
                    cache.depth_range = Some(range);
                }
                let scissor = self.scissor;
                if cache.scissor != Some(scissor) {
                    if cache.scissor.is_none() {
                        gl.enable(glow::SCISSOR_TEST);
                    }
                    gl.scissor(scissor[0], scissor[1], scissor[2], scissor[3]);
                    cache.scissor = Some(scissor);
                }
                let color_mask = self.color_mask;
                if cache.color_mask != Some(color_mask) {
                    gl.color_mask(color_mask & 1 != 0, color_mask & 2 != 0, color_mask & 4 != 0, color_mask & 8 != 0);
                    cache.color_mask = Some(color_mask);
                }
                if cache.blend != Some(self.blend) {
                    match self.blend {
                        Some((config, color)) => {
                            let constant = color.to_le_bytes().map(|c| c as f32 / 255.0);
                            gl.enable(glow::BLEND);
                            gl.blend_equation_separate(equation(config), equation(config >> 8));
                            gl.blend_func_separate(factor(config >> 16), factor(config >> 20), factor(config >> 24), factor(config >> 28));
                            gl.blend_color(constant[0], constant[1], constant[2], constant[3]);
                        }
                        None => gl.disable(glow::BLEND),
                    }
                    cache.blend = Some(self.blend);
                }
                if cache.depth != Some(self.depth) {
                    match self.depth {
                        Some(func) => {
                            gl.enable(glow::DEPTH_TEST);
                            gl.depth_func(func);
                        }
                        None => gl.disable(glow::DEPTH_TEST),
                    }
                    cache.depth = Some(self.depth);
                }
                if cache.depth_mask != Some(self.depth_mask) {
                    gl.depth_mask(self.depth_mask);
                    cache.depth_mask = Some(self.depth_mask);
                }
                let stencil = self.stencil.map(|(test, op, writable)| (test & 0xFFFF_FFF0, op, if writable { (test >> 8) & 0xFF } else { 0 }));
                if cache.stencil != Some(stencil) {
                    match self.stencil {
                        Some((test, op, writable)) => {
                            gl.enable(glow::STENCIL_TEST);
                            gl.stencil_func(COMPARES[((test >> 4) & 7) as usize], ((test >> 16) & 0xFF) as i32, (test >> 24) & 0xFF);
                            gl.stencil_op(STENCIL_OPS[(op & 7) as usize], STENCIL_OPS[((op >> 4) & 7) as usize], STENCIL_OPS[((op >> 8) & 7) as usize]);
                            gl.stencil_mask(if writable { (test >> 8) & 0xFF } else { 0 });
                        }
                        None => gl.disable(glow::STENCIL_TEST),
                    }
                    cache.stencil = Some(stencil);
                }
                for (unit, (texture, sampler)) in self.bound.into_iter().enumerate() {
                    let was = cache.units[unit];
                    if was.map(|(texture, _)| texture) != Some(texture) {
                        if cache.active_unit != Some(unit) {
                            gl.active_texture(glow::TEXTURE0 + unit as u32);
                            cache.active_unit = Some(unit);
                        }
                        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    }
                    if was.map(|(_, sampler)| sampler) != Some(sampler) {
                        gl.bind_sampler(unit as u32, sampler);
                    }
                    cache.units[unit] = Some((texture, sampler));
                }
                if let Some((texture, sampler)) = self.cube.filter(|&cube| cache.cube != Some(cube)) {
                    gl.active_texture(glow::TEXTURE0 + 6);
                    cache.active_unit = Some(6);
                    gl.bind_texture(glow::TEXTURE_CUBE_MAP, Some(texture));
                    gl.bind_sampler(6, Some(sampler));
                    cache.cube = Some((texture, sampler));
                }
                if cache.uniforms != Some(self.uniforms_hash) {
                    let offset = local.uniforms.push(&gl, glow::UNIFORM_BUFFER, word_bytes(&self.uniforms))?;
                    gl.bind_buffer_range(glow::UNIFORM_BUFFER, 3, Some(local.uniforms.buffer), offset as i32, self.uniforms.len() as i32 * 4);
                    local.cache.uniforms = Some(self.uniforms_hash);
                }
                SHARED.give(self.uniforms);
                if let Some(at) = local.tables_at.filter(|&at| local.cache.tables_bound != Some(at)) {
                    gl.bind_buffer_range(glow::SHADER_STORAGE_BUFFER, 4, Some(local.tables.buffer), at as i32, TABLES_SIZE as i32);
                    local.cache.tables_bound = Some(at);
                }
                let cache = &mut local.cache;
                if let Some(texture) = self.shadow {
                    gl.bind_image_texture(0, Some(texture), 0, false, 0, glow::READ_WRITE, glow::R32UI);
                }
                match self.geometry {
                    Submit::Triangles { viewport, vertices, count } => {
                        if cache.viewport != Some(viewport) {
                            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
                            cache.viewport = Some(viewport);
                        }
                        if cache.cull != Some(0) {
                            gl.disable(glow::CULL_FACE);
                            cache.cull = Some(0);
                        }
                        if cache.vertex_array != Some(self.vertex_array) {
                            gl.bind_vertex_array(Some(self.vertex_array));
                            cache.vertex_array = Some(self.vertex_array);
                        }
                        let offset = local.vertices.push(&gl, glow::ARRAY_BUFFER, &vertices)?;
                        BYTES.give(vertices);
                        gl.draw_arrays(glow::TRIANGLES, (offset / VERTEX_SIZE) as i32, count);
                    }
                    Submit::Shaded { viewport, cull, uniforms, uniforms_hash, attributes, indices, count, range, resident_indices } => {
                        if cache.viewport != Some(viewport) {
                            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
                            cache.viewport = Some(viewport);
                        }
                        if cache.cull != Some(cull) {
                            match cull & 3 {
                                0 => gl.disable(glow::CULL_FACE),
                                mode => {
                                    gl.enable(glow::CULL_FACE);
                                    gl.front_face(if cull & 4 != 0 { glow::CW } else { glow::CCW });
                                    gl.cull_face(if mode == 1 { glow::FRONT } else { glow::BACK });
                                }
                            }
                            cache.cull = Some(cull);
                        }
                        if cache.shading != Some(uniforms_hash) {
                            let offset = local.shading.push(&gl, glow::UNIFORM_BUFFER, word_bytes(&uniforms))?;
                            gl.bind_buffer_range(glow::UNIFORM_BUFFER, 6, Some(local.shading.buffer), offset as i32, uniforms.len() as i32 * 4);
                            local.cache.shading = Some(uniforms_hash);
                        }
                        SHARED.give(uniforms);
                        let cache = &mut local.cache;
                        if cache.vertex_array != Some(self.shaded_array) {
                            gl.bind_vertex_array(Some(self.shaded_array));
                            cache.vertex_array = Some(self.shaded_array);
                        }
                        let base_vertex = match attributes {
                            Attributes::Fetched { bytes, slots } => {
                                let _respec = timed(21);
                                let at = local.inputs.push_aligned(&gl, glow::ARRAY_BUFFER, &bytes, 16)?;
                                BYTES.give(bytes);
                                let want = slots.iter().enumerate().fold(0u16, |want, (slot, attribute)| want | (matches!(attribute, Attribute::Array { .. }) as u16) << slot);
                                enable_slots(&gl, &mut local.cache.enabled, want);
                                for (slot, attribute) in slots.iter().enumerate() {
                                    let slot = slot as u32;
                                    match *attribute {
                                        Attribute::Array { offset, ty, count, stride } => {
                                            let kind = [glow::BYTE, glow::UNSIGNED_BYTE, glow::SHORT, glow::FLOAT][(ty & 3) as usize];
                                            gl.vertex_attrib_pointer_f32(slot, count as i32, kind, false, stride as i32, (at + offset) as i32);
                                            local.cache.constants[slot as usize] = None;
                                        }
                                        Attribute::Constant(value) => constant(&gl, &mut local.cache.constants, slot, value),
                                    }
                                }
                                (local.cache.stride, local.cache.resident) = (None, None);
                                0
                            }
                            Attributes::Resident { arrays, slots, streamed } => {
                                local.resident.draws += 1;
                                let at = |array: &Arc<[u8]>| Arc::as_ptr(array) as *const u8 as usize;
                                let same = streamed == 0 && local.cache.resident.as_ref().is_some_and(|(last, read)| last.len() == arrays.len() && last.iter().zip(&arrays).all(|(&last, array)| last == at(array)) && *read == slots)
                                    && arrays.iter().all(|array| local.resident.touch(array));
                                if !same {
                                    let key: Vec<usize> = arrays.iter().map(at).collect();
                                    let _respec = timed(22);
                                    let cached = crate::fast_with(crate::speedup::MESHES);
                                    let mut buffers = Vec::with_capacity(arrays.len());
                                    for (index, array) in arrays.iter().enumerate() {
                                        buffers.push(match streamed & 1 << index {
                                            0 if cached || array.len() > STREAMED_BYTES => local.resident.buffer(&gl, array)?,
                                            _ => (local.inputs.buffer, local.inputs.push_aligned(&gl, glow::ARRAY_BUFFER, array, 16)?),
                                        });
                                    }
                                    let want = slots.iter().enumerate().fold(0u16, |want, (slot, (_, attribute))| want | (matches!(attribute, Attribute::Array { .. }) as u16) << slot);
                                    enable_slots(&gl, &mut local.cache.enabled, want);
                                    let mut bound = None;
                                    for (slot, (array, attribute)) in slots.iter().enumerate() {
                                        let slot = slot as u32;
                                        match *attribute {
                                            Attribute::Array { offset, ty, count, stride } => {
                                                let kind = [glow::BYTE, glow::UNSIGNED_BYTE, glow::SHORT, glow::FLOAT][(ty & 3) as usize];
                                                let (buffer, base) = buffers[*array];
                                                if bound != Some(buffer) {
                                                    gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
                                                    bound = Some(buffer);
                                                }
                                                gl.vertex_attrib_pointer_f32(slot, count as i32, kind, false, stride as i32, (base + offset) as i32);
                                                local.cache.constants[slot as usize] = None;
                                            }
                                            Attribute::Constant(value) => constant(&gl, &mut local.cache.constants, slot, value),
                                        }
                                    }
                                    local.cache.stride = None;
                                    let (kept, given) = match streamed {
                                        0 => (Some((key, slots)), None),
                                        _ => (None, Some(slots)),
                                    };
                                    for old in std::mem::replace(&mut local.cache.resident, kept).map(|(_, old)| old).into_iter().chain(given) {
                                        SLOTS.give(old);
                                    }
                                } else {
                                    SLOTS.give(slots);
                                }
                                ARRAYS.give(arrays);
                                0
                            }
                            Attributes::Packed { bytes, stride } => {
                                let vertex_bytes = stride.max(1) * 16;
                                let offset = local.inputs.push_aligned(&gl, glow::ARRAY_BUFFER, &bytes, vertex_bytes)?;
                                BYTES.give(bytes);
                                local.cache.resident = None;
                                if local.cache.stride != Some(stride) {
                                    enable_slots(&gl, &mut local.cache.enabled, (1u32 << stride.min(16)).wrapping_sub(1) as u16);
                                    for slot in 0..stride.min(16) as u32 {
                                        gl.vertex_attrib_pointer_f32(slot, 4, glow::FLOAT, false, (stride * 16) as i32, (slot as usize * 16) as i32);
                                        local.cache.constants[slot as usize] = None;
                                    }
                                    local.cache.stride = Some(stride);
                                }
                                (offset / vertex_bytes) as i32
                            }
                        };
                        let (index_offset, kind) = match &resident_indices {
                            Some(bytes) => {
                                let (buffer, at) = local.resident.buffer(&gl, bytes)?;
                                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(buffer));
                                (at, if bytes.len() == count as usize * 2 { glow::UNSIGNED_SHORT } else { glow::UNSIGNED_INT })
                            }
                            None => {
                                let kind = if indices.len() == count as usize * 2 { glow::UNSIGNED_SHORT } else { glow::UNSIGNED_INT };
                                let offset = local.indices.push(&gl, glow::ELEMENT_ARRAY_BUFFER, &indices)?;
                                BYTES.give(indices);
                                (offset, kind)
                            }
                        };
                        let called = timed(18);
                        let draw_range = DRAW_RANGE.load(std::sync::atomic::Ordering::Relaxed);
                        static NO_RANGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                        if let Some(query) = query {
                            gl.begin_query(glow::ANY_SAMPLES_PASSED_CONSERVATIVE, query);
                        }
                        if draw_range != 0 && range.0 <= range.1 && !*NO_RANGE.get_or_init(|| crate::switch("ZAKURO_NO_RANGE", "vertex ranges off")) {
                            let draw: extern "C" fn(u32, u32, u32, i32, u32, *const c_void, i32) = std::mem::transmute(draw_range);
                            draw(glow::TRIANGLES, range.0, range.1, count, kind, index_offset as *const c_void, base_vertex);
                        } else {
                            gl.draw_elements_base_vertex(glow::TRIANGLES, count, kind, index_offset as i32, base_vertex);
                        }
                        if query.is_some() {
                            gl.end_query(glow::ANY_SAMPLES_PASSED_CONSERVATIVE);
                        }
                        drop(called);
                    }
                }
                if self.shadow.is_some() {
                    gl.memory_barrier(glow::ALL_BARRIER_BITS);
                }
            }
            Ok(())
        })
    }
}

#[cfg(feature = "vulkan")]
thread_local! {
    static MIRRORS: std::cell::RefCell<[Option<(glow::Texture, (u32, u32))>; 2]> = const { std::cell::RefCell::new([None, None]) };
}

#[cfg(feature = "vulkan")]
struct ShareFns {
    create_memory: unsafe extern "system" fn(i32, *mut u32),
    delete_memory: unsafe extern "system" fn(i32, *const u32),
    memory_parameter: unsafe extern "system" fn(u32, u32, *const i32),
    import_memory: unsafe extern "system" fn(u32, u64, u32, i32),
    storage: unsafe extern "system" fn(u32, i32, u32, i32, i32, u32, u64),
    gen_semaphores: unsafe extern "system" fn(i32, *mut u32),
    delete_semaphores: unsafe extern "system" fn(i32, *const u32),
    import_semaphore: unsafe extern "system" fn(u32, u32, i32),
    wait: unsafe extern "system" fn(u32, u32, *const u32, u32, *const u32, *const u32),
    signal: unsafe extern "system" fn(u32, u32, *const u32, u32, *const u32, *const u32),
    bytes: unsafe extern "system" fn(u32, *mut u8),
    bytes_at: unsafe extern "system" fn(u32, u32, *mut u8),
}

#[cfg(feature = "vulkan")]
const OPAQUE_FD: u32 = 0x9586;
#[cfg(feature = "vulkan")]
const LAYOUT_GENERAL: u32 = 0x958D;

#[cfg(feature = "vulkan")]
struct SharedScreen {
    texture: glow::Texture,
    memory: u32,
    ready: u32,
    done: u32,
    extent: (u32, u32),
    shown: bool,
}

#[cfg(feature = "vulkan")]
thread_local! {
    static SHARING: std::cell::OnceCell<Option<ShareFns>> = const { std::cell::OnceCell::new() };
    static SCREENS: std::cell::RefCell<[Option<SharedScreen>; 2]> = const { std::cell::RefCell::new([None, None]) };
    static SHARE_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "vulkan")]
unsafe fn share_fns(gl: &glow::Context) -> Result<ShareFns, String> {
    let extensions = gl.supported_extensions();
    if !["GL_EXT_memory_object_fd", "GL_EXT_semaphore_fd"].iter().all(|name| extensions.contains(*name)) {
        return Err("GL has no external memory and semaphores".to_owned());
    }
    let uuids = vk(|vk| Ok::<_, String>(vk.can_share()))?.ok_or("Vulkan has no external memory and semaphores")?;
    let egl = ["libEGL.so.1", "libEGL.so"].iter().find_map(|name| libloading::Library::new(name).ok()).ok_or("no EGL")?;
    let get: unsafe extern "system" fn(*const std::ffi::c_char) -> *const c_void = *egl.get(b"eglGetProcAddress\0").map_err(|e| e.to_string())?;
    std::mem::forget(egl);
    let load = |name: &std::ffi::CStr| {
        let address = get(name.as_ptr());
        (!address.is_null()).then_some(address).ok_or_else(|| format!("no {name:?}"))
    };
    let fns = ShareFns {
        create_memory: std::mem::transmute(load(c"glCreateMemoryObjectsEXT")?),
        delete_memory: std::mem::transmute(load(c"glDeleteMemoryObjectsEXT")?),
        memory_parameter: std::mem::transmute(load(c"glMemoryObjectParameterivEXT")?),
        import_memory: std::mem::transmute(load(c"glImportMemoryFdEXT")?),
        storage: std::mem::transmute(load(c"glTexStorageMem2DEXT")?),
        gen_semaphores: std::mem::transmute(load(c"glGenSemaphoresEXT")?),
        delete_semaphores: std::mem::transmute(load(c"glDeleteSemaphoresEXT")?),
        import_semaphore: std::mem::transmute(load(c"glImportSemaphoreFdEXT")?),
        wait: std::mem::transmute(load(c"glWaitSemaphoreEXT")?),
        signal: std::mem::transmute(load(c"glSignalSemaphoreEXT")?),
        bytes: std::mem::transmute(load(c"glGetUnsignedBytevEXT")?),
        bytes_at: std::mem::transmute(load(c"glGetUnsignedBytei_vEXT")?),
    };
    let mut driver = [0u8; 16];
    (fns.bytes)(0x9598, driver.as_mut_ptr());
    let same_device = (0..gl.get_parameter_i32(0x9596).max(0) as u32).any(|index| {
        let mut device = [0u8; 16];
        (fns.bytes_at)(0x9597, index, device.as_mut_ptr());
        device == uuids.0
    });
    if driver != uuids.1 || !same_device {
        return Err("GL and Vulkan run on different devices or drivers".to_owned());
    }
    Ok(fns)
}

#[cfg(feature = "vulkan")]
unsafe fn shared(gl: &glow::Context, fns: &ShareFns, texture: glow::Texture, slot: usize) -> Result<glow::Texture, String> {
    let extent = vk(|vk| vk.extent(texture))?;
    SCREENS.with_borrow_mut(|screens| {
        if screens[slot].as_ref().is_none_or(|screen| screen.extent != extent) {
            if let Some(old) = screens[slot].take() {
                gl.finish();
                let_go(gl, fns, old);
            }
            while gl.get_error() != glow::NO_ERROR {}
            let texture = gl.create_texture()?;
            let exported = match vk(|vk| vk.share_image(slot, extent)) {
                Ok(exported) => exported,
                Err(error) => {
                    gl.delete_texture(texture);
                    return Err(error);
                }
            };
            let mut memory = 0;
            (fns.create_memory)(1, &mut memory);
            (fns.memory_parameter)(memory, 0x9581, &1);
            (fns.import_memory)(memory, exported.memory.0, OPAQUE_FD, exported.memory.1);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(glow::TEXTURE_2D, 0x9580, 0x9584);
            (fns.storage)(glow::TEXTURE_2D, 1, glow::RGBA8, extent.0 as i32, extent.1 as i32, memory, 0);
            let mut semaphores = [0u32; 2];
            (fns.gen_semaphores)(2, semaphores.as_mut_ptr());
            (fns.import_semaphore)(semaphores[0], OPAQUE_FD, exported.ready);
            (fns.import_semaphore)(semaphores[1], OPAQUE_FD, exported.done);
            let screen = SharedScreen { texture, memory, ready: semaphores[0], done: semaphores[1], extent, shown: false };
            match gl.get_error() {
                glow::NO_ERROR => screens[slot] = Some(screen),
                error => {
                    let_go(gl, fns, screen);
                    return Err(format!("GL could not take in Vulkan's image, 0x{error:X}"));
                }
            }
        }
        let screen = screens[slot].as_mut().expect("made above");
        let (textures, layouts) = ([screen.texture.0.get()], [LAYOUT_GENERAL]);
        if screen.shown {
            (fns.signal)(screen.done, 0, std::ptr::null(), 1, textures.as_ptr(), layouts.as_ptr());
            gl.flush();
        }
        vk(|vk| vk.share(texture, slot, screen.shown))?;
        (fns.wait)(screen.ready, 0, std::ptr::null(), 1, textures.as_ptr(), layouts.as_ptr());
        screen.shown = true;
        Ok(screen.texture)
    })
}

#[cfg(feature = "vulkan")]
unsafe fn let_go(gl: &glow::Context, fns: &ShareFns, screen: SharedScreen) {
    gl.delete_texture(screen.texture);
    (fns.delete_memory)(1, &screen.memory);
    (fns.delete_semaphores)(2, [screen.ready, screen.done].as_ptr());
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
struct BufferFns {
    egl: egl::Egl,
    display: egl::types::EGLDisplay,
    client_buffer: unsafe extern "system" fn(*const c_void) -> *const c_void,
    target_texture: unsafe extern "system" fn(u32, *const c_void),
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
struct BufferScreen {
    texture: glow::Texture,
    image: egl::types::EGLImageKHR,
    extent: (u32, u32),
    shown: bool,
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
thread_local! {
    static BUFFERING: std::cell::OnceCell<Option<BufferFns>> = const { std::cell::OnceCell::new() };
    static BUFFER_SCREENS: std::cell::RefCell<[Option<BufferScreen>; 2]> = const { std::cell::RefCell::new([None, None]) };
    static BUFFERS_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BUFFER_WAITS_ON_CPU: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn buffer_fns() -> Result<BufferFns, String> {
    if !vk(|vk| vk.can_share_buffers()) {
        return Err("Vulkan has no hardware buffers or sync files".to_owned());
    }
    let library = open(&["libEGL.so"])?;
    let get = library.get::<unsafe extern "system" fn(*const std::ffi::c_char) -> *const c_void>(b"eglGetProcAddress\0").map(|get| *get).map_err(|error| error.to_string())?;
    let find = |name: &str| match symbol(&library, name) {
        found if found.is_null() => CString::new(name).map_or(std::ptr::null(), |name| get(name.as_ptr())),
        found => found,
    };
    for name in ["eglCreateImageKHR", "eglDestroyImageKHR", "eglCreateSyncKHR", "eglDestroySyncKHR", "eglWaitSyncKHR", "eglClientWaitSyncKHR", "eglDupNativeFenceFDANDROID", "eglGetNativeClientBufferANDROID", "glEGLImageTargetTexture2DOES"] {
        if find(name).is_null() {
            return Err(format!("no {name}"));
        }
    }
    let loaded = egl::Egl::load_with(find);
    let display = loaded.GetCurrentDisplay();
    let extensions = match loaded.QueryString(display, egl::EXTENSIONS as i32) {
        none if none.is_null() => return Err("no EGL display".to_owned()),
        extensions => std::ffi::CStr::from_ptr(extensions).to_string_lossy().into_owned(),
    };
    if let Some(missing) = ["EGL_ANDROID_image_native_buffer", "EGL_ANDROID_native_fence_sync", "EGL_KHR_wait_sync"].into_iter().find(|name| !extensions.split(' ').any(|has| has == *name)) {
        return Err(format!("EGL has no {missing}"));
    }
    let fns = BufferFns {
        client_buffer: std::mem::transmute::<*const c_void, unsafe extern "system" fn(*const c_void) -> *const c_void>(find("eglGetNativeClientBufferANDROID")),
        target_texture: std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32, *const c_void)>(find("glEGLImageTargetTexture2DOES")),
        egl: loaded,
        display,
    };
    std::mem::forget(library);
    Ok(fns)
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn buffered(gl: &glow::Context, fns: &BufferFns, texture: glow::Texture, slot: usize, extent: (u32, u32)) -> Result<glow::Texture, String> {
    let (egl, display) = (&fns.egl, fns.display);
    BUFFER_SCREENS.with_borrow_mut(|screens| {
        if screens[slot].as_ref().is_none_or(|screen| screen.extent != extent) {
            if let Some(old) = screens[slot].take() {
                gl.finish();
                let_go_buffer(gl, fns, old);
            }
            while gl.get_error() != glow::NO_ERROR {}
            let buffer = vk(|vk| vk.share_buffer(slot, extent))?;
            let client = (fns.client_buffer)(buffer.cast_const());
            if client.is_null() {
                return Err(format!("EGL has no client buffer for Vulkan's hardware buffer, 0x{:X}", egl.GetError()));
            }
            let attributes = [egl::IMAGE_PRESERVED_KHR as i32, egl::TRUE as i32, egl::NONE as i32];
            let image = egl.CreateImageKHR(display, egl::NO_CONTEXT, NATIVE_BUFFER_ANDROID, client as egl::types::EGLClientBuffer, attributes.as_ptr());
            if image.is_null() {
                return Err(format!("EGL could not take in Vulkan's hardware buffer, 0x{:X}", egl.GetError()));
            }
            let texture = match gl.create_texture() {
                Ok(texture) => texture,
                Err(error) => {
                    egl.DestroyImageKHR(display, image);
                    return Err(error);
                }
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            (fns.target_texture)(glow::TEXTURE_2D, image);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            let screen = BufferScreen { texture, image, extent, shown: false };
            match gl.get_error() {
                glow::NO_ERROR => {
                    let agreed = agrees(gl, fns, &screen, slot);
                    screens[slot] = Some(BufferScreen { shown: true, ..screen });
                    agreed?;
                }
                error => {
                    let_go_buffer(gl, fns, screen);
                    return Err(format!("GL could not take in Vulkan's hardware buffer, 0x{error:X}"));
                }
            }
        }
        let screen = screens[slot].as_mut().expect("made above");
        let gl_done = if screen.shown {
            let sync = egl.CreateSyncKHR(display, egl::SYNC_NATIVE_FENCE_ANDROID, [egl::NONE as i32].as_ptr());
            if sync.is_null() {
                return Err(format!("EGL could not make a fence, 0x{:X}", egl.GetError()));
            }
            gl.flush();
            let fd = egl.DupNativeFenceFDANDROID(display, sync);
            egl.DestroySyncKHR(display, sync);
            if fd < 0 {
                gl.finish();
            }
            Some(fd.max(-1))
        } else {
            None
        };
        let ready = vk(|vk| vk.share_through_buffer(texture, slot, gl_done))?;
        wait_for_copy(fns, ready)?;
        screen.shown = true;
        Ok(screen.texture)
    })
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn wait_for_copy(fns: &BufferFns, ready: i32) -> Result<(), String> {
    let (egl, display) = (&fns.egl, fns.display);
    if ready < 0 {
        return Ok(());
    }
    let attributes = [egl::SYNC_NATIVE_FENCE_FD_ANDROID as i32, ready, egl::NONE as i32];
    let sync = egl.CreateSyncKHR(display, egl::SYNC_NATIVE_FENCE_ANDROID, attributes.as_ptr());
    if sync.is_null() {
        libc::close(ready);
        return Err(format!("EGL could not take in Vulkan's sync file, 0x{:X}", egl.GetError()));
    }
    let waited = egl.WaitSyncKHR(display, sync, 0) == egl::TRUE as i32 || {
        if !BUFFER_WAITS_ON_CPU.replace(true) {
            log::warn!("EGL could not wait for Vulkan's copy on the GPU, 0x{:X}, waiting for it here", egl.GetError());
        }
        egl.ClientWaitSyncKHR(display, sync, 0, egl::FOREVER) == egl::CONDITION_SATISFIED as i32
    };
    egl.DestroySyncKHR(display, sync);
    if !waited {
        return Err(format!("EGL could not wait for Vulkan's copy, 0x{:X}", egl.GetError()));
    }
    Ok(())
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn agrees(gl: &glow::Context, fns: &BufferFns, screen: &BufferScreen, slot: usize) -> Result<(), String> {
    let (width, height) = (screen.extent.0, screen.extent.1.min(64));
    let wrote: Vec<u8> = (0..width * height).flat_map(|texel| (texel.wrapping_mul(0x9E37_79B1) | 0xFF00_0000).to_le_bytes()).collect();
    let pattern = vk(|vk| vk.texture(ash::vk::Format::R8G8B8A8_UNORM, screen.extent))?;
    let ready = vk(|vk| vk.upload_to(pattern, 0, 0, (0, 0, width, height), &wrote).and_then(|_| vk.share_through_buffer(pattern, slot, None)));
    vk(|vk| vk.delete_texture(pattern));
    wait_for_copy(fns, ready?)?;
    let framebuffer = gl.create_framebuffer()?;
    let mut read = vec![0u8; wrote.len()];
    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
    gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(screen.texture), 0);
    gl.read_pixels(0, 0, width as i32, height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut read)));
    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
    gl.delete_framebuffer(framebuffer);
    if read == wrote { Ok(()) } else { Err("GL reads a hardware buffer differently from how Vulkan writes it".to_owned()) }
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
const NATIVE_BUFFER_ANDROID: u32 = 0x3140;

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn let_go_buffer(gl: &glow::Context, fns: &BufferFns, screen: BufferScreen) {
    gl.delete_texture(screen.texture);
    fns.egl.DestroyImageKHR(fns.display, screen.image);
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn let_go_buffers(gl: &glow::Context) {
    let Some(fns) = BUFFERING.with(|buffering| buffering.get().and_then(Option::as_ref).map(|fns| fns as *const BufferFns)) else { return };
    gl.finish();
    for (slot, screen) in BUFFER_SCREENS.with_borrow_mut(|screens| screens.each_mut().map(Option::take)).into_iter().enumerate() {
        if let Some(screen) = screen {
            let_go_buffer(gl, &*fns, screen);
        }
        if let Err(error) = vk(|vk| vk.unshare(slot)) {
            log::error!("Vulkan could not let go of a shared screen, {error}");
        }
    }
}

#[cfg(all(feature = "vulkan", target_os = "android"))]
unsafe fn through_buffer(gl: &glow::Context, texture: glow::Texture, slot: usize) -> Option<glow::Texture> {
    if BUFFERS_OFF.get() {
        return None;
    }
    let extent = vk(|vk| vk.extent(texture)).ok()?;
    let fns = BUFFERING.with(|buffering| {
        buffering
            .get_or_init(|| match buffer_fns() {
                Ok(fns) => {
                    log::info!("Vulkan's screens shared with GL through hardware buffers");
                    Some(fns)
                }
                Err(error) => {
                    log::info!("Vulkan's screens not shared through hardware buffers: {error}");
                    None
                }
            })
            .as_ref()
            .map(|fns| fns as *const BufferFns)
    })?;
    match buffered(gl, &*fns, texture, slot, extent) {
        Ok(shown) => Some(shown),
        Err(error) => {
            log::error!("Vulkan could not share a screen through a hardware buffer, reading them back from now on: {error}");
            BUFFERS_OFF.set(true);
            let_go_buffers(gl);
            None
        }
    }
}

#[cfg(feature = "vulkan")]
unsafe fn mirrored(gl: &glow::Context, texture: glow::Texture, slot: usize) -> Option<glow::Texture> {
    #[cfg(target_os = "android")]
    if let Some(shown) = through_buffer(gl, texture, slot) {
        return Some(shown);
    }
    let fns = SHARING.with(|sharing| {
        if SHARE_OFF.get() {
            return None;
        }
        sharing
            .get_or_init(|| match share_fns(gl) {
                Ok(fns) => {
                    log::info!("Vulkan's screens shared with GL");
                    Some(fns)
                }
                Err(error) => {
                    log::info!("Vulkan's screens read back for GL: {error}");
                    None
                }
            })
            .as_ref()
            .map(|fns| fns as *const ShareFns)
    });
    if let Some(fns) = fns {
        match shared(gl, &*fns, texture, slot) {
            Ok(shown) => return Some(shown),
            Err(error) => {
                log::error!("Vulkan could not share a screen with GL, reading them back from now on: {error}");
                SHARE_OFF.set(true);
                gl.finish();
                for (slot, screen) in SCREENS.with_borrow_mut(|screens| screens.each_mut().map(Option::take)).into_iter().enumerate() {
                    if let Some(screen) = screen {
                        let_go(gl, &*fns, screen);
                    }
                    if let Err(error) = vk(|vk| vk.unshare(slot)) {
                        log::error!("Vulkan could not let go of a shared screen, {error}");
                    }
                }
            }
        }
    }
    None
}

#[cfg(feature = "vulkan")]
unsafe fn mirror(gl: &glow::Context, slot: usize, pixels: &[u8], (width, height): (u32, u32)) -> Result<glow::Texture, String> {
    MIRRORS.with_borrow_mut(|mirrors| {
        let mirror = match mirrors[slot] {
            Some((mirror, size)) if size == (width, height) => mirror,
            made => {
                if let Some((old, _)) = made {
                    gl.delete_texture(old);
                }
                let mirror = gl.create_texture()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(mirror));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width as i32, height as i32);
                mirrors[slot] = Some((mirror, (width, height)));
                mirror
            }
        };
        gl.bind_texture(glow::TEXTURE_2D, Some(mirror));
        gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, width as i32, height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(pixels)));
        Ok(mirror)
    })
}

#[cfg(all(feature = "vulkan", not(target_os = "android")))]
struct Plane {
    drawn: glow::Texture,
    shown: glow::Texture,
    extent: (u32, u32),
    held: bool,
    fence: Option<glow::Fence>,
}

#[cfg(all(feature = "vulkan", not(target_os = "android")))]
struct Planes {
    egl: egl::Egl,
    display: egl::types::EGLDisplay,
    target_texture: unsafe extern "system" fn(u32, *const c_void),
    card: std::os::fd::OwnedFd,
    made: Vec<Plane>,
    failed: bool,
}

#[cfg(all(feature = "vulkan", not(target_os = "android")))]
thread_local! {
    static PLANES: std::cell::RefCell<Option<Result<Planes, ()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(feature = "vulkan", not(target_os = "android")))]
impl Planes {
    unsafe fn open() -> Result<Planes, String> {
        if !vk(|vk| vk.can_plane()) {
            return Err("Vulkan takes in no display buffers".to_owned());
        }
        let library = open(&["libEGL.so.1", "libEGL.so"])?;
        let get = library.get::<unsafe extern "system" fn(*const std::ffi::c_char) -> *const c_void>(b"eglGetProcAddress\0").map(|get| *get).map_err(|error| error.to_string())?;
        let find = |name: &str| match symbol(&library, name) {
            found if found.is_null() => CString::new(name).map_or(std::ptr::null(), |name| get(name.as_ptr())),
            found => found,
        };
        let target_texture = find("glEGLImageTargetTexture2DOES");
        if target_texture.is_null() || find("eglCreateImageKHR").is_null() {
            return Err("no EGL images".to_owned());
        }
        let egl = egl::Egl::load_with(find);
        let display = egl.GetCurrentDisplay();
        let extensions = match egl.QueryString(display, egl::EXTENSIONS as i32) {
            none if none.is_null() => return Err("no EGL display".to_owned()),
            extensions => std::ffi::CStr::from_ptr(extensions).to_string_lossy(),
        };
        if !extensions.split(' ').any(|has| has == "EGL_EXT_image_dma_buf_import") {
            return Err("EGL takes in no display buffers".to_owned());
        }
        let card = std::fs::OpenOptions::new().read(true).write(true).open("/dev/dri/card0").map_err(|error| format!("could not open /dev/dri/card0, {error}"))?;
        std::mem::forget(library);
        Ok(Planes { egl, display, target_texture: std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32, *const c_void)>(target_texture), card: card.into(), made: Vec::new(), failed: false })
    }

    unsafe fn make(&self, gl: &glow::Context, extent: (u32, u32)) -> Result<Plane, String> {
        use std::os::fd::{AsRawFd, FromRawFd};
        #[repr(C)]
        #[derive(Default)]
        struct Create {
            height: u32,
            width: u32,
            bits: u32,
            flags: u32,
            handle: u32,
            pitch: u32,
            size: u64,
        }
        #[repr(C)]
        struct Prime {
            handle: u32,
            flags: u32,
            fd: i32,
        }
        let card = self.card.as_raw_fd();
        let mut create = Create { width: extent.0.next_multiple_of(16), height: extent.1, bits: 32, ..Create::default() };
        let failed = |what: &str| format!("could not {what} a display buffer, {}", std::io::Error::last_os_error());
        if libc::ioctl(card, 0xC020_64B2u32 as _, &mut create) != 0 {
            return Err(failed("make"));
        }
        let mut prime = Prime { handle: create.handle, flags: (libc::O_CLOEXEC | libc::O_RDWR) as u32, fd: -1 };
        let shared = libc::ioctl(card, 0xC00C_642Du32 as _, &mut prime) == 0 && prime.fd >= 0;
        let shared = if shared { Ok(std::os::fd::OwnedFd::from_raw_fd(prime.fd)) } else { Err(failed("share")) };
        libc::ioctl(card, 0xC004_64B4u32 as _, &mut create.handle);
        let file = shared?;
        let attributes = [egl::WIDTH as i32, extent.0 as i32, egl::HEIGHT as i32, extent.1 as i32, 0x3271, 0x3432_4241, 0x3272, file.as_raw_fd(), 0x3273, 0, 0x3274, create.pitch as i32, egl::NONE as i32];
        let image = self.egl.CreateImageKHR(self.display, egl::NO_CONTEXT, 0x3270, std::ptr::null(), attributes.as_ptr());
        if image.is_null() {
            return Err(format!("EGL could not take in a display buffer, 0x{:X}", self.egl.GetError()));
        }
        while gl.get_error() != glow::NO_ERROR {}
        let shown = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(shown));
        (self.target_texture)(glow::TEXTURE_2D, image);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
        self.egl.DestroyImageKHR(self.display, image);
        let drawn = match gl.get_error() {
            glow::NO_ERROR => vk(|vk| vk.plane(extent, file, create.pitch)),
            error => Err(format!("GL could not take in a display buffer, 0x{error:X}")),
        };
        match drawn {
            Ok(drawn) => Ok(Plane { drawn, shown, extent, held: false, fence: None }),
            Err(error) => {
                gl.delete_texture(shown);
                Err(error)
            }
        }
    }

    unsafe fn free(&mut self, gl: &glow::Context, extent: (u32, u32)) -> Result<usize, String> {
        for (index, plane) in self.made.iter_mut().enumerate().filter(|(_, plane)| plane.extent == extent && !plane.held) {
            if plane.fence.is_none_or(|fence| gl.get_sync_status(fence) == glow::SIGNALED) {
                if let Some(fence) = plane.fence.take() {
                    gl.delete_sync(fence);
                }
                return Ok(index);
            }
        }
        let plane = self.make(gl, extent)?;
        self.made.push(plane);
        Ok(self.made.len() - 1)
    }
}

#[cfg(feature = "vulkan")]
unsafe fn plane_later(gl: &glow::Context, texture: glow::Texture) -> Option<(vk::Read, usize)> {
    #[cfg(not(target_os = "android"))]
    return PLANES.with_borrow_mut(|planes| {
        let open = planes.get_or_insert_with(|| {
            Planes::open().inspect(|_| log::info!("Vulkan's screens shown from display buffers")).map_err(|error| log::info!("no display buffers for Vulkan's screens: {error}"))
        });
        let shared = open.as_mut().ok().filter(|shared| !shared.failed)?;
        let drawn = vk(|vk| vk.extent(texture)).and_then(|extent| shared.free(gl, extent)).and_then(|index| {
            let read = vk(|vk| vk.draw_plane(texture, shared.made[index].drawn))?;
            shared.made[index].held = true;
            Ok((read, index))
        });
        drawn
            .inspect_err(|error| {
                log::error!("reading Vulkan's screens back from now on: {error}");
                shared.failed = true;
            })
            .ok()
    });
    #[cfg(target_os = "android")]
    {
        let _ = (gl, texture);
        None
    }
}

#[cfg(feature = "vulkan")]
struct Late {
    parts: Vec<Part>,
    reads: Vec<(usize, vk::Read, Option<usize>)>,
    hold: Hold,
    presenting: Arc<std::sync::atomic::AtomicUsize>,
    waiter: std::thread::Thread,
}

#[cfg(feature = "vulkan")]
thread_local! {
    static LATE: std::cell::RefCell<std::collections::VecDeque<Late>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[cfg(feature = "vulkan")]
fn late_done() -> Option<bool> {
    LATE.with_borrow(|late| late.front().map(|late| late.reads.iter().all(|(_, read, _)| vk::read_done(read))))
}

#[cfg(feature = "vulkan")]
fn show_late(gl: GlRef) {
    while late_done() == Some(true) {
        let Some(mut late) = LATE.with_borrow_mut(|late| late.pop_front()) else { return };
        #[cfg(not(target_os = "android"))]
        let mut planes = Vec::new();
        for (index, read, plane) in late.reads.drain(..) {
            let Some(Part::Surface { texture, top, .. }) = late.parts.get_mut(index) else { continue };
            #[cfg(not(target_os = "android"))]
            if let Some(plane) = plane {
                planes.push(plane);
                *texture = PLANES.with_borrow(|open| open.as_ref().and_then(|open| open.as_ref().ok()).expect("made before").made[plane].shown);
                continue;
            }
            match vk::read_back(read, |pixels, size| unsafe { mirror(&gl, !*top as usize, pixels, size) }) {
                Ok(mirror) => *texture = mirror,
                Err(error) => log::error!("Vulkan could not show a screen, {error}"),
            }
        }
        show_counted(gl, late.parts, late.hold, &late.presenting, &late.waiter);
        #[cfg(not(target_os = "android"))]
        PLANES.with_borrow_mut(|open| {
            let Some(Ok(open)) = open else { return };
            for plane in planes {
                open.made[plane].held = false;
                open.made[plane].fence = unsafe { gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) }.ok();
            }
        });
    }
}

fn show_counted(gl: GlRef, parts: Vec<Part>, hold: Hold, presenting: &std::sync::atomic::AtomicUsize, waiter: &std::thread::Thread) {
    let flip_after = if presenting.load(std::sync::atomic::Ordering::Acquire) >= 2 { 1 } else { hold.ticks_since_last.min(2) };
    match show(gl, parts, hold, flip_after) {
        Ok(()) => {
            SHOWN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        Err(error) => log::error!("could not show the screens, {error}"),
    }
    presenting.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    waiter.unpark();
    finish_showing();
}

fn next_job(receiver: &std::sync::mpsc::Receiver<(bool, Job)>, gl: GlRef) -> Option<(bool, Job)> {
    #[cfg(feature = "vulkan")]
    if vulkan() {
        loop {
            show_late(gl);
            if late_done().is_none() {
                break;
            }
            match receiver.recv_timeout(std::time::Duration::from_millis(1)) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                job => return job.ok(),
            }
        }
    }
    let _ = gl;
    receiver.recv().ok()
}

#[derive(Clone, Copy)]
struct GlRef(*const glow::Context);

// SAFETY: the context is only ever used on the GL thread, which every holder hands its work to
unsafe impl Send for GlRef {}

impl std::ops::Deref for GlRef {
    type Target = glow::Context;

    fn deref(&self) -> &glow::Context {
        unsafe { &*self.0 }
    }
}

#[derive(Default)]
struct Occlusion {
    meshes: rustc_hash::FxHashMap<u64, Copies>,
    free: Vec<glow::Query>,
}

#[derive(Default)]
struct Copies {
    picture: u64,
    drawn: usize,
    counts: [usize; 2],
    copies: Vec<Hidden>,
}

#[derive(Default)]
struct Hidden {
    query: Option<(glow::Query, u64)>,
    until: u64,
    hidden_at: Option<std::time::Instant>,
    next: u64,
}

static CULLED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

const HIDDEN_PICTURES: u64 = 8;
const HIDDEN_TIME: std::time::Duration = std::time::Duration::from_millis(50);
const BACK_PICTURES: u64 = 32;
const SEEN_PICTURES: u64 = 4;

impl Occlusion {
    unsafe fn check(&mut self, gl: &glow::Context, key: u64, picture: u64) -> (bool, Option<glow::Query>) {
        let Occlusion { meshes, free } = self;
        if meshes.len() > 8192 {
            meshes.retain(|_, mesh| {
                let recent = mesh.picture + HIDDEN_PICTURES >= picture;
                if !recent {
                    free.extend(mesh.copies.drain(..).filter_map(|copy| copy.query.map(|(query, _)| query)));
                }
                recent
            });
        }
        let copies = meshes.entry(key).or_default();
        if copies.picture != picture {
            copies.counts = [copies.drawn, copies.counts[0]];
            (copies.picture, copies.drawn) = (picture, 0);
        }
        let index = copies.drawn;
        copies.drawn += 1;
        if copies.copies.len() <= index {
            copies.copies.resize_with(index + 1, Hidden::default);
        }
        let stable = copies.counts[0] == copies.counts[1] && copies.drawn <= copies.counts[0];
        let mesh = &mut copies.copies[index];
        if !stable {
            mesh.until = 0;
            free.extend(mesh.query.take().map(|(query, _)| query));
            return (true, None);
        }
        unsafe {
            if let Some((query, tried)) = mesh.query {
                if picture > tried && gl.get_query_parameter_u32(query, glow::QUERY_RESULT_AVAILABLE) != 0 {
                    if gl.get_query_parameter_u32(query, glow::QUERY_RESULT) == 0 {
                        (mesh.until, mesh.hidden_at) = (tried + HIDDEN_PICTURES, Some(std::time::Instant::now()));
                    } else {
                        mesh.next = picture + if mesh.hidden_at.take().is_some() { BACK_PICTURES } else { SEEN_PICTURES };
                    }
                    free.push(query);
                    mesh.query = None;
                }
            }
            CULLED[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if picture < mesh.until && mesh.hidden_at.is_some_and(|at| at.elapsed() < HIDDEN_TIME) {
                CULLED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return (false, None);
            }
            if mesh.query.is_some() || picture < mesh.next {
                return (true, None);
            }
            let Some(query) = free.pop().or_else(|| gl.create_query().ok()) else { return (true, None) };
            mesh.query = Some((query, picture));
            (true, Some(query))
        }
    }
}

struct Local {
    cache: Cached,
    disturbed: bool,
    uniforms: Ring,
    shading: Ring,
    inputs: Ring,
    indices: Ring,
    vertices: Ring,
    resident: Resident,
    occlusion: Occlusion,
    tables: Ring,
    tables_at: Option<usize>,
    table_sets: rustc_hash::FxHashMap<u64, (u64, usize)>,
    clears: Vec<Clear>,
}

struct Clear {
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
    kind: Kind,
    pixel: Vec<u8>,
}

thread_local! {
    static GL_CONTEXT: std::cell::Cell<Option<&'static glow::Context>> = const { std::cell::Cell::new(None) };
}

unsafe fn clear_bound(gl: &glow::Context, kind: Kind, pixel: &[u8]) {
    gl.disable(glow::SCISSOR_TEST);
    match kind {
        Kind::Color(format) => {
            gl.color_mask(true, true, true, true);
            let rgba = format.decode(pixel).map(|c| c as f32 / 255.0);
            gl.clear_buffer_f32_slice(glow::COLOR, 0, &rgba);
        }
        Kind::Depth(sample) => {
            let (depth, stencil) = match sample {
                2 => (((u16::from_le_bytes([pixel[0], pixel[1]]) as u64 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32, 0),
                3 => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), 0),
                _ => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), pixel[3] as i32),
            };
            gl.depth_mask(true);
            gl.stencil_mask(0xFF);
            gl.clear_buffer_depth_stencil(glow::DEPTH_STENCIL, 0, depth as f32 / 16_777_215.0, stencil);
        }
    }
}

struct SimGpu {
    factor: f64,
    counted: u64,
    checked: std::time::Instant,
    free_at: std::time::Instant,
    previous: Option<std::time::Instant>,
    busy: f64,
    since: std::time::Instant,
}

thread_local! {
    static SIM_GPU: std::cell::RefCell<Option<SimGpu>> = const { std::cell::RefCell::new(None) };
}

fn sim_factor() -> Option<f64> {
    static FACTOR: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    *FACTOR.get_or_init(|| std::env::var("ZAKURO_SIM_GPU").ok().and_then(|factor| factor.parse().ok()))
}

fn sim_gpu_time() -> u64 {
    let Ok(entries) = std::fs::read_dir("/proc/self/fdinfo") else { return 0 };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .map(|text| text.lines().filter(|line| line.starts_with("drm-engine-")).filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok()).sum::<u64>())
        .max()
        .unwrap_or(0)
}

fn sim_finish(gl: &glow::Context) -> Option<std::time::Instant> {
    let factor = sim_factor()?;
    SIM_GPU.with(|sim| {
        let mut sim = sim.borrow_mut();
        let now = std::time::Instant::now();
        let sim = sim.get_or_insert_with(|| SimGpu { factor, counted: sim_gpu_time(), checked: now, free_at: now, previous: None, busy: 0.0, since: now });
        unsafe { gl.finish() };
        let counted = sim_gpu_time();
        let modelled = counted.saturating_sub(sim.counted) as f64 * 1e-9 * sim.factor;
        sim.free_at = sim.free_at.max(sim.checked) + std::time::Duration::from_secs_f64(modelled);
        (sim.counted, sim.checked) = (counted, now);
        sim.busy += modelled;
        Some(sim.free_at)
    })
}

fn sim_present(gl: &glow::Context) {
    let Some(done) = sim_finish(gl) else { return };
    SIM_GPU.with(|sim| {
        let mut sim = sim.borrow_mut();
        let Some(sim) = sim.as_mut() else { return };
        if let Some(previous) = sim.previous.replace(done) {
            std::thread::sleep(previous.saturating_duration_since(std::time::Instant::now()));
        }
        let elapsed = sim.since.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            log::info!("sim gpu load {:.0}%", sim.busy / elapsed * 100.0);
            (sim.busy, sim.since) = (0.0, std::time::Instant::now());
        }
    });
}

fn sim_wait(gl: &glow::Context) {
    if let Some(done) = sim_finish(gl) {
        std::thread::sleep(done.saturating_duration_since(std::time::Instant::now()));
    }
}

fn make_program(gl: &glow::Context, vertex: &str, fragment: &str, cached: Option<&std::path::Path>) -> Result<glow::Program, String> {
    #[cfg(feature = "vulkan")]
    if vulkan() {
        return vk(|vk| vk.program(vertex, fragment));
    }
    build_program(gl, vertex, fragment, cached)
}

unsafe fn delete_texture(gl: &glow::Context, texture: glow::Texture) {
    #[cfg(feature = "vulkan")]
    if vulkan() {
        return vk(|vk| vk.delete_texture(texture));
    }
    unsafe { gl.delete_texture(texture) }
}

unsafe fn delete_framebuffer(gl: &glow::Context, framebuffer: glow::Framebuffer) {
    #[cfg(feature = "vulkan")]
    if vulkan() {
        return vk(|vk| vk.delete_framebuffer(framebuffer));
    }
    unsafe { gl.delete_framebuffer(framebuffer) }
}

fn flush_clears(only: Option<glow::Texture>) {
    #[cfg(feature = "vulkan")]
    if vulkan() {
        vk(|vk| vk.apply_clears(only));
        return;
    }
    let Some(gl) = GL_CONTEXT.get() else { return };
    LOCAL.with(|local| {
        let Ok(mut local) = local.try_borrow_mut() else { return };
        let Some(local) = local.as_mut() else { return };
        let mut i = 0;
        while i < local.clears.len() {
            if only.is_some_and(|texture| local.clears[i].texture != texture) {
                i += 1;
                continue;
            }
            let clear = local.clears.swap_remove(i);
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(clear.framebuffer));
                clear_bound(gl, clear.kind, &clear.pixel);
            }
            local.disturbed = true;
        }
    });
}

thread_local! {
    static LOCAL: std::cell::RefCell<Option<Local>> = const { std::cell::RefCell::new(None) };
}

fn local<R>(f: impl FnOnce(&mut Local) -> R) -> R {
    LOCAL.with(|local| f(local.borrow_mut().as_mut().expect("the GL thread's state is set up")))
}

fn disturb() {
    LOCAL.with(|local| {
        if let Some(local) = local.borrow_mut().as_mut() {
            local.disturbed = true;
        }
    });
}

type Job = Box<dyn FnOnce() + Send>;

type VertexProgram = (u64, u32, [u32; SEMANTICS]);

const SWITCH_SETS: u8 = 8;

fn switches_kept() -> bool {
    static KEPT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KEPT.get_or_init(|| {
        let kept = match std::env::var("ZAKURO_SWITCHES_KEPT").as_deref() {
            Ok("0") => false,
            Ok(_) => true,
            Err(_) => programs::RENDERER.get().is_some_and(|renderer| renderer.contains("Panfrost")),
        };
        if kept {
            log::info!("switch: vertex programs keep their on/off uniforms, ZAKURO_SWITCHES_KEPT");
        }
        kept
    })
}

struct AssertSend<T>(T);

// SAFETY: only used for work the sending thread waits on, so nothing it holds is touched from two threads at once
unsafe impl<T> Send for AssertSend<T> {}

struct Worker {
    jobs: std::sync::mpsc::Sender<(bool, Job)>,
    thread: ThreadId,
    held: std::sync::Mutex<Vec<Held>>,
}

enum Held {
    Draw(DrawJob, GlRef),
    Job(Job),
}

static DRAWN: Pool<Held> = Pool::new();

fn mergeable(a: &DrawJob, b: &DrawJob) -> bool {
    let (
        Submit::Shaded { viewport, cull, uniforms_hash, attributes: Attributes::Resident { arrays, slots, streamed: 0 }, count, .. },
        Submit::Shaded { viewport: other_viewport, cull: other_cull, uniforms_hash: other_hash, attributes: Attributes::Resident { arrays: other_arrays, slots: other_slots, streamed: 0 }, count: other_count, .. },
    ) = (&a.geometry, &b.geometry)
    else {
        return false;
    };
    a.occlusion.is_none()
        && b.occlusion.is_none()
        && b.tables.is_none()
        && *count > 0
        && *other_count > 0
        && (a.framebuffer, a.program, a.depth_range.0.to_bits(), a.depth_range.1.to_bits(), a.scissor, a.color_mask, a.blend, a.depth, a.depth_mask, a.stencil)
            == (b.framebuffer, b.program, b.depth_range.0.to_bits(), b.depth_range.1.to_bits(), b.scissor, b.color_mask, b.blend, b.depth, b.depth_mask, b.stencil)
        && (a.bound, a.cube, a.vertex_array, a.shaded_array, a.targets, a.sources, a.shadow) == (b.bound, b.cube, b.vertex_array, b.shaded_array, b.targets, b.sources, b.shadow)
        && (viewport, cull) == (other_viewport, other_cull)
        && a.uniforms_hash == b.uniforms_hash
        && uniforms_hash == other_hash
        && arrays.len() == other_arrays.len()
        && slots == other_slots
}

fn merging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = match std::env::var("ZAKURO_MERGE_DRAWS").as_deref() {
            Ok("0") => false,
            Ok(_) => true,
            Err(_) => programs::RENDERER.get().is_some_and(|renderer| renderer.contains("Mali")),
        };
        if on {
            log::info!("switch: draws alike merged into one, ZAKURO_MERGE_DRAWS");
        }
        on
    })
}

const MERGED_BYTES: usize = 128 << 10;

fn array_strides(slots: &[(usize, Attribute)], arrays: usize) -> Option<Vec<usize>> {
    let mut strides = vec![0; arrays];
    for (array, attribute) in slots {
        if let Attribute::Array { offset, ty, count, stride } = *attribute {
            let size = [1, 1, 2, 4][(ty & 3) as usize] * count as usize;
            if stride == 0 || offset + size > stride as usize || (strides[*array] != 0 && strides[*array] != stride as usize) {
                return None;
            }
            strides[*array] = stride as usize;
        }
    }
    Some(strides)
}

fn draws_and_alike(held: &[Held]) -> (usize, usize) {
    let draws = held.iter().filter(|held| matches!(held, Held::Draw(..))).count();
    let alike = held.windows(2).filter(|pair| matches!(pair, [Held::Draw(last, _), Held::Draw(next, _)] if mergeable(last, next))).count();
    (draws, alike)
}

fn counts_draws() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch("ZAKURO_DRAWN_TRANSFERS", "draws counted, unscaled display transfers drawn on Mali with OpenGL ES"))
}

fn drawing_transfers() -> bool {
    counts_draws() && programs::RENDERER.get().is_some_and(|renderer| renderer.contains("Mali"))
}

fn merge_runs(held: &mut Vec<Held>) {
    if counts_draws() {
        let (draws, alike) = draws_and_alike(held);
        DrawCounts::add(&DRAW_COUNTS.draws, draws);
        DrawCounts::add(&DRAW_COUNTS.alike, alike);
    }
    if merging() {
        merge_alike(held);
    }
}

fn merge_alike(held: &mut Vec<Held>) {
    let mut at = 0;
    while at < held.len() {
        let Some(Held::Draw(first, gl)) = held.get(at) else {
            at += 1;
            continue;
        };
        if !matches!(held.get(at + 1), Some(Held::Draw(next, _)) if mergeable(first, next)) {
            at += 1;
            continue;
        }
        let (gl, strides) = match &first.geometry {
            Submit::Shaded { attributes: Attributes::Resident { arrays, slots, .. }, .. } => (*gl, array_strides(slots, arrays.len())),
            _ => (*gl, None),
        };
        let Some(strides) = strides else {
            at += 1;
            continue;
        };
        let size = |job: &DrawJob| match &job.geometry {
            Submit::Shaded { count, range, .. } => (range.1 as usize + 1) * strides.iter().sum::<usize>() + *count as usize * 4,
            _ => usize::MAX,
        };
        let mut total = size(first);
        let mut end = at + 1;
        while let (Some(Held::Draw(first, _)), Some(Held::Draw(next, _))) = (held.get(at), held.get(end)) {
            total = total.saturating_add(size(next));
            if total > MERGED_BYTES || !mergeable(first, next) {
                break;
            }
            end += 1;
        }
        if end - at >= 2 {
            let run: Vec<DrawJob> = held
                .drain(at..end)
                .filter_map(|held| match held {
                    Held::Draw(job, _) => Some(job),
                    Held::Job(_) => None,
                })
                .collect();
            held.insert(at, Held::Draw(merge(run, &strides), gl));
        }
        at += 1;
    }
}

fn merge(mut jobs: Vec<DrawJob>, strides: &[usize]) -> DrawJob {
    let (bytes, starts, packed, count, vertices) = {
        let meshes: Vec<(&[Arc<[u8]>], &[u8], i32, u32)> = jobs
            .iter()
            .filter_map(|job| match &job.geometry {
                Submit::Shaded { attributes: Attributes::Resident { arrays, .. }, indices, count, range, resident_indices, .. } => Some((&arrays[..], resident_indices.as_deref().unwrap_or(indices), *count, range.1 + 1)),
                _ => None,
            })
            .collect();
        let vertices: usize = meshes.iter().map(|mesh| mesh.3 as usize).sum();
        let mut starts = Vec::with_capacity(strides.len());
        let mut size = 0usize;
        for &stride in strides {
            size = size.next_multiple_of(16);
            starts.push(size);
            size += vertices * stride;
        }
        let mut bytes = BYTES.take(size.max(16));
        bytes.resize(size.max(16), 0);
        let wide = vertices > 0x1_0000;
        let mut packed = BYTES.take(meshes.iter().map(|mesh| mesh.2 as usize).sum::<usize>() * if wide { 4 } else { 2 });
        let mut base = 0;
        for &(arrays, mesh_indices, count, used) in &meshes {
            let used = used as usize;
            for (index, array) in arrays.iter().enumerate() {
                let stride = strides[index];
                let length = array.len().min(used * stride);
                let at = starts[index] + base * stride;
                bytes[at..at + length].copy_from_slice(&array[..length]);
            }
            let mut put = |index: u32| match wide {
                false => packed.extend_from_slice(&(index as u16).to_le_bytes()),
                true => packed.extend_from_slice(&index.to_le_bytes()),
            };
            if mesh_indices.len() == count as usize * 2 {
                mesh_indices.as_chunks::<2>().0.iter().for_each(|pair| put(u16::from_le_bytes(*pair) as u32 + base as u32));
            } else {
                mesh_indices.as_chunks::<4>().0.iter().for_each(|quad| put(u32::from_le_bytes(*quad) + base as u32));
            }
            base += used;
        }
        let count = packed.len() / if wide { 4 } else { 2 };
        (bytes, starts, packed, count as i32, vertices)
    };
    let mut merged = jobs.swap_remove(0);
    for job in jobs {
        if let Submit::Shaded { uniforms, attributes: Attributes::Resident { arrays, slots, .. }, indices, .. } = job.geometry {
            SHARED.give(uniforms);
            ARRAYS.give(arrays);
            SLOTS.give(slots);
            BYTES.give(indices);
        }
        SHARED.give(job.uniforms);
    }
    if let Submit::Shaded { attributes, indices, count: merged_count, range, resident_indices, .. } = &mut merged.geometry {
        if let Attributes::Resident { arrays, slots, .. } = std::mem::replace(attributes, Attributes::Packed { bytes: Vec::new(), stride: 0 }) {
            let fetched = slots
                .iter()
                .map(|(array, attribute)| match *attribute {
                    Attribute::Array { offset, ty, count, stride } => Attribute::Array { offset: starts[*array] + offset, ty, count, stride },
                    Attribute::Constant(value) => Attribute::Constant(value),
                })
                .collect();
            *attributes = Attributes::Fetched { bytes, slots: fetched };
            ARRAYS.give(arrays);
            SLOTS.give(slots);
        }
        BYTES.give(std::mem::replace(indices, packed));
        *merged_count = count;
        *range = (range.0, vertices as u32 - 1);
        *resident_indices = None;
    }
    merged
}

impl Worker {
    fn start() -> Result<(Worker, GlRef, Option<Compiler>), String> {
        let (jobs, receiver) = std::sync::mpsc::channel::<(bool, Job)>();
        let (ready, made) = std::sync::mpsc::channel();
        let handle = thread::Builder::new()
            .name("gles".into())
            .spawn(move || match Egl::new_with_panel() {
                Ok((egl, gl, output)) => {
                    let egl: &'static Egl = Box::leak(Box::new(egl));
                    let output = match output {
                        Some(output) => Some(output),
                        None if std::env::var_os("ZAKURO_PANEL_SHOT").is_some() => unsafe {
                            let image = gl.create_renderbuffer().expect("a renderbuffer for the panel");
                            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(image));
                            let (width, height) = offscreen_size();
                            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width, height);
                            let framebuffer = gl.create_framebuffer().expect("a framebuffer for the panel");
                            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(image));
                            Some(Output::Offscreen(framebuffer))
                        },
                        None => None,
                    };
                    if let Some(output) = output {
                        let ((width, height), turn) = panel_shape(&output);
                        set_layout(if turn.is_some_and(|turn| turn != 2) { (height, width) } else { (width, height) });
                        PANEL.with(|screen| *screen.borrow_mut() = Some(Panel { egl, output, program: None, textures: [None, None], empty: None, linear: None, overlay: None, overlay_textures: HashMap::new(), between: Between::default(), canvas: None, second: None, filter: None, pictures: Default::default() }));
                    }
                    let _ = programs::RENDERER.set(unsafe { format!("{} ({})", gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION)) });
                    let gl: &'static glow::Context = Box::leak(Box::new(gl));
                    GL_CONTEXT.set(Some(gl));
                    SHARE_GROUP.set(egl as *const Egl as usize);
                    let _ = ready.send(Ok((GlRef(gl), Compiler::start(egl))));
                    while let Some((keeps_clears, job)) = next_job(&receiver, GlRef(gl)) {
                        if !keeps_clears {
                            flush_clears(None);
                        }
                        job();
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|error| error.to_string())?;
        let (gl, compiler) = made.recv().map_err(|_| "the GL thread stopped".to_owned())??;
        Ok((Worker { jobs, thread: handle.thread().id(), held: Default::default() }, gl, compiler))
    }

    fn here(&self) -> bool {
        thread::current().id() == self.thread
    }

    fn post_keeping(&self, job: impl FnOnce() + Send + 'static) {
        if self.here() {
            job();
            return;
        }
        let held = self.held.lock().unwrap();
        if held.is_empty() {
            drop(held);
            self.jobs.send((true, Box::new(job))).expect("the GL thread stopped");
        } else {
            self.hold(held, Held::Job(Box::new(job)));
        }
    }

    fn post_now(&self, job: impl FnOnce() + Send + 'static) {
        if self.here() {
            job();
        } else {
            self.flush();
            self.jobs.send((true, Box::new(job))).expect("the GL thread stopped");
        }
    }

    fn post_draw(&self, job: DrawJob, gl: GlRef) {
        if self.here() {
            job.submit_logged(gl);
            return;
        }
        self.hold(self.held.lock().unwrap(), Held::Draw(job, gl));
    }

    fn hold(&self, mut held: std::sync::MutexGuard<Vec<Held>>, item: Held) {
        if held.capacity() == 0 {
            *held = DRAWN.take(16);
        }
        held.push(item);
        let running = || matches!(&held[held.len() - 2..], [Held::Draw(last, _), Held::Draw(next, _)] if mergeable(last, next));
        if held.len() >= 64 || held.len() >= 16 && !(merging() && running()) {
            let draws = std::mem::take(&mut *held);
            drop(held);
            self.send_draws(draws);
        }
    }

    fn flush(&self) {
        let draws = std::mem::take(&mut *self.held.lock().unwrap());
        if !draws.is_empty() {
            self.send_draws(draws);
        }
    }

    fn send_draws(&self, mut draws: Vec<Held>) {
        merge_runs(&mut draws);
        self.jobs
            .send((
                true,
                Box::new(move || {
                    draws.drain(..).for_each(|held| match held {
                        Held::Draw(draw, gl) => draw.submit_logged(gl),
                        Held::Job(job) => job(),
                    });
                    DRAWN.give(draws);
                }),
            ))
            .expect("the GL thread stopped");
    }

    fn run<R>(&self, job: impl FnOnce() -> R) -> R {
        self.run_with(false, job)
    }

    fn run_keeping<R>(&self, job: impl FnOnce() -> R) -> R {
        self.run_with(true, job)
    }

    fn run_with<R>(&self, keeps_clears: bool, job: impl FnOnce() -> R) -> R {
        if self.here() {
            if !keeps_clears {
                flush_clears(None);
            }
            return job();
        }
        let (done, result) = std::sync::mpsc::sync_channel(1);
        let job = AssertSend(job);
        let wrapped: Box<dyn FnOnce() + '_> = Box::new(move || {
            let job = job;
            let _ = done.send(AssertSend((job.0)()));
        });
        let wrapped: Job = unsafe { std::mem::transmute::<Box<dyn FnOnce() + '_>, Box<dyn FnOnce() + Send + 'static>>(wrapped) };
        let _timed = timed(20);
        self.flush();
        self.jobs.send((keeps_clears, wrapped)).expect("the GL thread stopped");
        result.recv().expect("the GL thread stopped").0
    }
}

struct MidPicture {
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
    size: (i32, i32),
    addr: u32,
    version: Option<u64>,
}

pub struct Gles {
    mids: [Option<MidPicture>; 2],
    mid_next: usize,
    gl: GlRef,
    worker: Arc<Worker>,
    presenting: Arc<std::sync::atomic::AtomicUsize>,
    name: String,
    programs: rustc_hash::FxHashMap<ProgramKey, glow::Program>,
    compiler: Option<Compiler>,
    shades: bool,
    translated: rustc_hash::FxHashMap<(VertexProgram, Option<u16>), Option<u64>>,
    switch_variants: rustc_hash::FxHashMap<VertexProgram, u8>,
    spirv_ready: rustc_hash::FxHashSet<ProgramKey>,
    vertex_sources: HashMap<u64, String>,
    vertex_inputs: HashMap<u64, (VertexProgram, Option<u64>, Option<u16>)>,
    inputs: HashMap<ProgramKey, String>,
    shaded_array: glow::VertexArray,
    generic: bool,
    vertex_array: glow::VertexArray,
    tables: Option<(u64, u64, u64)>,
    tables_due: Option<(u64, Arc<[u8]>)>,
    table_hashes: [(u64, u64); 24],
    table_sets: rustc_hash::FxHashMap<[u64; 26], (u64, Arc<[u8]>)>,
    table_set_ids: u64,
    texture_names: Vec<glow::Texture>,
    names_coming: Option<std::sync::mpsc::Receiver<Vec<glow::Texture>>>,
    framebuffer_names: Vec<glow::Framebuffer>,
    framebuffers_coming: Option<std::sync::mpsc::Receiver<Vec<glow::Framebuffer>>>,
    sampler_names: Vec<glow::Sampler>,
    samplers_coming: Option<std::sync::mpsc::Receiver<Vec<glow::Sampler>>>,
    surfaces: Vec<Surface>,
    framebuffers: rustc_hash::FxHashMap<(Option<usize>, Option<usize>), glow::Framebuffer>,
    textures: rustc_hash::FxHashMap<usize, Texture>,
    replaced: rustc_hash::FxHashMap<u64, glow::Texture>,
        samplers: rustc_hash::FxHashMap<(bool, Wrap, Wrap, Lod, bool), glow::Sampler>,
    blank: glow::Texture,
    transfer: Option<glow::Program>,
    transfer_one: Option<glow::Program>,
    draws_transfers: bool,
    transfer_drawer: Option<(glow::Program, glow::VertexArray)>,
    reinterpreter: Option<glow::Program>,
    fragment: Option<((u64, u32, [bool; 3], bool, bool, u64), Arc<[u32]>, glow::Program, u64)>,
    vertex_words: Option<(Arc<[u32]>, u64)>,
    upright: Option<glow::Program>,
    packers: Option<(glow::Program, glow::Program, glow::VertexArray)>,
    copiers: Option<([glow::Program; 3], glow::VertexArray)>,
    copies: rustc_hash::FxHashMap<DrawnTexture, (glow::Texture, glow::Framebuffer)>,
    copied: rustc_hash::FxHashMap<DrawnTexture, (glow::Texture, u64, u32)>,
    over_drawing: rustc_hash::FxHashMap<DrawnTexture, Vec<u8>>,
    flushes: u64,
    retire_at: u64,
    program_used: rustc_hash::FxHashMap<glow::Program, u64>,
    stamped: Option<(glow::Program, u64)>,
    room_made: Option<u64>,
    room_left: u64,
    room_wait: u64,
    // driver bug: Mali-G31 r13p0 fails every link past a few hundred live programs
    program_cap: usize,
    retried: rustc_hash::FxHashSet<ProgramKey>,
    crashed: rustc_hash::FxHashSet<u64>,
    fingerprints: (rustc_hash::FxHashMap<ProgramKey, u64>, rustc_hash::FxHashMap<glow::Program, u64>),
    pictures: u64,
    warned_logic_op: bool,
    preloading: bool,
    precaching: bool,
    noted: rustc_hash::FxHashSet<ProgramKey>,
    precached: HashMap<ProgramKey, String>,
    precache_stamp: Option<std::path::PathBuf>,
    precache: Option<Precache>,
    lines: rustc_hash::FxHashMap<ProgramKey, u64>,
    #[cfg(feature = "vulkan")]
    kept_pipelines: Option<(Vec<(ProgramKey, Option<String>)>, usize, std::time::Instant)>,
    quarters: u32,
    set_quarters: u32,
    largest: u32,
    natives: rustc_hash::FxHashMap<(bool, u32, u32), (glow::Texture, glow::Framebuffer)>,
}

impl Gles {
    pub fn new() -> Result<Gles, String> {
        let made = Worker::start().and_then(|(worker, gl, compiler)| {
            let worker = Arc::new(worker);
            let on = worker.clone();
            on.run(move || Self::made(worker, gl, compiler))
        });
        #[cfg(test)]
        if let Err(error) = &made {
            crate::skipped(format_args!("no OpenGL ES here: {error}"));
        }
        made
    }

    fn made(worker: Arc<Worker>, gl: GlRef, compiler: Option<Compiler>) -> Result<Gles, String> {
        unsafe {
            let name = format!("{} ({})", gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION));
            if RENDERER_NAME.set(name.clone()).is_ok() && !vulkan() {
                let _ = std::thread::Builder::new().name("saved programs".into()).spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    trim_cache();
                });
            }
            let vertex_array = gl.create_vertex_array()?;
            let vertices = Ring::new(&gl, glow::ARRAY_BUFFER, 8 << 20, VERTEX_SIZE)?;
            gl.bind_vertex_array(Some(vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertices.buffer));
            for location in 0..6 {
                gl.enable_vertex_attrib_array(location);
                gl.vertex_attrib_pointer_f32(location, 4, glow::FLOAT, false, VERTEX_SIZE as i32, (location * 16) as i32);
            }
            let align = gl.get_parameter_i32(glow::UNIFORM_BUFFER_OFFSET_ALIGNMENT).max(16) as usize;
            let mut viewport = [0; 2];
            gl.get_parameter_i32_slice(glow::MAX_VIEWPORT_DIMS, &mut viewport);
            let largest = [gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE), gl.get_parameter_i32(glow::MAX_RENDERBUFFER_SIZE), viewport[0], viewport[1]];
            let largest = largest.into_iter().min().unwrap_or(0).max(0) as u32;
            let uniforms = Ring::new(&gl, glow::UNIFORM_BUFFER, 2 << 20, align)?;
            let shading = Ring::new(&gl, glow::UNIFORM_BUFFER, 2 << 20, align)?;
            let inputs = Ring::new(&gl, glow::ARRAY_BUFFER, 8 << 20, 16)?;
            let shaded_array = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(shaded_array));
            let indices = Ring::new(&gl, glow::ELEMENT_ARRAY_BUFFER, 2 << 20, 4)?;
            gl.bind_vertex_array(None);
            let shades = !crate::switch("ZAKURO_CPU_SHADERS", "vertices shaded on the CPU") && gl.get_parameter_i32(glow::MAX_VERTEX_ATTRIBS) >= 16;
            let storage_align = gl.get_parameter_i32(glow::SHADER_STORAGE_BUFFER_OFFSET_ALIGNMENT).max(16) as usize;
            let tables = Ring::new(&gl, glow::SHADER_STORAGE_BUFFER, 8 << 20, storage_align)?;
            gl.bind_buffer_range(glow::SHADER_STORAGE_BUFFER, 4, Some(tables.buffer), 0, TABLES_SIZE as i32);
            #[cfg(feature = "vulkan")]
            let chosen = match CHOOSE.get() {
                Some(choose) => choose(&name),
                None => std::env::var_os("ZAKURO_VULKAN").map(|_| std::env::var_os("ZAKURO_VULKAN_DRIVER").map(Into::into)),
            };
            #[cfg(feature = "vulkan")]
            if let Some(driver) = chosen {
                let _ = crate::raster::vulkan::DRIVER.set(driver);
                if let Err(error) = vk::start() {
                    log::error!("Vulkan did not start, drawing through OpenGL ES: {error}");
                    VULKAN_NOTE.set(Some("Vulkan failed to start, using OpenGL ES")).ok();
                }
            }
            #[cfg(feature = "vulkan")]
            let largest = if vulkan() { vk(|vk| vk.largest()) } else { largest };
            let blank = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(blank));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, 1, 1);
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&[0, 0, 0, 255])));
            #[cfg(feature = "vulkan")]
            let blank = match vulkan() {
                true => vk(|vk| {
                    let blank = vk.reserve_texture();
                    vk.storage(blank, glow::RGBA8, (1, 1), 1, false, None)?;
                    vk.upload_to(blank, 0, 0, (0, 0, 1, 1), &[0, 0, 0, 255]).map(|_| blank)
                })?,
                false => blank,
            };
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::DITHER);
            log::info!("drawing with OpenGL ES on {name}");
            let extensions = gl.supported_extensions();
            log::info!(
                "shader compiling: KHR_parallel_shader_compile {}, ARB_parallel_shader_compile {}",
                if extensions.contains("GL_KHR_parallel_shader_compile") { "yes" } else { "no" },
                if extensions.contains("GL_ARB_parallel_shader_compile") { "yes" } else { "no" }
            );
            ADRENO.store(name.contains("Adreno"), std::sync::atomic::Ordering::Relaxed);
            if !vulkan() {
                SHADOW_WRITES.store(extensions.contains("GL_OES_shader_image_atomic"), std::sync::atomic::Ordering::Relaxed);
            }
            if !vulkan() && gl.supported_extensions().contains("GL_OES_compressed_ETC1_RGB8_texture") && !crate::switch("ZAKURO_NO_ETC1", "ETC1 textures decoded") {
                crate::raster::SAMPLES_ETC1.store(true, std::sync::atomic::Ordering::Relaxed);
                let split = !crate::switch("ZAKURO_NO_ETC1A4", "ETC1A4 textures decoded");
                crate::raster::SAMPLES_ETC1A4.store(split, std::sync::atomic::Ordering::Relaxed);
                log::info!("ETC1 textures stay compressed");
            }
            LOCAL.with(|local| {
                *local.borrow_mut() = Some(Local { cache: Cached::default(), disturbed: true, uniforms, shading, inputs, indices, vertices, resident: Resident::default(), tables, tables_at: None, table_sets: Default::default(), clears: Vec::new(), occlusion: Occlusion::default() });
            });
            let program_cap = std::env::var("ZAKURO_PROGRAM_CAP").ok().and_then(|cap| cap.parse().ok()).unwrap_or(if name.contains("r13p0") || programs::low_ram() { 200 } else { 0 });
            let mut gles = Gles {
                gl,
                worker,
                presenting: Arc::default(),
                name,
                programs: Default::default(),
                compiler: match vulkan() {
                    #[cfg(feature = "vulkan")]
                    true => Compiler::translator(),
                    _ => compiler,
                },
                spirv_ready: Default::default(),
                shades,
                translated: Default::default(),
                switch_variants: Default::default(),
                vertex_sources: HashMap::new(),
                vertex_inputs: HashMap::new(),
                inputs: HashMap::new(),
                shaded_array,
                generic: crate::switch("ZAKURO_GENERIC_SHADERS", "generic shaders"),
                vertex_array,
                tables: None,
                tables_due: None,
                table_hashes: [(u64::MAX, 0); 24],
                table_sets: Default::default(),
                table_set_ids: 0,
                texture_names: Vec::new(),
                names_coming: None,
                framebuffer_names: Vec::new(),
                framebuffers_coming: None,
                sampler_names: Vec::new(),
                samplers_coming: None,
                surfaces: Vec::new(),
                framebuffers: Default::default(),
                textures: Default::default(),
                replaced: Default::default(),
                samplers: Default::default(),
                blank,
                transfer: None,
                transfer_one: None,
                draws_transfers: !vulkan() && drawing_transfers(),
                transfer_drawer: None,
                reinterpreter: None,
                fragment: None,
                vertex_words: None,
                upright: None,
                packers: None,
                copiers: None,
                copies: Default::default(),
                copied: Default::default(),
                over_drawing: Default::default(),
                flushes: 0,
                retire_at: RETIRE_EVERY,
                program_used: Default::default(),
                stamped: None,
                room_made: None,
                room_left: 0,
                room_wait: 600,
                program_cap,
                retried: Default::default(),
                crashed: crashed(),
                fingerprints: Default::default(),
                pictures: 0,
                mids: [None, None],
                mid_next: 0,
                warned_logic_op: false,
                preloading: false,
                precaching: false,
                noted: Default::default(),
                precached: HashMap::new(),
                precache_stamp: None,
                precache: None,
                lines: Default::default(),
                #[cfg(feature = "vulkan")]
                kept_pipelines: None,
                quarters: 4,
                set_quarters: 4,
                largest,
                natives: Default::default(),
            };
            gles.prepare_helpers();
            gles.preload();
            gles.preload_precache();
            gles.preload_vertex_list();
            gles.prepare_stand_ins();
            PREPARING.store(compiling() + PRECACHE_LEFT.load(std::sync::atomic::Ordering::Relaxed) + PIPELINES_LEFT.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
            Ok(gles)
        }
    }

    fn prepare_helpers(&mut self) {
        let mut build = || -> Result<(), String> {
            self.transfer = Some(self.compute(TRANSFER_SOURCE)?);
            if vulkan() {
                return Ok(());
            }
            self.transfer_one = Some(self.compute(TRANSFER_ONE_SOURCE)?);
            self.reinterpreter = Some(self.compute(REINTERPRET_SOURCE)?);
            self.upright = Some(self.compute(UPRIGHT_SOURCE)?);
            let depth = self.graphics(PACK_VERTEX_SOURCE, PACK_DEPTH_SOURCE)?;
            let stencil = self.graphics(PACK_VERTEX_SOURCE, PACK_STENCIL_SOURCE)?;
            let copiers = [
                self.graphics(PACK_VERTEX_SOURCE, COPY_COLOR_SOURCE)?,
                self.graphics(PACK_VERTEX_SOURCE, COPY_DEPTH_SOURCE)?,
                self.graphics(PACK_VERTEX_SOURCE, COPY_STENCIL_SOURCE)?,
            ];
            let (packing, copying) = unsafe { (self.gl.create_vertex_array()?, self.gl.create_vertex_array()?) };
            self.packers = Some((depth, stencil, packing));
            self.copiers = Some((copiers, copying));
            if self.draws_transfers {
                self.transfer_drawer()?;
            }
            Ok(())
        };
        if let Err(error) = build() {
            log::warn!("the copy and transfer programs wait until needed, {error}");
        }
    }

    fn prepare_stand_ins(&mut self) {
        for writes_depth in [false, true] {
            for unbordered in [0, 0x400] {
                for lighting in [0, 1] {
                    let mut constants = [0u32; FRAGMENT_CONSTANTS];
                    constants[25] = unbordered;
                    constants[26] = lighting;
                    constants[28] = if writes_depth { WRITES_DEPTH } else { 0 };
                    let _ = self.program(&generic_constants(&constants), writes_depth, &[], 0, false, None);
                }
            }
        }
    }

    fn flipped(&mut self, vertex: u64) -> u64 {
        const FROM: &str = "gl_Position = vec4(position.xy,";
        let flipped = vertex ^ 1 << 63;
        if !self.vertex_sources.contains_key(&flipped) {
            let Some(source) = self.vertex_sources.get(&vertex).filter(|source| source.contains(FROM)) else { return vertex };
            let source = source.replace(FROM, "gl_Position = vec4(position.x, -position.y,");
            self.vertex_sources.insert(flipped, source);
        }
        flipped
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn shades(&self) -> bool {
        self.shades
    }

    pub(crate) fn fetches(&self) -> bool {
        self.shades
    }

    pub fn scale(&self) -> u32 {
        1
    }

    pub fn set_scale(&mut self, scale: f32) -> f32 {
        let asked = (scale * 4.0).round().max(4.0).min(40.0) as u32;
        #[cfg(feature = "vulkan")]
        let budget = if vulkan() { self.worker.run(|| vk(|vk| vk.budget_mib())) } else { None };
        #[cfg(not(feature = "vulkan"))]
        let budget = None;
        let room = budget.or_else(|| memory_total_mib().map(|mib| mib / 4));
        self.quarters = asked.min(most_quarters(self.largest, room));
        self.set_quarters = self.quarters;
        if self.quarters < asked {
            let memory = room.map_or(String::new(), |mib| format!(" and {mib} MiB of memory for them"));
            log::warn!("{}x is more than {} pixels a side{memory} take, drawing at {}x", asked as f32 / 4.0, self.largest, self.quarters / 4);
        }
        self.quarters as f32 / 4.0
    }

    pub(crate) fn keeps_mid(&self) -> bool {
        !vulkan()
    }

    pub(crate) fn keep_mid(&mut self, addr: u32) -> Result<(), String> {
        if !self.worker.here() {
            let worker = self.worker.clone();
            return worker.run(|| self.keep_mid(addr));
        }
        let Some(index) = self.surfaces.iter().position(|s| s.addr == addr && matches!(s.kind, Kind::Color(_)) && !s.tiled) else { return Ok(()) };
        let size = (self.up(self.surfaces[index].width) as i32, self.up(self.surfaces[index].height) as i32);
        let from = self.framebuffer(Some(index), None)?;
        self.mid_next ^= 1;
        let slot = self.mid_next;
        disturb();
        let gl = &self.gl;
        unsafe {
            if self.mids[slot].as_ref().is_none_or(|mid| mid.size != size) {
                if let Some(old) = self.mids[slot].take() {
                    gl.delete_texture(old.texture);
                    gl.delete_framebuffer(old.framebuffer);
                }
                let texture = gl.create_texture()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, size.0, size.1);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                let framebuffer = gl.create_framebuffer()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
                self.mids[slot] = Some(MidPicture { texture, framebuffer, size, addr, version: None });
            }
            let Some(mid) = self.mids[slot].as_mut() else { return Ok(()) };
            (mid.addr, mid.version) = (addr, None);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(from));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(mid.framebuffer));
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.blit_framebuffer(0, 0, size.0, size.1, 0, 0, size.0, size.1, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        Ok(())
    }

    pub(crate) fn tag_mid(&mut self, addr: u32) {
        let version = self.surfaces.iter().find(|s| s.addr == addr && matches!(s.kind, Kind::Color(_)) && !s.tiled).map(|s| s.version);
        if let Some(mid) = self.mids.iter_mut().flatten().find(|mid| mid.addr == addr && mid.version.is_none()) {
            mid.version = version;
        }
    }

    fn up(&self, length: u32) -> u32 {
        length * self.quarters / 4
    }

    fn scaled(&self) -> bool {
        self.quarters != 4
    }

    unsafe fn native(&mut self, depth: bool, width: u32, height: u32) -> Result<(glow::Texture, glow::Framebuffer), String> {
        if let Some(&made) = self.natives.get(&(depth, width, height)) {
            return Ok(made);
        }
        #[cfg(feature = "vulkan")]
        if vulkan() {
            let made = vk(|vk| {
                let texture = vk.reserve_texture();
                vk.storage(texture, if depth { glow::DEPTH24_STENCIL8 } else { glow::RGBA8 }, (width, height), 1, false, None).map(|_| (texture, vk.reserve_framebuffer()))
            })?;
            self.natives.insert((depth, width, height), made);
            return Ok(made);
        }
        let gl = &self.gl;
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, if depth { glow::DEPTH24_STENCIL8 } else { glow::RGBA8 }, width as i32, height as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
        let framebuffer = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        if depth {
            gl.draw_buffers(&[glow::NONE]);
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::DEPTH_STENCIL_ATTACHMENT, glow::TEXTURE_2D, Some(texture), 0);
        } else {
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        }
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        self.natives.insert((depth, width, height), (texture, framebuffer));
        Ok((texture, framebuffer))
    }

    unsafe fn through_native(&mut self, index: usize, up: bool, rows: &[(u32, u32)]) -> Result<(glow::Texture, glow::Framebuffer), String> {
        let (width, height, kind) = (self.surfaces[index].width, self.surfaces[index].height, self.surfaces[index].kind);
        let depth = matches!(kind, Kind::Depth(_));
        let native = self.native(depth, width, height)?;
        let quarters = self.quarters;
        let rect = move |(bottom, count): (u32, u32)| {
            let big = |length: u32| (length * quarters / 4) as i32;
            let (small, big) = ([0, bottom as i32, width as i32, (bottom + count) as i32], [0, big(bottom), big(width), big(bottom + count)]);
            if up { (small, big) } else { (big, small) }
        };
        #[cfg(feature = "vulkan")]
        if vulkan() {
            let texture = self.surfaces[index].texture;
            let (from, to) = if up { (native.0, texture) } else { (texture, native.0) };
            let rects: Vec<[i32; 8]> = rows.iter().map(|&rows| rect(rows)).map(|(a, b)| [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]]).collect();
            vk(|vk| vk.blit(from, to, &rects))?;
            return Ok(native);
        }
        let surface = if depth { self.framebuffer(None, Some(index))? } else { self.framebuffer(Some(index), None)? };
        let (from, to) = if up { (native.1, surface) } else { (surface, native.1) };
        let mask = if depth { glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT } else { glow::COLOR_BUFFER_BIT };
        disturb();
        let gl = &self.gl;
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(from));
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(to));
        gl.disable(glow::SCISSOR_TEST);
        gl.color_mask(true, true, true, true);
        gl.depth_mask(true);
        gl.stencil_mask(0xFF);
        for &rows in rows {
            let (a, b) = rect(rows);
            gl.blit_framebuffer(a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], mask, glow::NEAREST);
        }
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        Ok(native)
    }

    fn texture_source(&self, texture: &DrawnTexture) -> Option<(usize, u32)> {
        let depth = match texture.format {
            ColorFormat::Rgba8 => Kind::Depth(4),
            ColorFormat::Rgb8 => Kind::Depth(3),
            _ => Kind::Color(texture.format),
        };
        let kinds = [Kind::Color(texture.format), depth];
        let tile_rows = 8 * texture.width * Kind::Color(texture.format).bytes();
        let end = texture.addr as u64 + (texture.height / 8 * tile_rows) as u64;
        static FROM_MEMORY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let past = !*FROM_MEMORY.get_or_init(|| crate::switch("ZAKURO_NO_PAST_DRAWING", "textures past a drawing read from memory"));
        (0..self.surfaces.len())
            .filter(|&i| {
                let s = &self.surfaces[i];
                kinds.contains(&s.kind) && s.tiled && !s.stale && s.width == texture.width && {
                    let offset = texture.addr.checked_sub(s.addr).filter(|offset| offset % tile_rows == 0);
                    offset.is_some_and(|offset| {
                        let row = offset / tile_rows * 8;
                        let below = s.addr as u64 + s.size() as u64;
                        row + texture.height <= s.height
                            || (past && matches!(s.kind, Kind::Color(_)) && row < s.height && !self.surfaces.iter().any(|o| o.dirty.is_some() && o.kind == s.kind && below < o.addr as u64 + o.size() as u64 && (o.addr as u64) < end))
                    })
                }
            })
            .max_by_key(|&i| {
                let s = &self.surfaces[i];
                let row = (texture.addr - s.addr) / tile_rows * 8;
                (drawn_over(s, row, texture.height), s.dirty.is_some(), s.height)
            })
            .map(|index| (index, (texture.addr - self.surfaces[index].addr) / tile_rows * 8))
    }

    fn texture_over_drawing(&self, texture: &DrawnTexture) -> Option<(usize, u32)> {
        if self.scaled() {
            return None;
        }
        static FROM_MEMORY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FROM_MEMORY.get_or_init(|| std::env::var_os("ZAKURO_NO_PAST_DRAWING").is_some()) {
            return None;
        }
        let kind = Kind::Color(texture.format);
        let tile_rows = 8 * texture.width * kind.bytes();
        let (index, lead) = self.surfaces.iter().enumerate().find_map(|(index, s)| {
            let offset = s.addr.checked_sub(texture.addr).filter(|&offset| offset > 0 && offset % tile_rows == 0)?;
            let lead = offset / tile_rows * 8;
            let fits = s.kind == kind && s.tiled && !s.stale && s.dirty.is_some() && s.width == texture.width && lead < texture.height && texture.height <= lead + s.height;
            fits.then_some((index, lead))
        })?;
        let lead_bytes = lead / 8 * tile_rows;
        (!self.surfaces.iter().any(|s| s.dirty_overlaps(texture.addr, lead_bytes))).then_some((index, lead))
    }

    fn retiled_sources(&self, texture: &DrawnTexture) -> Option<(Vec<(Option<usize>, i64, i64, i64)>, Vec<usize>)> {
        let kind = Kind::Color(ColorFormat::Rgba8);
        if texture.format != ColorFormat::Rgba8 || !texture.width.is_multiple_of(8) || !texture.height.is_multiple_of(8) {
            return None;
        }
        let (tile, len) = ((64 * kind.bytes()) as i64, texture.width * texture.height * kind.bytes());
        let (across, tiles) = ((texture.width / 8) as i64, (texture.width / 8 * texture.height / 8) as i64);
        let (mut pieces, mut apart) = (Vec::new(), Vec::new());
        for (index, s) in self.surfaces.iter().enumerate().filter(|(_, s)| s.dirty_overlaps(texture.addr, len)) {
            let (first, last) = s.dirty?;
            let offset = s.addr as i64 - texture.addr as i64;
            let other_across = (s.width / 8) as i64;
            let run = across.min(other_across);
            let (from, to) = ((offset / tile + first as i64 / 8 * other_across).max(0), (offset / tile + last as i64 / 8 * other_across).min(tiles));
            let fits = s.kind == kind
                && s.tiled
                && s.width % 8 == 0
                && first % 8 == 0
                && last % 8 == 0
                && offset % tile == 0
                && (other_across % across == 0 || across % other_across == 0)
                && from % run == 0
                && to % run == 0
                && (from - offset / tile) % run == 0;
            if !fits {
                apart.push(index);
                continue;
            }
            pieces.push((Some(index), offset / tile, from, to));
        }
        if pieces.is_empty() {
            return None;
        }
        pieces.sort_by_key(|piece| piece.2);
        let mut whole = Vec::with_capacity(pieces.len() + 1);
        let mut at = 0;
        for piece in pieces.into_iter().chain([(None, 0, tiles, tiles)]) {
            if piece.2 < at {
                return None;
            }
            if piece.2 > at {
                if self.scaled() || at % across != 0 || piece.2 % across != 0 {
                    return None;
                }
                whole.push((None, 0, at, piece.2));
            }
            if piece.0.is_some() {
                at = piece.3;
                whole.push(piece);
            }
        }
        let start = texture.addr as i64;
        let inside_memory = |s: &Surface| {
            let (from, to) = ((s.addr as i64 - start).max(0) / tile, ((s.addr as i64 + s.size() as i64 - start).min(len as i64) + tile - 1) / tile);
            whole.iter().any(|piece| piece.0.is_none() && piece.2 <= from && to <= piece.3)
        };
        apart.iter().all(|&index| inside_memory(&self.surfaces[index])).then_some((whole, apart))
    }

    fn whole_surface(&self, texture: &DrawnTexture) -> Option<usize> {
        static COPIED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *COPIED.get_or_init(|| crate::switch("ZAKURO_NO_IN_PLACE", "drawn textures copied, not sampled in place")) {
            return None;
        }
        let (index, row) = self.texture_source(texture)?;
        let s = &self.surfaces[index];
        (texture.format == ColorFormat::Rgba8 && s.kind == Kind::Color(ColorFormat::Rgba8) && row == 0 && s.height == texture.height).then_some(index)
    }

    pub(crate) fn holds(&self, texture: &DrawnTexture) -> bool {
        static FROM_MEMORY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FROM_MEMORY.get_or_init(|| crate::switch("ZAKURO_NO_GPU_TEXTURES", "drawn textures read from memory")) {
            return false;
        }
        self.texture_source(texture).is_some_and(|(index, row)| drawn_over(&self.surfaces[index], row, texture.height)) || self.texture_over_drawing(texture).is_some() || crate::exact_with(crate::speedup::TILES) && self.retiled_sources(texture).is_some()
    }

    fn copy_objects(&mut self, texture: &DrawnTexture) -> Result<(([glow::Program; 3], glow::VertexArray), (glow::Texture, glow::Framebuffer)), String> {
        let copiers = match self.copiers {
            Some(copiers) => copiers,
            None if !self.worker.here() => {
                let worker = self.worker.clone();
                wait_from("copy_objects");
                return worker.run(|| self.copy_objects(texture));
            }
            None => {
                disturb();
                let programs = match () {
                    #[cfg(feature = "vulkan")]
                    () if vulkan() => {
                        let depth = vk(|vk| vk.compute(vk::COPY_DEPTH_COMPUTE_SOURCE))?;
                        [vk(|vk| vk.compute(vk::COPY_COMPUTE_SOURCE))?, depth, depth]
                    }
                    () => [
                        self.graphics(PACK_VERTEX_SOURCE, COPY_COLOR_SOURCE)?,
                        self.graphics(PACK_VERTEX_SOURCE, COPY_DEPTH_SOURCE)?,
                        self.graphics(PACK_VERTEX_SOURCE, COPY_STENCIL_SOURCE)?,
                    ],
                };
                let empty = unsafe { self.gl.create_vertex_array()? };
                self.copiers = Some((programs, empty));
                (programs, empty)
            }
        };
        if let Some(&copy) = self.copies.get(texture) {
            return Ok((copiers, copy));
        }
        let (copy, framebuffer) = (self.texture_name()?, self.framebuffer_name()?);
        let (gl, width, height) = (self.gl, self.up(texture.width) as i32, self.up(texture.height) as i32);
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                if let Err(error) = vk(|vk| vk.storage(copy, glow::RGBA8, (width as u32, height as u32), 1, false, None).and_then(|_| vk.make_target(framebuffer, Some(copy), None, None))) {
                    log::error!("Vulkan could not make a texture's copy, {error}");
                }
                return;
            }
            disturb();
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(copy));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width, height);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(copy), 0);
            }
        });
        self.copies.insert(*texture, (copy, framebuffer));
        Ok((copiers, (copy, framebuffer)))
    }

    fn retire<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        self.retire_at = self.flushes + RETIRE_EVERY;
        let flushes = self.flushes;
        let keep = if self.scaled() && self.room_made.is_some_and(|at| flushes - at < RETIRE_EVERY) { ROOM_KEEP_FLUSHES } else { SURFACE_KEEP_FLUSHES };
        let old: Vec<usize> = (0..self.surfaces.len()).filter(|&i| flushes - self.surfaces[i].used > keep).collect();
        if old.is_empty() {
            return Ok(());
        }
        self.let_go_of(memory, &old)?;
        log::debug!("let go of {} surfaces nothing used for {keep} batches, {} left", old.len(), self.surfaces.len());
        Ok(())
    }

    pub(crate) fn follow_scale<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        let quarters = if crate::SMALLER.load(std::sync::atomic::Ordering::Relaxed) { (self.set_quarters - 1).max(4) } else { self.set_quarters };
        if quarters == self.quarters {
            return Ok(());
        }
        log::info!("drawing at {}x from now on", quarters as f32 / 4.0);
        if vulkan() {
            return self.rescale(memory, quarters);
        }
        self.resize_surfaces(quarters)
    }

    fn resize_surfaces(&mut self, quarters: u32) -> Result<(), String> {
        let (mut textures, mut framebuffers): (Vec<_>, Vec<_>) = self.copies.drain().map(|(_, made)| made).unzip();
        framebuffers.extend(self.framebuffers.drain().map(|(_, framebuffer)| framebuffer));
        self.copied.clear();
        self.over_drawing.clear();
        let mut jobs = Vec::new();
        for s in &mut self.surfaces {
            for (texture, framebuffer) in [s.upright.take(), s.packed.take()].into_iter().flatten() {
                textures.push(texture);
                framebuffers.push(framebuffer);
            }
            s.version = next_version();
            let size = |quarters: u32| ((s.width * quarters / 4) as i32, (s.height * quarters / 4) as i32);
            jobs.push((s.texture, s.kind, size(self.quarters), size(quarters)));
        }
        let gl = self.gl;
        let worker = self.worker.clone();
        let made = worker.run(|| -> Result<Vec<glow::Texture>, String> {
            disturb();
            unsafe {
                let (read, draw) = (gl.create_framebuffer()?, gl.create_framebuffer()?);
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(draw));
                gl.disable(glow::SCISSOR_TEST);
                gl.color_mask(true, true, true, true);
                gl.depth_mask(true);
                gl.stencil_mask(0xFF);
                let mut made = Vec::new();
                for (old, kind, from, to) in jobs {
                    let (format, attachment, mask, filter) = match kind {
                        Kind::Color(_) => (glow::RGBA8, glow::COLOR_ATTACHMENT0, glow::COLOR_BUFFER_BIT, glow::LINEAR),
                        Kind::Depth(_) => (glow::DEPTH24_STENCIL8, glow::DEPTH_STENCIL_ATTACHMENT, glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT, glow::NEAREST),
                    };
                    let texture = gl.create_texture()?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, format, to.0, to.1);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
                    gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, attachment, glow::TEXTURE_2D, Some(old), 0);
                    gl.framebuffer_texture_2d(glow::DRAW_FRAMEBUFFER, attachment, glow::TEXTURE_2D, Some(texture), 0);
                    gl.blit_framebuffer(0, 0, from.0, from.1, 0, 0, to.0, to.1, mask, filter);
                    gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, attachment, glow::TEXTURE_2D, None, 0);
                    gl.framebuffer_texture_2d(glow::DRAW_FRAMEBUFFER, attachment, glow::TEXTURE_2D, None, 0);
                    made.push(texture);
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                gl.delete_framebuffer(read);
                gl.delete_framebuffer(draw);
                Ok(made)
            }
        })?;
        for (s, texture) in self.surfaces.iter_mut().zip(made) {
            textures.push(std::mem::replace(&mut s.texture, texture));
        }
        self.quarters = quarters;
        self.worker.post_keeping(move || {
            disturb();
            unsafe {
                for framebuffer in framebuffers {
                    delete_framebuffer(&gl, framebuffer);
                }
                for texture in textures {
                    delete_texture(&gl, texture);
                }
            }
        });
        Ok(())
    }

    fn rescale<M: GpuMemory>(&mut self, memory: &mut M, quarters: u32) -> Result<(), String> {
        let all: Vec<usize> = (0..self.surfaces.len()).collect();
        self.let_go_of(memory, &all)?;
        self.quarters = quarters;
        Ok(())
    }

    #[cfg(feature = "vulkan")]
    fn out_of_memory<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        if self.scaled() && self.room_made.is_some_and(|at| self.flushes - at < RETIRE_EVERY) {
            let quarters = ((self.quarters - 1) / 4 * 4).max(4);
            log::warn!("Vulkan ran out of memory drawing at {}x, drawing at {}x from now on", self.quarters as f32 / 4.0, quarters / 4);
            self.set_quarters = quarters;
            return self.rescale(memory, quarters);
        }
        self.make_room("Vulkan ran out of memory");
        Ok(())
    }

    fn let_go_of<M: GpuMemory>(&mut self, memory: &mut M, old: &[usize]) -> Result<(), String> {
        let dirty = old.iter().copied().filter(|&i| self.surfaces[i].dirty.is_some()).collect();
        self.write_back(memory, dirty)?;
        let mut remap = vec![None; self.surfaces.len()];
        let mut kept = 0;
        for (i, slot) in remap.iter_mut().enumerate() {
            if !old.contains(&i) {
                *slot = Some(kept);
                kept += 1;
            }
        }
        let (mut textures, mut framebuffers) = (Vec::new(), Vec::new());
        let mut ranges = Vec::new();
        for &i in old {
            let s = &self.surfaces[i];
            textures.push(s.texture);
            for (texture, framebuffer) in [s.upright, s.packed].into_iter().flatten() {
                textures.push(texture);
                framebuffers.push(framebuffer);
            }
            ranges.push((s.addr, s.size()));
        }
        let made_from = |t: &DrawnTexture| {
            let size = t.width * t.height * t.format.bytes_per_pixel() as u32;
            ranges.iter().any(|&(addr, len)| t.addr < addr + len && addr < t.addr + size)
        };
        self.copies.retain(|t, &mut (texture, framebuffer)| {
            let keep = !made_from(t);
            if !keep {
                textures.push(texture);
                framebuffers.push(framebuffer);
            }
            keep
        });
        self.copied.retain(|t, _| !made_from(t));
        self.over_drawing.retain(|t, _| !made_from(t));
        for ((color, depth), framebuffer) in std::mem::take(&mut self.framebuffers) {
            let (color, depth) = (color.map(|i| remap[i]), depth.map(|i| remap[i]));
            match (color, depth) {
                (Some(None), _) | (_, Some(None)) => framebuffers.push(framebuffer),
                _ => {
                    self.framebuffers.insert((color.flatten(), depth.flatten()), framebuffer);
                }
            }
        }
        let mut i = 0;
        self.surfaces.retain(|_| {
            i += 1;
            remap[i - 1].is_some()
        });
        let gl = self.gl;
        self.worker.post_keeping(move || {
            disturb();
            unsafe {
                for framebuffer in framebuffers {
                    delete_framebuffer(&gl, framebuffer);
                }
                for texture in textures {
                    delete_texture(&gl, texture);
                }
            }
        });
        Ok(())
    }

    fn copy_texture<M: GpuMemory>(&mut self, memory: &mut M, texture: &DrawnTexture) -> Result<glow::Texture, String> {
        if !self.texture_source(texture).is_some_and(|(index, row)| drawn_over(&self.surfaces[index], row, texture.height)) {
            if let Some((pieces, apart)) = self.retiled_sources(texture) {
                self.write_back(memory, apart)?;
                return self.copy_retiled(memory, texture, pieces);
            }
        }
        if self.texture_source(texture).is_none() {
            if let Some((source, lead)) = self.texture_over_drawing(texture) {
                return self.copy_over_drawing(memory, texture, source, lead);
            }
        }
        let (source, row) = self.texture_source(texture).ok_or("the buffer a texture was drawn into is gone")?;
        self.surfaces[source].used = self.flushes;
        let (([color, depth, stencil], empty), (copy, framebuffer)) = self.copy_objects(texture)?;
        let surface = &self.surfaces[source];
        let stamp = (surface.texture, surface.version, row);
        if self.copied.insert(*texture, stamp) == Some(stamp) {
            return Ok(copy);
        }
        let (kind, image) = (surface.kind, surface.texture);
        let base = self.up(surface.height) as i32 - 1 - self.up(row) as i32;
        let (width, height) = (self.up(texture.width) as i32, self.up(texture.height) as i32);
        let opaque = matches!(texture.format, ColorFormat::Rgb8 | ColorFormat::Rgb565) as i32;
        let levels = match texture.format {
            ColorFormat::Rgba8 | ColorFormat::Rgb8 => [255.0; 4],
            ColorFormat::Rgb565 => [31.0, 63.0, 31.0, 255.0],
            ColorFormat::Rgb5A1 => [31.0, 31.0, 31.0, 1.0],
            ColorFormat::Rgba4 => [15.0; 4],
        };
        let gl = self.gl;
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                let _ = (stencil, empty, framebuffer);
                let l = levels.map(|level| level as i32);
                let groups = ((width as u32).div_ceil(8), (height as u32).div_ceil(8));
                let copied = match kind {
                    Kind::Color(_) => {
                        let values: [(&str, &[i32]); 5] = [("size", &[width, height]), ("base", &[base]), ("opaque", &[opaque]), ("levels_rg", &l[..2]), ("levels_ba", &l[2..])];
                        vk(|vk| vk.dispatch(color, [image, copy], &values, groups, [0, 0, width, height]))
                    }
                    Kind::Depth(bytes) => vk(|vk| vk.dispatch(depth, [image, copy], &[("size", &[width, height]), ("base", &[base]), ("with_stencil", &[(bytes == 4) as i32])], groups, [0, 0, width, height])),
                };
                if let Err(error) = copied {
                    log::error!("Vulkan could not copy a drawn texture, {error}");
                }
                return;
            }
            flush_clears(Some(image));
            disturb();
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.invalidate_framebuffer(glow::FRAMEBUFFER, &[glow::COLOR_ATTACHMENT0]);
                gl.viewport(0, 0, width, height);
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::BLEND);
                gl.disable(glow::DEPTH_TEST);
                gl.disable(glow::STENCIL_TEST);
                gl.disable(glow::CULL_FACE);
                gl.bind_vertex_array(Some(empty));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_sampler(0, None);
                gl.bind_texture(glow::TEXTURE_2D, Some(image));
                gl.color_mask(true, true, true, true);
                match kind {
                    Kind::Color(_) => {
                        gl.use_program(Some(color));
                        gl.uniform_1_i32(gl.get_uniform_location(color, "source").as_ref(), 0);
                        gl.uniform_1_i32(gl.get_uniform_location(color, "base").as_ref(), base);
                        gl.uniform_1_i32(gl.get_uniform_location(color, "opaque").as_ref(), opaque);
                        gl.uniform_4_f32_slice(gl.get_uniform_location(color, "levels").as_ref(), &levels);
                        gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    }
                    Kind::Depth(bytes) => {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::DEPTH_STENCIL_TEXTURE_MODE, glow::DEPTH_COMPONENT as i32);
                        gl.use_program(Some(depth));
                        gl.uniform_1_i32(gl.get_uniform_location(depth, "depth").as_ref(), 0);
                        gl.uniform_1_i32(gl.get_uniform_location(depth, "base").as_ref(), base);
                        gl.uniform_1_i32(gl.get_uniform_location(depth, "stencil").as_ref(), (bytes == 4) as i32);
                        gl.draw_arrays(glow::TRIANGLES, 0, 3);
                        if bytes == 4 {
                            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::DEPTH_STENCIL_TEXTURE_MODE, glow::STENCIL_INDEX as i32);
                            gl.use_program(Some(stencil));
                            gl.uniform_1_i32(gl.get_uniform_location(stencil, "stencil").as_ref(), 0);
                            gl.uniform_1_i32(gl.get_uniform_location(stencil, "base").as_ref(), base);
                            gl.color_mask(true, false, false, false);
                            gl.draw_arrays(glow::TRIANGLES, 0, 3);
                            gl.color_mask(true, true, true, true);
                            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::DEPTH_STENCIL_TEXTURE_MODE, glow::DEPTH_COMPONENT as i32);
                        }
                    }
                }
            }
        });
        Ok(copy)
    }

    fn copy_retiled<M: GpuMemory>(&mut self, memory: &mut M, texture: &DrawnTexture, pieces: Vec<(Option<usize>, i64, i64, i64)>) -> Result<glow::Texture, String> {
        let (_, (copy, framebuffer)) = self.copy_objects(texture)?;
        let (width, across) = (texture.width, (texture.width / 8) as i64);
        let row_bytes = (width * 4) as usize;
        let (mut runs, mut rows, mut bytes) = (Vec::with_capacity(pieces.len()), Vec::new(), Vec::new());
        for (index, offset, from, to) in pieces {
            let Some(index) = index else {
                let (first, last) = ((from / across * 8) as u32, (to / across * 8) as u32);
                let start = bytes.len();
                bytes.resize(start + (last - first) as usize * row_bytes, 0);
                memory.read(texture.addr + first * row_bytes as u32, &mut bytes[start..]);
                rows.push((first, last, start));
                continue;
            };
            self.surfaces[index].used = self.flushes;
            let read = self.framebuffer(Some(index), None)?;
            let s = &self.surfaces[index];
            runs.push((read, s.texture, s.version, (s.width / 8) as i64, s.height as i64, offset, from, to));
        }
        let version = runs.iter().fold(0, |hash: u64, run| hash.rotate_left(17) ^ run.2);
        let stamp = (runs[0].1, version, 0x8000_0000 | runs.len() as u32);
        let drawn_again = self.copied.insert(*texture, stamp) != Some(stamp);
        let unchanged = self.over_drawing.get(texture).is_some_and(|before| *before == bytes);
        if !drawn_again && unchanged {
            return Ok(copy);
        }
        let decoded: Vec<(u32, u32, Vec<u8>)> = rows
            .iter()
            .map(|&(first, last, start)| {
                let mut out = vec![0u8; (last - first) as usize * row_bytes];
                for y in first..last {
                    for x in 0..width {
                        let at = start + pixel_offset(true, x, y - first, width, 4);
                        let o = ((y - first) * width + x) as usize * 4;
                        out[o..o + 4].copy_from_slice(&ColorFormat::Rgba8.decode(&bytes[at..at + 4]));
                    }
                }
                (first, last, out)
            })
            .collect();
        self.over_drawing.insert(*texture, bytes);
        let (quarters, gl) = (self.quarters as i64, self.gl);
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                let up = |length: i64| (length * quarters / 4) as i32;
                let mut done = Ok(());
                for &(_, source, _, other_across, height, offset, from, to) in &runs {
                    let run = across.min(other_across);
                    let rects: Vec<[i32; 6]> = (from..to)
                        .step_by(run as usize)
                        .map(|at| {
                            let (x, y) = ((at - offset) % other_across * 8, (at - offset) / other_across * 8);
                            [up(x), up(height - y - 8), up(at % across * 8), up(at / across * 8), up(run * 8), up(8)]
                        })
                        .collect();
                    done = done.and_then(|_| vk(|vk| vk.flip_rects(source, copy, &rects)));
                }
                for (first, last, out) in &decoded {
                    done = done.and_then(|_| vk(|vk| vk.upload_to(copy, 0, 0, (0, *first, width, last - first), out)));
                }
                if let Err(error) = done {
                    log::error!("Vulkan could not copy a texture's drawings, {error}");
                }
                return;
            }
            for run in &runs {
                flush_clears(Some(run.1));
            }
            disturb();
            unsafe {
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(framebuffer));
                gl.disable(glow::SCISSOR_TEST);
                gl.color_mask(true, true, true, true);
                let up = |length: i64| (length * quarters / 4) as i32;
                for &(read, _, _, other_across, height, offset, from, to) in &runs {
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
                    let run = across.min(other_across);
                    for at in (from..to).step_by(run as usize) {
                        let (x, y) = ((at - offset) % other_across * 8, (at - offset) / other_across * 8);
                        let (to_x, to_y) = (at % across * 8, at / across * 8);
                        gl.blit_framebuffer(up(x), up(height - y - 8), up(x + run * 8), up(height - y), up(to_x), up(to_y + 8), up(to_x + run * 8), up(to_y), glow::COLOR_BUFFER_BIT, glow::NEAREST);
                    }
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                if !decoded.is_empty() {
                    gl.bind_texture(glow::TEXTURE_2D, Some(copy));
                    for (first, last, out) in &decoded {
                        gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, *first as i32, width as i32, (last - first) as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(out)));
                    }
                }
            }
        });
        Ok(copy)
    }

    fn copy_over_drawing<M: GpuMemory>(&mut self, memory: &mut M, texture: &DrawnTexture, source: usize, lead: u32) -> Result<glow::Texture, String> {
        self.surfaces[source].used = self.flushes;
        let (([color, _, _], empty), (copy, framebuffer)) = self.copy_objects(texture)?;
        let (width, height) = (texture.width, texture.height);
        let bpp = texture.format.bytes_per_pixel();
        let length = (lead * width) as usize * bpp;
        let unchanged = match (memory.slice(texture.addr, length), self.over_drawing.get(texture)) {
            (Some(now), Some(before)) => now == &before[..],
            (None, Some(before)) => {
                let mut now = vec![0u8; length];
                memory.read(texture.addr, &mut now);
                now == *before
            }
            (_, None) => false,
        };
        let surface = &self.surfaces[source];
        let stamp = (surface.texture, surface.version, u32::MAX - lead);
        let drawn_again = self.copied.insert(*texture, stamp) != Some(stamp);
        if unchanged && !drawn_again {
            return Ok(copy);
        }
        let mut bytes = vec![0u8; length];
        memory.read(texture.addr, &mut bytes);
        let image = surface.texture;
        let base = surface.height as i32 - 1 + lead as i32;
        let opaque = matches!(texture.format, ColorFormat::Rgb8 | ColorFormat::Rgb565) as i32;
        let levels = match texture.format {
            ColorFormat::Rgba8 | ColorFormat::Rgb8 => [255.0; 4],
            ColorFormat::Rgb565 => [31.0, 63.0, 31.0, 255.0],
            ColorFormat::Rgb5A1 => [31.0, 31.0, 31.0, 1.0],
            ColorFormat::Rgba4 => [15.0; 4],
        };
        let rows = (!unchanged || vulkan()).then(|| {
            let mut rows = vec![0u8; (lead * width * 4) as usize];
            for y in 0..lead {
                for x in 0..width {
                    let at = pixel_offset(true, x, y, width, bpp as u32);
                    let out = ((y * width + x) * 4) as usize;
                    rows[out..out + 4].copy_from_slice(&texture.format.decode(&bytes[at..at + bpp]));
                }
            }
            rows
        });
        self.over_drawing.insert(*texture, bytes);
        let gl = self.gl;
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                let l = levels.map(|level| level as i32);
                let values: [(&str, &[i32]); 5] = [("size", &[width as i32, height as i32]), ("base", &[base]), ("opaque", &[opaque]), ("levels_rg", &l[..2]), ("levels_ba", &l[2..])];
                let done = vk(|vk| vk.dispatch(color, [image, copy], &values, (width.div_ceil(8), height.div_ceil(8)), [0, 0, width as i32, height as i32]));
                let rows = rows.unwrap_or_default();
                if let Err(error) = done.and_then(|_| vk(|vk| vk.upload_to(copy, 0, 0, (0, 0, width, lead), &rows))) {
                    log::error!("Vulkan could not copy a texture over a drawing, {error}");
                }
                return;
            }
            flush_clears(Some(image));
            disturb();
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.viewport(0, 0, width as i32, height as i32);
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(0, lead as i32, width as i32, (height - lead) as i32);
                gl.disable(glow::BLEND);
                gl.disable(glow::DEPTH_TEST);
                gl.disable(glow::STENCIL_TEST);
                gl.disable(glow::CULL_FACE);
                gl.bind_vertex_array(Some(empty));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_sampler(0, None);
                gl.bind_texture(glow::TEXTURE_2D, Some(image));
                gl.color_mask(true, true, true, true);
                gl.use_program(Some(color));
                gl.uniform_1_i32(gl.get_uniform_location(color, "source").as_ref(), 0);
                gl.uniform_1_i32(gl.get_uniform_location(color, "base").as_ref(), base);
                gl.uniform_1_i32(gl.get_uniform_location(color, "opaque").as_ref(), opaque);
                gl.uniform_4_f32_slice(gl.get_uniform_location(color, "levels").as_ref(), &levels);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.disable(glow::SCISSOR_TEST);
                if let Some(rows) = &rows {
                    gl.bind_texture(glow::TEXTURE_2D, Some(copy));
                    gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, width as i32, lead as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(rows)));
                }
            }
        });
        Ok(copy)
    }

    pub(crate) fn texture_copy<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, input_lines: (u32, u32), output_lines: (u32, u32)) -> Result<bool, String> {
        let done = self.texture_copy_on_gpu(memory, input, output, size, input_lines, output_lines)?;
        if !done {
            let details = format!("to {output:08X}, lines of (bytes, skip) {input_lines:?} into {output_lines:?}");
            left_to_cpu("a texture copy", input, size, details, &self.surfaces);
        }
        Ok(done)
    }

    fn texture_copy_on_gpu<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, input_lines: (u32, u32), output_lines: (u32, u32)) -> Result<bool, String> {
        static CPU: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let cpu = || std::env::var_os("ZAKURO_NO_GPU_TEXTURES").is_some() || crate::switch("ZAKURO_CPU_TEXTURE_COPIES", "texture copies on the CPU");
        if *CPU.get_or_init(cpu) {
            return Ok(false);
        }
        if size == 0 {
            return Ok(false);
        }
        if self.scaled() {
            return self.texture_copy_depth_tiles(memory, input, output, size, input_lines, output_lines);
        }
        let Some((addr, width, column, copy, output_width, format)) = self.surfaces.iter().find_map(|s| {
            let Kind::Color(format) = s.kind else { return None };
            if !s.tiled || s.dirty.is_none() {
                return None;
            }
            let bpp = s.kind.bytes();
            let (tile, tile_row) = (64 * bpp, 8 * s.row_bytes());
            let offset = input.checked_sub(s.addr)?;
            if offset >= s.size() || !offset.is_multiple_of(tile) {
                return None;
            }
            let line = match input_lines {
                (0, _) | (_, 0) => tile_row,
                (bytes, skip) if bytes + skip == tile_row => bytes,
                _ => return None,
            };
            if offset + size > s.size() && line != tile_row {
                return None;
            }
            let start = offset % tile_row;
            if !line.is_multiple_of(tile) || !size.is_multiple_of(line) || start + line > tile_row || (line == tile_row && start != 0) {
                return None;
            }
            let (row, column) = (offset / tile_row * 8, start / tile * 8);
            let output_width = match output_lines {
                (0, _) | (_, 0) => line / bpp / 8,
                (bytes, skip) if bytes == line && skip.is_multiple_of(tile) => (bytes + skip) / bpp / 8,
                _ => return None,
            };
            Some((s.addr + row / 8 * tile_row, s.width, column, (line / bpp / 8, size / line * 8), output_width, format))
        }) else {
            if self.texture_copy_depth_tiles(memory, input, output, size, input_lines, output_lines)? {
                return Ok(true);
            }
            return Ok(self.copy_into_drawing(memory, input, output, size, input_lines, output_lines));
        };
        let transfer = Transfer {
            input: addr,
            output,
            input_width: width,
            input_height: copy.1,
            output_width,
            output_height: copy.1,
            copy,
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: true,
            input_format: format,
            output_format: format,
            column,
        };
        self.display_transfer_on_gpu(memory, &transfer)
    }

    fn texture_copy_depth_tiles<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, input_lines: (u32, u32), output_lines: (u32, u32)) -> Result<bool, String> {
        let contiguous = |lines: (u32, u32)| lines.0 == 0 || lines.1 == 0;
        if vulkan() || size == 0 || size > 4096 || !contiguous(input_lines) || !contiguous(output_lines) || self.surfaces.iter().any(|s| s.dirty_overlaps(output, size)) {
            return Ok(false);
        }
        let Some((index, sample, tile, tiles, col, row)) = self.surfaces.iter().enumerate().find_map(|(index, s)| {
            let Kind::Depth(sample) = s.kind else { return None };
            if !s.tiled || s.width % 8 != 0 || s.height % 8 != 0 {
                return None;
            }
            let (first, last) = s.dirty?;
            let (tile, tile_row) = (64 * sample, 8 * s.row_bytes());
            let offset = input.checked_sub(s.addr)?;
            if offset + size > s.size() || !offset.is_multiple_of(tile) || !size.is_multiple_of(tile) || offset % tile_row + size > tile_row {
                return None;
            }
            let row = offset / tile_row * 8;
            if row < first || row + 8 > last {
                return None;
            }
            let at = offset as usize..(offset + size) as usize;
            if s.shadow.len() == s.size() as usize && memory.slice(input, size as usize).is_some_and(|now| now != &s.shadow[at]) {
                return None;
            }
            Some((index, sample, tile, size / tile, offset % tile_row / tile * 8, row))
        }) else {
            return Ok(false);
        };
        if !self.worker.here() {
            let worker = self.worker.clone();
            return worker.run(|| self.texture_copy_depth_tiles(memory, input, output, size, input_lines, output_lines));
        }
        let _timed = timed(4);
        self.current()?;
        let (width, gl_y) = (tiles * 8, self.surfaces[index].height - (row + 8));
        let native = if self.scaled() { Some(unsafe { self.through_native(index, false, &[(0, self.surfaces[index].height)])? }.0) } else { None };
        let mut data = vec![0u8; (width * 8 * 4) as usize];
        self.read_depth(index, native, (col as i32, gl_y as i32, width as i32, 8), &mut data)?;
        let mut bytes = vec![0u8; size as usize];
        for t in 0..tiles {
            for y in 0..8 {
                for x in 0..8 {
                    let at = (((7 - y) * width + t * 8 + x) * 4) as usize;
                    let out = (t * tile + morton_offset(x, y, 8, sample)) as usize;
                    let d24 = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0]);
                    match sample {
                        2 => {
                            let d16 = ((d24 as u64 * 0xFFFF + 0x7F_FFFF) / 0xFF_FFFF) as u16;
                            bytes[out..out + 2].copy_from_slice(&d16.to_le_bytes());
                        }
                        3 => bytes[out..out + 3].copy_from_slice(&d24.to_le_bytes()[..3]),
                        _ => bytes[out..out + 4].copy_from_slice(&(d24 | (data[at + 3] as u32) << 24).to_le_bytes()),
                    }
                }
            }
        }
        memory.write(output, &bytes);
        self.surfaces.iter_mut().filter(|s| s.overlaps(output, size)).for_each(|s| s.checked = false);
        self.surfaces[index].used = self.flushes;
        Ok(true)
    }

    fn copy_into_drawing<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, input_lines: (u32, u32), output_lines: (u32, u32)) -> bool {
        let span = |(bytes, skip): (u32, u32)| if bytes == 0 { size } else { size + size.div_ceil(bytes) * skip };
        if self.surfaces.iter().any(|s| s.dirty_overlaps(input, span(input_lines))) {
            return false;
        }
        let mut drawn = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].dirty_overlaps(output, span(output_lines)));
        let (Some(index), None) = (drawn.next(), drawn.next()) else { return false };
        let s = &self.surfaces[index];
        let Kind::Color(format) = s.kind else { return false };
        let bpp = s.kind.bytes();
        let (tile, tile_row) = (64 * bpp, 8 * s.row_bytes());
        let line = match output_lines {
            (0, _) | (_, 0) => tile_row,
            (bytes, skip) if bytes + skip == tile_row => bytes,
            _ => return false,
        };
        let Some(offset) = output.checked_sub(s.addr) else { return false };
        let start = offset % tile_row;
        if !s.tiled || !offset.is_multiple_of(tile) || !line.is_multiple_of(tile) || !size.is_multiple_of(line) || start + line > tile_row || offset - start + size / line * tile_row > s.size() {
            return false;
        }
        crate::copy_lines(memory, input, output, size, input_lines, output_lines);
        let (first, count, column, across) = (offset / tile_row * 8, size / line * 8, start / tile * 8, line / bpp / 8);
        let (addr, width, height, texture) = (s.addr, s.width, s.height, s.texture);
        let mut bytes = vec![0u8; (count / 8 * tile_row) as usize];
        memory.read(addr + first / 8 * tile_row, &mut bytes);
        let mut staging = vec![0u8; (across * count * 4) as usize];
        for y in 0..count {
            for x in 0..across {
                let at = pixel_offset(true, column + x, y, width, bpp);
                let out = (((count - 1 - y) * across + x) * 4) as usize;
                staging[out..out + 4].copy_from_slice(&format.decode(&bytes[at..at + bpp as usize]));
            }
        }
        let s = &mut self.surfaces[index];
        if s.shadow.len() == s.size() as usize {
            for row in 0..count / 8 {
                let at = (row * tile_row + start) as usize;
                let to = (first / 8 * tile_row) as usize + at;
                s.shadow[to..to + line as usize].copy_from_slice(&bytes[at..at + line as usize]);
            }
        }
        (s.picture, s.version) = (None, next_version());
        for (_, o) in self.surfaces.iter_mut().enumerate().filter(|(i, o)| *i != index && o.overlaps(output, span(output_lines))) {
            o.checked = false;
        }
        let (gl, top) = (self.gl, (height - first - count) as i32);
        self.worker.post_keeping(move || {
            flush_clears(Some(texture));
            #[cfg(feature = "vulkan")]
            if vulkan() {
                if let Err(error) = vk(|vk| vk.upload_to(texture, 0, 0, (column, top as u32, across, count), &staging)) {
                    log::error!("Vulkan could not upload a copy into a drawing, {error}");
                }
                return;
            }
            disturb();
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, column as i32, top, across as i32, count as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&staging)));
            }
        });
        true
    }

    pub(crate) fn display_transfer<M: GpuMemory>(&mut self, memory: &mut M, transfer: &Transfer) -> Result<bool, String> {
        let done = self.display_transfer_on_gpu(memory, transfer)?;
        if !done {
            let t = transfer;
            let len = t.input_width * t.input_height * Kind::Color(t.input_format).bytes();
            let details = format!(
                "{}x{} {:?} {} to {:08X} {}x{} {:?} {}, copying {:?} scaled {:?}{}",
                t.input_width,
                t.input_height,
                t.input_format,
                if t.input_linear { "linear" } else { "tiled" },
                t.output,
                t.output_width,
                t.output_height,
                t.output_format,
                if t.output_tiled { "tiled" } else { "linear" },
                t.copy,
                t.scale,
                if t.flip { " flipped" } else { "" }
            );
            left_to_cpu("a display transfer", t.input, len, details, &self.surfaces);
        }
        Ok(done)
    }

    fn display_transfer_on_gpu<M: GpuMemory>(&mut self, memory: &mut M, transfer: &Transfer) -> Result<bool, String> {
        let _timed = timed(0);
        self.pictures += 1;
        let t = transfer;
        let input_kind = Kind::Color(t.input_format);
        let output_kind = Kind::Color(t.output_format);
        static CPU: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let short = t.flip && t.copy.1 < t.output_height;
        if t.copy.0 == 0 || t.copy.1 == 0 || short || *CPU.get_or_init(|| crate::switch("ZAKURO_CPU_TRANSFERS", "display transfers on the CPU")) {
            return Ok(false);
        }
        let rows = t.copy.1 * t.scale.1;
        let tiled = !t.input_linear;
        let step = if tiled { 8 } else { 1 };
        let tile_rows = step * t.input_width * input_kind.bytes();
        let row_in = |s: &Surface| {
            let offset = t.input.checked_sub(s.addr).filter(|offset| offset % tile_rows == 0)? / tile_rows * step;
            (offset + rows <= s.height).then_some(offset)
        };
        let output_len = t.output_width * t.output_height * output_kind.bytes();
        let Some((addr, input_size, row, drawn_under)) = self
            .surfaces
            .iter()
            .filter(|s| s.kind == input_kind && s.tiled == tiled && s.width == t.input_width)
            .filter_map(|s| Some((s, row_in(s)?)))
            .max_by_key(|(s, _)| (s.dirty.is_some(), s.height))
            .map(|(s, row)| (s.addr, (s.width, s.height), row, s.dirty_overlaps(t.output, output_len)))
        else {
            return Ok(self.transfer_depth(memory, t)? || self.transfer_below_memory(memory, t)?);
        };
        let input_end = addr as u64 + (input_size.0 * input_size.1 * input_kind.bytes()) as u64;
        let output_end = t.output as u64 + output_len as u64;
        let gap = if t.output_tiled && t.copy.0 < t.output_width && t.copy.1 == t.output_height { ((t.output_width - t.copy.0) * 8 * output_kind.bytes()) as u64 } else { 0 };
        let read = (addr as u64 + (row / step * tile_rows) as u64, addr as u64 + ((row + rows).div_ceil(step) * tile_rows) as u64);
        let beside = !drawn_under && (read.1 <= t.output as u64 || output_end <= read.0);
        if !beside && (addr as u64) < output_end - gap && (t.output as u64) < input_end {
            return Ok(false);
        }
        let tail = (!beside && (addr as u64) < output_end && (t.output as u64) < input_end).then_some(gap as u32);
        self.current()?;
        let (source, target) = loop {
            let source = self.surface_rows(memory, addr, input_size, input_kind, tiled, None)?;
            let rows = tail.map(|_| (0, t.output_height - 8));
            let target = self.surface_rows(memory, t.output, (t.output_width, t.output_height), output_kind, t.output_tiled, rows)?;
            if let Some(gap) = tail {
                self.surfaces[target].tail_gap = gap;
            }
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        let source = &self.surfaces[source];
        self.run_transfer(t, vec![(source.texture, source.height, row, 0, t.copy.1)], target)?;
        Ok(true)
    }

    fn transfer_depth<M: GpuMemory>(&mut self, memory: &mut M, t: &Transfer) -> Result<bool, String> {
        let rows = t.copy.1 * t.scale.1;
        let texture = DrawnTexture { addr: t.input, width: t.input_width, height: rows, format: t.input_format };
        if t.input_linear || t.column != 0 || !crate::exact_with(crate::speedup::TILES) {
            return Ok(false);
        }
        let Some((source, row)) = self.texture_source(&texture) else { return Ok(false) };
        let s = &self.surfaces[source];
        let (addr, size, kind, len) = (s.addr, (s.width, s.height), s.kind, s.size());
        let output_len = t.output_width * t.output_height * Kind::Color(t.output_format).bytes();
        if !matches!(kind, Kind::Depth(_)) || !drawn_over(s, row, rows) || (addr < t.output.saturating_add(output_len) && t.output < addr + len) {
            return Ok(false);
        }
        self.current()?;
        let target = loop {
            let source = self.surface_rows(memory, addr, size, kind, true, Some((row, row + rows)))?;
            let target = self.surface_rows(memory, t.output, (t.output_width, t.output_height), Kind::Color(t.output_format), t.output_tiled, None)?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break target;
            }
        };
        let copy = self.copy_texture(memory, &texture)?;
        self.run_transfer(&Transfer { flip: !t.flip, ..t.clone() }, vec![(copy, rows, 0, 0, t.copy.1)], target)?;
        Ok(true)
    }

    fn run_transfer(&mut self, t: &Transfer, parts: Vec<(glow::Texture, u32, u32, u32, u32)>, target: usize) -> Result<(), String> {
        DrawCounts::add(&DRAW_COUNTS.transfers, 1);
        DrawCounts::add(&DRAW_COUNTS.unscaled_transfers, (t.scale == (1, 1)) as usize);
        let one = t.scale == (1, 1) && !vulkan();
        let reads_inside = t.column + t.copy.0 <= t.input_width && parts.iter().all(|part| part.0 != self.surfaces[target].texture);
        if one && self.draws_transfers && reads_inside {
            match self.transfer_drawer() {
                Ok(drawer) => return self.draw_transfer(t, parts, target, drawer),
                Err(error) => {
                    log::warn!("display transfers are computed, {error}");
                    self.draws_transfers = false;
                }
            }
        }
        let program = match if one { self.transfer_one } else { self.transfer } {
            Some(program) => program,
            None => {
                let worker = self.worker.clone();
                let program = worker.run(|| self.compute(if one { TRANSFER_ONE_SOURCE } else { TRANSFER_SOURCE }))?;
                *if one { &mut self.transfer_one } else { &mut self.transfer } = Some(program);
                program
            }
        };
        let gl = self.gl;
        let t = t.clone();
        let rows = t.copy.1 * t.scale.1;
        let target_texture = self.surfaces[target].texture;
        let quarters = self.quarters;
        let up = move |length: u32| length * quarters / 4;
        self.worker.post_keeping(move || {
            for (source, source_height, source_row, target_row, count) in parts {
                if count == 0 {
                    continue;
                }
                let groups = (up(t.copy.0).div_ceil(8), up(count).div_ceil(8));
                let pairs = [("size", [up(t.copy.0) as i32, up(count) as i32]), ("scale", [t.scale.0 as i32, t.scale.1 as i32])];
                let values = [
                    ("input_height", up(rows) as i32),
                    ("output_height", up(t.output_height) as i32),
                    ("flip", t.flip as i32),
                    ("input_format", format_index(t.input_format)),
                    ("output_format", format_index(t.output_format)),
                    ("source_row", up(source_row) as i32),
                    ("source_column", up(t.column) as i32),
                    ("target_row", up(target_row) as i32),
                    ("source_height", up(source_height) as i32),
                ];
                #[cfg(feature = "vulkan")]
                if vulkan() {
                    let values: Vec<(&str, &[i32])> = pairs.iter().map(|(name, pair)| (*name, &pair[..])).chain(values.iter().map(|(name, value)| (*name, std::slice::from_ref(value)))).collect();
                    let area = [0, (up(t.output_height) - up(target_row) - up(count)) as i32, up(t.copy.0) as i32, up(count) as i32];
                    if let Err(error) = vk(|vk| vk.dispatch(program, [source, target_texture], &values, groups, area)) {
                        log::error!("Vulkan could not run a display transfer, {error}");
                    }
                    continue;
                }
                flush_clears(Some(source));
                flush_clears(Some(target_texture));
                disturb();
                unsafe {
                    gl.use_program(Some(program));
                    for (name, [x, y]) in pairs {
                        gl.uniform_2_i32(gl.get_uniform_location(program, name).as_ref(), x, y);
                    }
                    for (name, value) in values {
                        gl.uniform_1_i32(gl.get_uniform_location(program, name).as_ref(), value);
                    }
                    gl.bind_image_texture(0, Some(source), 0, false, 0, glow::READ_ONLY, glow::RGBA8);
                    gl.bind_image_texture(1, Some(target_texture), 0, false, 0, glow::WRITE_ONLY, glow::RGBA8);
                    gl.dispatch_compute(groups.0, groups.1, 1);
                    gl.memory_barrier(glow::ALL_BARRIER_BITS);
                }
            }
        });
        self.transferred(target);
        Ok(())
    }

    fn transferred(&mut self, target: usize) {
        let target = &mut self.surfaces[target];
        target.drew((0, target.height));
        target.screen_batch += 1;
        self.end_batch();
    }

    fn transfer_drawer(&mut self) -> Result<(glow::Program, glow::VertexArray), String> {
        if let Some(drawer) = self.transfer_drawer {
            return Ok(drawer);
        }
        let worker = self.worker.clone();
        let drawer = worker.run(|| Ok::<_, String>((self.graphics(PACK_VERTEX_SOURCE, &drawn_transfer_source())?, unsafe { self.gl.create_vertex_array()? })))?;
        self.transfer_drawer = Some(drawer);
        Ok(drawer)
    }

    fn draw_transfer(&mut self, t: &Transfer, parts: Vec<(glow::Texture, u32, u32, u32, u32)>, target: usize, (program, empty): (glow::Program, glow::VertexArray)) -> Result<(), String> {
        let framebuffer = self.framebuffer(Some(target), None)?;
        let (gl, t, quarters) = (self.gl, t.clone(), self.quarters);
        let surface = &self.surfaces[target];
        let (target_texture, target_size) = (surface.texture, (surface.width, surface.height));
        let up = move |length: u32| (length * quarters / 4) as i32;
        self.worker.post_keeping(move || {
            flush_clears(Some(target_texture));
            for (source, source_height, source_row, target_row, count) in parts {
                if count == 0 {
                    continue;
                }
                let values = [
                    ("source", 0),
                    ("input_height", up(t.copy.1)),
                    ("output_height", up(t.output_height)),
                    ("flip", t.flip as i32),
                    ("input_format", format_index(t.input_format)),
                    ("output_format", format_index(t.output_format)),
                    ("source_row", up(source_row)),
                    ("source_column", up(t.column)),
                    ("target_row", up(target_row)),
                    ("source_height", up(source_height)),
                ];
                flush_clears(Some(source));
                disturb();
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                    if t.copy.0 >= target_size.0 && count >= target_size.1 {
                        gl.invalidate_framebuffer(glow::FRAMEBUFFER, &[glow::COLOR_ATTACHMENT0]);
                    }
                    gl.viewport(0, up(t.output_height) - up(target_row) - up(count), up(t.copy.0), up(count));
                    gl.disable(glow::SCISSOR_TEST);
                    gl.disable(glow::BLEND);
                    gl.disable(glow::DEPTH_TEST);
                    gl.disable(glow::STENCIL_TEST);
                    gl.disable(glow::CULL_FACE);
                    gl.color_mask(true, true, true, true);
                    gl.bind_vertex_array(Some(empty));
                    gl.active_texture(glow::TEXTURE0);
                    gl.bind_sampler(0, None);
                    gl.bind_texture(glow::TEXTURE_2D, Some(source));
                    gl.use_program(Some(program));
                    for (name, value) in values {
                        gl.uniform_1_i32(gl.get_uniform_location(program, name).as_ref(), value);
                    }
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
            }
        });
        self.transferred(target);
        Ok(())
    }

    fn transfer_below_memory<M: GpuMemory>(&mut self, memory: &mut M, t: &Transfer) -> Result<bool, String> {
        if self.scaled() || t.flip || t.input_linear || t.column != 0 {
            return Ok(false);
        }
        let (input_kind, output_kind) = (Kind::Color(t.input_format), Kind::Color(t.output_format));
        let tile_rows = 8 * t.input_width * input_kind.bytes();
        let rows = t.copy.1 * t.scale.1;
        let Some((addr, size, lead, before)) = self.surfaces.iter().find_map(|s| {
            if s.kind != input_kind || !s.tiled || s.width != t.input_width || s.dirty.is_none() {
                return None;
            }
            match s.addr.checked_sub(t.input).filter(|&offset| offset % tile_rows == 0) {
                Some(0) => (s.height < rows && s.height % 8 == 0 && s.height.is_multiple_of(t.scale.1)).then_some((s.addr, (s.width, s.height), rows - s.height, false)),
                Some(offset) => {
                    let lead = offset / tile_rows * 8;
                    (lead < rows && lead.is_multiple_of(t.scale.1) && rows <= lead + s.height).then_some((s.addr, (s.width, s.height), lead, true))
                }
                None => None,
            }
        }) else {
            return Ok(false);
        };
        let rest = if before { t.input } else { addr + size.1 / 8 * tile_rows };
        if self.surfaces.iter().any(|s| s.dirty_overlaps(rest, lead / 8 * tile_rows)) {
            return Ok(false);
        }
        let input_end = (t.input as u64 + (rows.div_ceil(8) * tile_rows) as u64).max(addr as u64 + (size.0 * size.1 * input_kind.bytes()) as u64);
        let output_end = t.output as u64 + (t.output_width * t.output_height * output_kind.bytes()) as u64;
        if (t.input as u64) < output_end && (t.output as u64) < input_end {
            return Ok(false);
        }
        self.current()?;
        let (memory_rows, drawing, target) = loop {
            let memory_rows = self.surface_rows(memory, rest, (t.input_width, lead), input_kind, true, None)?;
            let drawing = self.surface_rows(memory, addr, size, input_kind, true, None)?;
            let target = self.surface_rows(memory, t.output, (t.output_width, t.output_height), output_kind, t.output_tiled, None)?;
            if [memory_rows, drawing, target].iter().all(|&i| self.surfaces[i].checked) {
                break (memory_rows, drawing, target);
            }
        };
        let (memory_rows, drawing) = ((self.surfaces[memory_rows].texture, lead), (self.surfaces[drawing].texture, size.1));
        let [(a, a_height), (b, b_height)] = if before { [memory_rows, drawing] } else { [drawing, memory_rows] };
        let split = a_height / t.scale.1;
        self.run_transfer(t, vec![(a, a_height, 0, 0, split), (b, b_height, 0, split, t.copy.1 - split)], target)?;
        Ok(true)
    }

    fn compute(&self, source: &str) -> Result<glow::Program, String> {
        #[cfg(feature = "vulkan")]
        if vulkan() {
            return vk(|vk| vk.compute(source));
        }
        let gl = &self.gl;
        let _compiling = compiler_lock();
        let _watched = Watched;
        at_compiler([source, ""]);
        unsafe {
            let program = gl.create_program()?;
            let shader = gl.create_shader(glow::COMPUTE_SHADER)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let error = format!("could not compile a compute shader, {}", gl.get_shader_info_log(shader));
                gl.delete_shader(shader);
                gl.delete_program(program);
                return Err(error);
            }
            gl.attach_shader(program, shader);
            gl.link_program(program);
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
            if !gl.get_program_link_status(program) {
                let error = format!("could not link a compute program, {}", gl.get_program_info_log(program));
                gl.delete_program(program);
                return Err(error);
            }
            Ok(program)
        }
    }

    pub(crate) fn screen(&mut self, addr: u32, (width, height): (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        let row_bytes = stride * Kind::Color(format).bytes();
        let found = self.surfaces.iter().position(|s| {
            s.kind == Kind::Color(format)
                && !s.tiled
                && s.width == stride
                && stride >= width
                && addr >= s.addr
                && (addr - s.addr).is_multiple_of(row_bytes)
                && (addr - s.addr) / row_bytes + height <= s.height
                && s.screen_batch > 0
        })?;
        let s = &self.surfaces[found];
        let first = (addr - s.addr) / row_bytes;
        let shown = s.shadow.get((first * row_bytes) as usize..((first + height) * row_bytes) as usize);
        if s.dirty.is_none() && !shown.is_some_and(|shown| same(guest, shown, addr)) {
            return None;
        }
        Some(ScreenRef { addr: s.addr, size: (s.width, s.height), format, batch: s.screen_batch, rows: (first, height), columns: width })
    }

    pub(crate) fn picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        if !self.worker.here() {
            let worker = self.worker.clone();
            wait_from("picture");
            return worker.run_keeping(|| self.picture(screen));
        }
        let _timed = timed(1);
        let (width, height) = screen.size;
        let Some(index) = self.surfaces.iter().position(|s| {
            s.addr == screen.addr && s.width == width && s.height == height && s.kind == Kind::Color(screen.format) && !s.tiled
        }) else {
            return Ok(None);
        };
        if let Some((batch, image)) = &self.surfaces[index].picture {
            if *batch == screen.batch {
                return Ok(Some((crop(image.clone(), screen), 1)));
            }
        }
        if self.surfaces[index].screen_batch != screen.batch {
            return Ok(None);
        }
        flush_clears(Some(self.surfaces[index].texture));
        #[cfg(feature = "vulkan")]
        if vulkan() {
            let texture = match self.scaled() {
                true => unsafe { self.through_native(index, false, &[(0, height)])? }.0,
                false => self.surfaces[index].texture,
            };
            let surface = &mut self.surfaces[index];
            let data = vk(|vk| vk.read(texture, 4))?;
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            for (r, row) in pixels.chunks_exact_mut(height as usize * 4).enumerate() {
                for (c, pixel) in row.chunks_exact_mut(4).enumerate() {
                    let at = ((height as usize - 1 - c) * width as usize + width as usize - 1 - r) * 4;
                    pixel.copy_from_slice(&data[at..at + 4]);
                }
            }
            let image = Arc::new(pixels);
            surface.picture = Some((screen.batch, image.clone()));
            return Ok(Some((crop(image, screen), 1)));
        }
        self.current()?;
        let program = match self.upright {
            Some(program) => program,
            None => {
                let program = self.compute(UPRIGHT_SOURCE)?;
                self.upright = Some(program);
                program
            }
        };
        let (up_width, up_height) = (height, width);
        let quarters = self.quarters;
        disturb();
        let gl = &self.gl;
        let surface = &mut self.surfaces[index];
        let mut pixels = vec![0u8; (up_width * up_height * 4) as usize];
        unsafe {
            let (texture, framebuffer) = match surface.upright {
                Some(made) => made,
                None => {
                    let texture = gl.create_texture()?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, up_width as i32, up_height as i32);
                    let framebuffer = gl.create_framebuffer()?;
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                    gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
                    surface.upright = Some((texture, framebuffer));
                    (texture, framebuffer)
                }
            };
            gl.use_program(Some(program));
            gl.uniform_2_i32(gl.get_uniform_location(program, "size").as_ref(), up_width as i32, up_height as i32);
            gl.uniform_1_i32(gl.get_uniform_location(program, "quarters").as_ref(), quarters as i32);
            gl.bind_image_texture(0, Some(surface.texture), 0, false, 0, glow::READ_ONLY, glow::RGBA8);
            gl.bind_image_texture(1, Some(texture), 0, false, 0, glow::WRITE_ONLY, glow::RGBA8);
            gl.dispatch_compute(up_width.div_ceil(8), up_height.div_ceil(8), 1);
            gl.memory_barrier(glow::ALL_BARRIER_BITS);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.read_buffer(glow::COLOR_ATTACHMENT0);
            gl.read_pixels(0, 0, up_width as i32, up_height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
        let image = Arc::new(pixels);
        surface.picture = Some((screen.batch, image.clone()));
        Ok(Some((crop(image, screen), 1)))
    }

    fn current(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn program(&mut self, constants: &[u32; FRAGMENT_CONSTANTS], writes_depth: bool, lighting: &[u32], vertex: u64, wait: bool, inputs: Option<&dyn Fn() -> String>) -> Result<Option<glow::Program>, String> {
        let key = (*constants, writes_depth, lighting.to_vec(), vertex);
        if let Some(&program) = self.programs.get(&key) {
            if !self.precached.is_empty() && !self.preloading {
                if let Some(setup) = self.precached.remove(&key) {
                    self.inputs.insert(key.clone(), setup);
                    self.note_program(&key);
                }
            }
            return Ok(Some(program));
        }
        if !self.preloading {
            if let Some(setup) = self.precached.remove(&key) {
                self.inputs.insert(key.clone(), setup);
            }
        }
        self.take_compiled(false);
        if let Some(&program) = self.programs.get(&key) {
            return Ok(Some(program));
        }
        if let Some(error) = self.compiler.as_ref().and_then(|compiler| compiler.failed.get(&key)) {
            return Err(error.clone());
        }
        let _wait_on_draw = (!self.preloading && (wait || self.compiler.is_none())).then(WaitOnDraw::start);
        if let Some(compiler) = self.compiler.as_mut() {
            if compiler.pending.contains(&key) {
                if !self.preloading && compiler.bumped.insert(key.clone()) {
                    compiler.jobs.bump(&key);
                }
                if !wait {
                    return Ok(None);
                }
                while self.compiler.as_ref().is_some_and(|compiler| compiler.pending.contains(&key)) {
                    self.take_compiled(true);
                }
                if let Some(&program) = self.programs.get(&key) {
                    return Ok(Some(program));
                }
                if let Some(error) = self.compiler.as_ref().map_or(Some("the compiler thread stopped".to_owned()), |compiler| compiler.failed.get(&key).cloned()) {
                    return Err(error);
                }
            }
        }
        let mut debug_constants = *constants;
        let debug = std::env::var("ZAKURO_FS_DEBUG").unwrap_or_default();
        if debug == "nolight" {
            debug_constants[26] = 0;
        }
        let fragment = if debug == "trivial" {
            "#version 310 es\nprecision highp float;\nlayout(location = 0) in vec4 in_color;\nlayout(location = 0) out vec4 out_color;\nvoid main() { out_color = clamp(in_color, 0.0, 1.0); }\n".to_owned()
        } else {
            fragment_source(&debug_constants, writes_depth, lighting)
        };
        let vertex_source = match vertex {
            0 => VERTEX_SOURCE.to_owned(),
            hash => self.vertex_sources.get(&hash).cloned().ok_or("a vertex program that was never translated")?,
        };
        let compiled = if crate::fast_with(crate::speedup::PLAIN_MATH) { plain_multiplies(&vertex_source) } else { vertex_source };
        let fingerprint = fnv(&[&compiled, &fragment]);
        if [fnv(&[&compiled]), fnv(&[&fragment]), fingerprint].iter().any(|fingerprint| self.crashed.contains(fingerprint)) {
            if super::first_time(&format!("crashed {fingerprint:x}")) {
                log::warn!("the driver crashed on this program before, its draws go through the software paths:\n{compiled}\n{fragment}");
            }
            return Err("the driver crashed on its program before".to_owned());
        }
        let cached = if vulkan() { None } else { program_cache_path(&self.name, &compiled, &fragment) };
        if let Some(inputs) = inputs {
            self.inputs.insert(key.clone(), inputs());
        }
        if !wait && !self.spirv_ready.contains(&key) {
            if let Some(compiler) = self.compiler.as_mut() {
                compiler.pending.insert(key.clone());
                let load = !separable() && cached.as_deref().and_then(|path| std::fs::metadata(path).ok()).is_some_and(|meta| meta.len() > 4);
                if !load {
                    BUILDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                self.fingerprints.0.insert(key.clone(), fingerprint);
                if compiler.jobs.send(Compile { key, vertex: compiled, fragment, cached, preload: self.preloading, saved: self.precaching, load }).is_err() {
                    BUILDING.store(0, std::sync::atomic::Ordering::Relaxed);
                    BUILDING_STAND_INS.store(0, std::sync::atomic::Ordering::Relaxed);
                    self.compiler = None;
                }
                return Ok(None);
            }
        }
        let build = |this: &mut Self| {
            if let Some(&program) = this.programs.get(&key) {
                return Ok(Some(program));
            }
            disturb();
            let program = match make_program(&this.gl, &compiled, &fragment, cached.as_deref()) {
                Ok(program) => program,
                Err(error) if error != REFUSED && this.retried.insert(key.clone()) => {
                    log::warn!("{error}");
                    this.make_room("the driver could not build a program");
                    make_program(&this.gl, &compiled, &fragment, cached.as_deref())?
                }
                Err(error) => return Err(error),
            };
            this.spirv_ready.remove(&key);
            this.programs.insert(key.clone(), program);
            this.fingerprints.1.insert(program, fingerprint);
            let _name = this.note_program(&key);
            #[cfg(feature = "vulkan")]
            if let Some(name) = this.lines.get(&key).copied().or(_name).filter(|_| vulkan()) {
                vk(|vk| vk.name_program(program, name));
            }
            this.cap_programs(&key);
            Ok(Some(program))
        };
        if !self.worker.here() {
            let worker = self.worker.clone();
            wait_from("program");
            return worker.run(|| build(self));
        }
        build(self)
    }

    fn cap_programs(&mut self, kept: &ProgramKey) {
        if self.program_cap == 0 {
            return;
        }
        if let Some(&program) = self.programs.get(kept) {
            self.program_used.entry(program).or_insert(self.flushes);
        }
        if self.programs.len() <= self.program_cap {
            return;
        }
        let mut oldest: Vec<(u64, ProgramKey)> = self.programs.iter().filter(|(key, _)| *key != kept && key.0[29] == 0).map(|(key, program)| (self.program_used.get(program).copied().unwrap_or(0), key.clone())).collect();
        oldest.sort_unstable_by_key(|(at, _)| *at);
        let mut programs = Vec::new();
        for (at, key) in oldest.into_iter().take(self.programs.len() - self.program_cap * 4 / 5) {
            if at == self.flushes {
                break;
            }
            if let Some(program) = self.programs.remove(&key) {
                self.program_used.remove(&program);
                self.fingerprints.1.remove(&program);
                programs.push(program);
            }
        }
        self.fragment = None;
        self.stamped = None;
        log::info!("let go of {} programs, keeping {} at most for this driver", programs.len(), self.program_cap);
        let gl = self.gl;
        self.worker.post_keeping(move || {
            programs.into_iter().for_each(|program| delete_program(&gl, program));
            if programs::low_ram() {
                unsafe { gl.finish() };
                programs::trim_heap();
            }
        });
    }

    fn take_compiled(&mut self, block: bool) {
        let Some(compiler) = self.compiler.as_mut() else { return };
        let first = if block { compiler.done.recv().ok() } else { compiler.done.try_recv().ok() };
        let Some(first) = first else {
            if block {
                self.compiler = None;
            }
            return;
        };
        let mut finished = vec![first];
        finished.extend(compiler.done.try_iter());
        for (key, result) in finished {
            let compiler = self.compiler.as_mut().expect("the compiler is still there");
            compiler.pending.remove(&key);
            compiler.bumped.remove(&key);
            let fingerprint = self.fingerprints.0.remove(&key);
            match result {
                Ok(program) => {
                    self.programs.insert(key.clone(), program);
                    if let Some(fingerprint) = fingerprint {
                        self.fingerprints.1.insert(program, fingerprint);
                    }
                    self.note_program(&key);
                    self.cap_programs(&key);
                }
                Err(error) if error == SAVED => {}
                Err(error) if error == TRANSLATED => {
                    self.spirv_ready.insert(key);
                }
                Err(error) if error == SKIPPED => {
                    self.inputs.remove(&key);
                    self.precached.remove(&key);
                    self.precache_stamp = None;
                }
                Err(error) => {
                    if error != REFUSED {
                        log::warn!("{error}");
                        if self.retried.insert(key.clone()) {
                            self.make_room("the driver could not build a program");
                            continue;
                        }
                    }
                    self.inputs.remove(&key);
                    if key.3 != 0 {
                        for translation in self.translated.values_mut() {
                            if *translation == Some(key.3) {
                                *translation = None;
                            }
                        }
                    }
                    self.compiler.as_mut().expect("the compiler is still there").failed.insert(key, error);
                }
            }
        }
        #[cfg(feature = "vulkan")]
        let warming = self.kept_pipelines.is_some();
        #[cfg(not(feature = "vulkan"))]
        let warming = false;
        if !warming && self.compiler.as_ref().is_some_and(|compiler| compiler.pending.is_empty()) {
            if let Some(path) = self.precache_stamp.take() {
                if let Err(error) = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, "")) {
                    log::warn!("could not note the precache list built in {}, {error}", path.display());
                }
            }
        }
    }

    fn note_program(&mut self, key: &ProgramKey) -> Option<u64> {
        let inputs = self.inputs.remove(key)?;
        if key.0[29] != 0 {
            return None;
        }
        let new = !self.preloading && self.noted.insert(key.clone());
        let vertex = match key.3 {
            0 => "0".to_owned(),
            hash => {
                let ((fingerprint, entry, semantics), uploaded, switches) = self.vertex_inputs.get(&hash)?;
                let fields = [*fingerprint, *entry as u64].into_iter().chain(semantics.iter().map(|&value| value as u64)).chain(*uploaded).map(|value| format!("{value:x}"));
                fields.chain(switches.map(|switches| format!("s{switches:x}"))).collect::<Vec<_>>().join(":")
            }
        };
        let line = format!("{vertex} {inputs}");
        let path = manifest_path().filter(|_| new);
        let Some(path) = path else { return Some(fnv(&[&line])) };
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
            use std::io::Write;
            let new = !path.exists();
            std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut file| {
                if new {
                    writeln!(file, "{MANIFEST_HEADER}")?;
                }
                writeln!(file, "{line}")
            })
        });
        if let Err(error) = written {
            log::warn!("could not add a shader to {}, {error}", path.display());
        }
        Some(fnv(&[&line]))
    }

    fn framebuffer(&mut self, color: Option<usize>, depth: Option<usize>) -> Result<glow::Framebuffer, String> {
        if let Some(&framebuffer) = self.framebuffers.get(&(color, depth)) {
            return Ok(framebuffer);
        }
        let framebuffer = self.framebuffer_name()?;
        let (gl, color_texture, depth_texture) = (self.gl, color.map(|color| self.surfaces[color].texture), depth.map(|depth| self.surfaces[depth].texture));
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                if let Err(error) = vk(|vk| vk.make_target(framebuffer, color_texture, depth_texture, None)) {
                    log::error!("Vulkan could not make a framebuffer, {error}");
                }
                return;
            }
            disturb();
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                match color_texture {
                    Some(texture) => gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0),
                    None => gl.draw_buffers(&[glow::NONE]),
                }
                if let Some(texture) = depth_texture {
                    gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::DEPTH_STENCIL_ATTACHMENT, glow::TEXTURE_2D, Some(texture), 0);
                }
                let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    log::error!("framebuffer incomplete, 0x{status:X}");
                }
            }
        });
        self.framebuffers.insert((color, depth), framebuffer);
        Ok(framebuffer)
    }

    fn bare_framebuffer(&mut self, color: usize) -> Result<glow::Framebuffer, String> {
        if let Some(&framebuffer) = self.framebuffers.get(&(None, Some(color))) {
            return Ok(framebuffer);
        }
        #[cfg(feature = "vulkan")]
        if vulkan() {
            let framebuffer = self.framebuffer_name()?;
            let size = (self.up(self.surfaces[color].width) as u32, self.up(self.surfaces[color].height) as u32);
            self.worker.post_keeping(move || {
                if let Err(error) = vk(|vk| vk.make_target(framebuffer, None, None, Some(size))) {
                    log::error!("Vulkan could not make a framebuffer for a shadow map, {error}");
                }
            });
            self.framebuffers.insert((None, Some(color)), framebuffer);
            return Ok(framebuffer);
        }
        let parameter = FRAMEBUFFER_PARAMETER.load(std::sync::atomic::Ordering::Relaxed);
        if parameter == 0 {
            return Err("the driver has no glFramebufferParameteri".to_owned());
        }
        let framebuffer = self.framebuffer_name()?;
        let (gl, width, height) = (self.gl, self.up(self.surfaces[color].width) as i32, self.up(self.surfaces[color].height) as i32);
        self.worker.post_keeping(move || {
            disturb();
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                let set: extern "C" fn(u32, u32, i32) = std::mem::transmute(parameter);
                set(glow::FRAMEBUFFER, glow::FRAMEBUFFER_DEFAULT_WIDTH, width);
                set(glow::FRAMEBUFFER, glow::FRAMEBUFFER_DEFAULT_HEIGHT, height);
                let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    log::error!("framebuffer for a shadow map incomplete, 0x{status:X}");
                }
            }
        });
        self.framebuffers.insert((None, Some(color)), framebuffer);
        Ok(framebuffer)
    }

    fn texture_name(&mut self) -> Result<glow::Texture, String> {
        pooled(&self.worker, self.gl, (&mut self.texture_names, &mut self.names_coming), |gl| match vulkan() {
            #[cfg(feature = "vulkan")]
            true => Some(vk(|vk| vk.reserve_texture())),
            _ => unsafe { gl.create_texture() }.ok(),
        }, "texture")
    }

    fn framebuffer_name(&mut self) -> Result<glow::Framebuffer, String> {
        pooled(&self.worker, self.gl, (&mut self.framebuffer_names, &mut self.framebuffers_coming), |gl| match vulkan() {
            #[cfg(feature = "vulkan")]
            true => Some(vk(|vk| vk.reserve_framebuffer())),
            _ => unsafe { gl.create_framebuffer() }.ok(),
        }, "framebuffer")
    }

    fn taller(&self, addr: u32, kind: Kind, width: u32, height: u32) -> u32 {
        self.surfaces
            .iter()
            .filter(|s| s.addr == addr && s.kind == kind && s.tiled && s.width == width)
            .map(|s| s.height)
            .fold(height, u32::max)
    }

    fn surface_rows<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        (width, height): (u32, u32),
        kind: Kind,
        tiled: bool,
        rows: Option<(u32, u32)>,
    ) -> Result<usize, String> {
        let _timed = timed(10);
        let found = self
            .surfaces
            .iter()
            .position(|s| s.addr == addr && s.width == width && s.height == height && s.kind == kind && s.tiled == tiled);
        if let Some(index) = found {
            self.surfaces[index].used = self.flushes;
        }
        if found.is_none_or(|index| !self.surfaces[index].checked) && !self.worker.here() {
            if let Some(index) = found {
                let size = self.surfaces[index].size();
                let row = self.surfaces[index].row_bytes();
                let (from, to) = rows.map_or((addr, size), |(start, end)| (addr + start * row, (end - start) * row));
                let others = self.adopt_all(memory, index, from, to)?;
                if self.drop_gone(memory, index, others).is_empty() {
                    let (stamp, batch) = self.surfaces[index].matched;
                    let (written, now) = crate::journal::written_since(stamp, from, to);
                    if written == crate::journal::Written::Nothing && self.flushes - batch < SURFACE_TRUSTED_FLUSHES {
                        let surface = &mut self.surfaces[index];
                        (surface.checked, surface.stale, surface.matched.0) = (true, false, now);
                        return Ok(index);
                    }
                    let same = match memory.slice(addr, size as usize) {
                        Some(bytes) => same(bytes, &self.surfaces[index].shadow, addr),
                        None => {
                            let mut bytes = vec![0; size as usize];
                            memory.read(addr, &mut bytes);
                            bytes == self.surfaces[index].shadow
                        }
                    };
                    if same {
                        let flushes = self.flushes;
                        let surface = &mut self.surfaces[index];
                        (surface.checked, surface.stale, surface.matched) = (true, false, (now, flushes));
                        return Ok(index);
                    }
                    if self.surfaces[index].dirty == Some((0, height)) {
                        let mut bytes = vec![0; size as usize];
                        memory.read(addr, &mut bytes);
                        let flushes = self.flushes;
                        let surface = &mut self.surfaces[index];
                        (surface.shadow, surface.picture, surface.checked, surface.stale, surface.matched) = (bytes, None, true, false, (now, flushes));
                        return Ok(index);
                    }
                }
            }
            let worker = self.worker.clone();
            return worker.run(|| self.surface_rows(memory, addr, (width, height), kind, tiled, rows));
        }
        let index = match found {
            Some(index) => index,
            None => {
                let (drawn_width, drawn_height) = (self.up(width) as i32, self.up(height) as i32);
                let gl = &self.gl;
                let texture = match () {
                    #[cfg(feature = "vulkan")]
                    () if vulkan() => vk(|vk| {
                        let texture = vk.reserve_texture();
                        let format = if matches!(kind, Kind::Depth(_)) { glow::DEPTH24_STENCIL8 } else { glow::RGBA8 };
                        vk.storage(texture, format, (drawn_width as u32, drawn_height as u32), 1, false, None).map(|_| texture)
                    })?,
                    () => unsafe {
                    let texture = gl.create_texture()?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    let format = match kind {
                        Kind::Color(_) => glow::RGBA8,
                        Kind::Depth(_) => glow::DEPTH24_STENCIL8,
                    };
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, format, drawn_width, drawn_height);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
                    texture
                    },
                };
                self.surfaces.push(Surface {
                    texture,
                    addr,
                    width,
                    height,
                    kind,
                    tiled,
                    shadow: Vec::new(),
                    checked: false,
                    dirty: None,
                    screen_batch: 0,
                    picture: None,
                    upright: None,
                    packed: None,
                    version: next_version(),
                    stale: false,
                    used: self.flushes,
                    matched: (0, 0),
                    tail_gap: 0,
                });
                self.surfaces.len() - 1
            }
        };
        if self.surfaces[index].checked {
            return Ok(index);
        }
        let size = self.surfaces[index].size();
        let row = self.surfaces[index].row_bytes();
        let (from, to) = rows.map_or((addr, size), |(start, end)| (addr + start * row, (end - start) * row));
        let others = self.adopt_all(memory, index, from, to)?;
        let others = self.drop_gone(memory, index, others);
        if !others.is_empty() {
            self.write_back(memory, others)?;
        }
        if memory.slice(addr, size as usize).is_some_and(|bytes| same(bytes, &self.surfaces[index].shadow, addr)) {
            self.surfaces[index].checked = true;
            self.surfaces[index].stale = false;
            return Ok(index);
        }
        let mut bytes = vec![0; size as usize];
        memory.read(addr, &mut bytes);
        if bytes != self.surfaces[index].shadow {
            let ranges: Vec<(u32, u32)> = match self.surfaces[index].dirty {
                Some((start, end)) => [(0, start), (end, self.surfaces[index].height)].into_iter().filter(|(from, to)| from < to).collect(),
                None => vec![(0, self.surfaces[index].height)],
            };
            self.upload(index, &bytes, &ranges);
            self.surfaces[index].shadow = bytes;
            self.surfaces[index].picture = None;
        }
        self.surfaces[index].checked = true;
        self.surfaces[index].stale = false;
        Ok(index)
    }

    fn drop_gone<M: GpuMemory>(&mut self, memory: &mut M, index: usize, others: Vec<usize>) -> Vec<usize> {
        if others.is_empty() || !crate::fast_with(crate::speedup::CLEARS) {
            return others;
        }
        let target = &self.surfaces[index];
        let (depth, start, end) = (matches!(target.kind, Kind::Depth(_)), target.addr as u64, target.addr as u64 + target.size() as u64);
        let gone = |s: &Surface| matches!(s.kind, Kind::Depth(_)) != depth && (!depth || (start <= s.addr as u64 && s.addr as u64 + s.size() as u64 <= end));
        let (dropped, kept): (Vec<usize>, Vec<usize>) = others.into_iter().partition(|&other| gone(&self.surfaces[other]));
        for other in dropped {
            let s = &mut self.surfaces[other];
            s.shadow.resize(s.size() as usize, 0);
            memory.read(s.addr, &mut s.shadow);
            (s.dirty, s.checked, s.picture) = (None, false, None);
        }
        kept
    }

    fn adopt_all<M: GpuMemory>(&mut self, memory: &mut M, index: usize, addr: u32, len: u32) -> Result<Vec<usize>, String> {
        let mut others: Vec<usize> = (0..self.surfaces.len()).filter(|&i| i != index && self.surfaces[i].dirty_overlaps(addr, len)).collect();
        others.sort_by_key(|&i| self.surfaces[i].version);
        loop {
            let before = others.len();
            let mut left = Vec::new();
            for other in others {
                if !self.adopt(memory, index, other)? {
                    left.push(other);
                }
            }
            others = left;
            if others.is_empty() || others.len() == before {
                return Ok(others);
            }
        }
    }

    fn adopt<M: GpuMemory>(&mut self, memory: &mut M, index: usize, other: usize) -> Result<bool, String> {
        let (s, o) = (&self.surfaces[index], &self.surfaces[other]);
        if matches!((s.kind, o.kind), (Kind::Color(_), Kind::Color(_))) && (s.kind != o.kind || s.tiled != o.tiled) && crate::exact_with(crate::speedup::TILES) {
            return self.reinterpret(index, other);
        }
        if s.kind != o.kind || !s.tiled || !o.tiled || !crate::exact_with(crate::speedup::TILES) || s.width % 8 != 0 || o.width % 8 != 0 || s.height % 8 != 0 || o.height % 8 != 0 {
            return Ok(false);
        }
        let (across, other_across) = ((s.width / 8) as i64, (o.width / 8) as i64);
        let Some((first, last)) = o.dirty else { return Ok(false) };
        let tile = 64 * s.kind.bytes() as i64;
        let offset = s.addr as i64 - o.addr as i64;
        if offset % tile != 0 || first % 8 != 0 || last % 8 != 0 {
            return Ok(false);
        }
        let offset = offset / tile;
        let (start, end) = ((first / 8) as i64 * other_across, (last / 8) as i64 * other_across);
        let (start, end) = (start.max(offset), end.min(offset + (s.height / 8) as i64 * across));
        let (tile_bytes, row_bytes) = (tile as u32, s.row_bytes() * 8);
        let drawn_by_others = |from: u32, len: u32| self.surfaces.iter().enumerate().any(|(i, x)| i != index && i != other && x.dirty_overlaps(from, len));
        if start >= end || drawn_by_others(o.addr + start as u32 * tile_bytes, (end - start) as u32 * tile_bytes) {
            return Ok(false);
        }
        let (gone_from, gone_to) = (((start + other_across - 1) / other_across * 8) as u32, (end / other_across * 8) as u32);
        let left = match (first < gone_from, gone_to < last) {
            _ if gone_from >= gone_to => return Ok(false),
            (true, true) => return Ok(false),
            (true, false) => Some((first, gone_from)),
            (false, true) => Some((gone_to, last)),
            (false, false) => None,
        };
        let (from, to) = (((start - offset) / across * 8) as u32, ((end - offset + across - 1) / across * 8) as u32);
        let merged = match s.dirty {
            None => (from, to),
            Some((a, b)) if b >= from && to >= a => (a.min(from), b.max(to)),
            Some(_) => return Ok(false),
        };
        let mut partial = Vec::new();
        for (row, filled) in [(from, (start - offset) % across == 0), (to - 8, (end - offset) % across == 0)] {
            if filled || partial.contains(&row) {
                continue;
            }
            if drawn_by_others(s.addr + row / 8 * row_bytes, row_bytes) {
                return Ok(false);
            }
            if !s.dirty.is_some_and(|(a, b)| a <= row && row + 8 <= b) {
                partial.push(row);
            }
        }
        let (kind, other_height, height, addr, size, texture) = (s.kind, o.height as i64, s.height as i64, s.addr, s.size(), s.texture);
        if !partial.is_empty() {
            if !self.worker.here() {
                return Ok(false);
            }
            let mut bytes = vec![0; size as usize];
            memory.read(addr, &mut bytes);
            flush_clears(Some(texture));
            self.upload(index, &bytes, &partial.iter().map(|&row| (row, row + 8)).collect::<Vec<_>>());
        }
        let framebuffers = match kind {
            _ if vulkan() => None,
            Kind::Color(_) => Some((self.framebuffer(Some(other), None)?, self.framebuffer(Some(index), None)?, glow::COLOR_BUFFER_BIT)),
            Kind::Depth(_) => Some((self.framebuffer(None, Some(other))?, self.framebuffer(None, Some(index))?, glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT)),
        };
        let quarters = self.quarters as i64;
        let up = |length: i64| (length * quarters / 4) as i32;
        let rect = |(x, y): (i64, i64), (to_x, to_y): (i64, i64), (wide, high): (i64, i64)| [up(x), up(other_height - y - high), up(to_x), up(height - to_y - high), up(wide), up(high)];
        let rects: Vec<[i32; 6]> = if across == other_across && [start, end, offset].iter().all(|at| at % across == 0) {
            vec![rect((0, start / across * 8), (0, (start - offset) / across * 8), (across * 8, (end - start) / across * 8))]
        } else {
            let mut rects = Vec::new();
            let mut at = start;
            while at < end {
                let target = at - offset;
                let next = end.min((at / other_across + 1) * other_across).min((target / across + 1) * across + offset);
                rects.push(rect((at % other_across * 8, at / other_across * 8), (target % across * 8, target / across * 8), ((next - at) * 8, 8)));
                at = next;
            }
            rects
        };
        let gl = self.gl;
        let textures = (self.surfaces[other].texture, self.surfaces[index].texture);
        self.worker.post_keeping(move || {
            let Some((source, target, mask)) = framebuffers else {
                #[cfg(feature = "vulkan")]
                if let Err(error) = vk(|vk| vk.copy_rects(textures.0, textures.1, &rects)) {
                    log::error!("Vulkan could not take a drawing's tiles, {error}");
                }
                return;
            };
            flush_clears(Some(textures.0));
            flush_clears(Some(textures.1));
            disturb();
            unsafe {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(source));
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(target));
                gl.disable(glow::SCISSOR_TEST);
                gl.color_mask(true, true, true, true);
                gl.depth_mask(true);
                gl.stencil_mask(0xFF);
                for [x, y, to_x, to_y, wide, high] in rects {
                    gl.blit_framebuffer(x, y, x + wide, y + high, to_x, to_y, to_x + wide, to_y + high, mask, glow::NEAREST);
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
        });
        let o = &mut self.surfaces[other];
        o.dirty = left;
        o.checked = false;
        o.stale = true;
        let row = o.row_bytes() as usize;
        if let Some(rows) = o.shadow.get_mut(gone_from as usize * row..gone_to as usize * row) {
            rows.iter_mut().for_each(|byte| *byte = !*byte);
        }
        o.picture = None;
        let s = &mut self.surfaces[index];
        s.dirty = Some(merged);
        s.picture = None;
        s.version = next_version();
        Ok(true)
    }

    fn reinterpret(&mut self, index: usize, other: usize) -> Result<bool, String> {
        let (s, o) = (&self.surfaces[index], &self.surfaces[other]);
        let Some((first, last)) = o.dirty else { return Ok(false) };
        let unit = |x: &Surface| x.row_bytes() * if x.tiled { 8 } else { 1 };
        let lo = (o.addr + first * o.row_bytes()).max(s.addr);
        let hi = (o.addr + last * o.row_bytes()).min(s.addr + s.size());
        if self.scaled() || lo >= hi || (lo - s.addr) % unit(s) != 0 || (hi - s.addr) % unit(s) != 0 || (lo - o.addr) % unit(o) != 0 || (hi - o.addr) % unit(o) != 0 {
            return Ok(false);
        }
        let (from, to) = ((lo - s.addr) / s.row_bytes(), (hi - s.addr) / s.row_bytes());
        let (gone_from, gone_to) = ((lo - o.addr) / o.row_bytes(), (hi - o.addr) / o.row_bytes());
        let left = match (first < gone_from, gone_to < last) {
            (true, true) => return Ok(false),
            (true, false) => Some((first, gone_from)),
            (false, true) => Some((gone_to, last)),
            (false, false) => None,
        };
        let merged = match s.dirty {
            None => (from, to),
            Some((a, b)) if b >= from && to >= a => (a.min(from), b.max(to)),
            Some(_) => return Ok(false),
        };
        let shape = |x: &Surface| {
            let Kind::Color(format) = x.kind else { unreachable!() };
            ([x.width as i32, x.height as i32, x.kind.bytes() as i32, format_index(format)], x.tiled as i32, x.texture)
        };
        let ((target_shape, target_tiled, target), (source_shape, source_tiled, source)) = (shape(s), shape(o));
        let delta = (lo - o.addr) as i32 - (from * s.row_bytes()) as i32;
        let program = match self.reinterpreter {
            Some(program) => program,
            None => {
                let program = if self.worker.here() {
                    self.compute(REINTERPRET_SOURCE)?
                } else {
                    let worker = self.worker.clone();
                    worker.run(|| self.compute(REINTERPRET_SOURCE))?
                };
                self.reinterpreter = Some(program);
                program
            }
        };
        let gl = self.gl;
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                let values: [(&str, &[i32]); 5] = [("target_shape", &target_shape), ("source_shape", &source_shape), ("tiled", &[target_tiled, source_tiled]), ("rows", &[from as i32, (to - from) as i32]), ("delta", &[delta])];
                if let Err(error) = vk(|vk| vk.dispatch(program, [source, target], &values, ((target_shape[0] as u32).div_ceil(8), (to - from).div_ceil(8)), [0, target_shape[1] - to as i32, target_shape[0], (to - from) as i32])) {
                    log::error!("Vulkan could not reinterpret a drawing, {error}");
                }
                return;
            }
            flush_clears(Some(source));
            flush_clears(Some(target));
            disturb();
            unsafe {
                gl.use_program(Some(program));
                let location = |name: &str| gl.get_uniform_location(program, name);
                gl.uniform_4_i32_slice(location("target_shape").as_ref(), &target_shape);
                gl.uniform_4_i32_slice(location("source_shape").as_ref(), &source_shape);
                gl.uniform_2_i32(location("tiled").as_ref(), target_tiled, source_tiled);
                gl.uniform_2_i32(location("rows").as_ref(), from as i32, (to - from) as i32);
                gl.uniform_1_i32(location("delta").as_ref(), delta);
                gl.bind_image_texture(0, Some(source), 0, false, 0, glow::READ_ONLY, glow::RGBA8);
                gl.bind_image_texture(1, Some(target), 0, false, 0, glow::WRITE_ONLY, glow::RGBA8);
                gl.dispatch_compute((target_shape[0] as u32).div_ceil(8), (to - from).div_ceil(8), 1);
                gl.memory_barrier(glow::ALL_BARRIER_BITS);
            }
        });
        let o = &mut self.surfaces[other];
        (o.dirty, o.checked, o.stale, o.shadow, o.picture) = (left, false, true, Vec::new(), None);
        let s = &mut self.surfaces[index];
        (s.dirty, s.picture, s.version) = (Some(merged), None, next_version());
        Ok(true)
    }

    fn upload(&mut self, index: usize, bytes: &[u8], ranges: &[(u32, u32)]) {
        let _timed = timed(2);
        self.surfaces[index].version = next_version();
        let s = &self.surfaces[index];
        let (width, height, kind, tiled, mut texture) = (s.width, s.height, s.kind, s.tiled, s.texture);
        if self.scaled() {
            match unsafe { self.native(matches!(kind, Kind::Depth(_)), width, height) } {
                Ok((native, _)) => texture = native,
                Err(error) => log::error!("could not upload a surface drawn bigger, {error}"),
            }
        }
        let pixels = (width * height) as usize;
        let rows = || ranges.iter().flat_map(|&(from, to)| from..to);
        let part = |staging: &[u8], (from, to): (u32, u32)| {
            let (top, count) = ((height - to) as i32, (to - from) as i32);
            (top, count, staging[(height - to) as usize * width as usize * 4..(height - from) as usize * width as usize * 4].to_vec())
        };
        disturb();
        let gl = &self.gl;
        match kind {
            Kind::Color(format) => {
                let bpp = format.bytes_per_pixel();
                let mut staging = vec![0u8; pixels * 4];
                for y in rows() {
                    for x in 0..width {
                        let at = pixel_offset(tiled, x, y, width, bpp as u32);
                        let out = (((height - 1 - y) * width + x) * 4) as usize;
                        staging[out..out + 4].copy_from_slice(&format.decode(&bytes[at..at + bpp]));
                    }
                }
                #[cfg(feature = "vulkan")]
                if vulkan() {
                    for &range in ranges {
                        let (top, count, rows) = part(&staging, range);
                        if let Err(error) = vk(|vk| vk.upload_to(texture, 0, 0, (0, top as u32, width, count as u32), &rows)) {
                            log::error!("Vulkan could not upload a surface, {error}");
                        }
                    }
                    return self.up_from_native(index, ranges);
                }
                unsafe {
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    for &range in ranges {
                        let (top, count, rows) = part(&staging, range);
                        gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, top, width as i32, count, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&rows)));
                    }
                }
            }
            Kind::Depth(sample) => {
                let mut staging = vec![0u8; pixels * 4];
                for y in rows() {
                    for x in 0..width {
                        let at = morton_offset(x, y, width, sample) as usize;
                        let (depth, stencil) = match sample {
                            2 => {
                                let d16 = u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u64;
                                (((d16 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32, 0)
                            }
                            3 => (u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0]), 0),
                            _ => {
                                let word = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                                (word & 0xFF_FFFF, word >> 24)
                            }
                        };
                        let out = (((height - 1 - y) * width + x) * 4) as usize;
                        staging[out..out + 4].copy_from_slice(&(depth << 8 | stencil).to_ne_bytes());
                    }
                }
                #[cfg(feature = "vulkan")]
                if vulkan() {
                    for &range in ranges {
                        let (top, count, rows) = part(&staging, range);
                        if let Err(error) = vk(|vk| vk.upload_depth(texture, top as u32, (width, count as u32), &rows)) {
                            log::error!("Vulkan could not upload a depth surface, {error}");
                        }
                    }
                    return self.up_from_native(index, ranges);
                }
                unsafe {
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    for &range in ranges {
                        let (top, count, rows) = part(&staging, range);
                        gl.tex_sub_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            0,
                            top,
                            width as i32,
                            count,
                            glow::DEPTH_STENCIL,
                            glow::UNSIGNED_INT_24_8,
                            glow::PixelUnpackData::Slice(Some(&rows)),
                        );
                    }
                }
            }
        }
        self.up_from_native(index, ranges);
    }

    fn up_from_native(&mut self, index: usize, ranges: &[(u32, u32)]) {
        if self.scaled() {
            let height = self.surfaces[index].height;
            let rows: Vec<(u32, u32)> = ranges.iter().map(|&(from, to)| (height - to, to - from)).collect();
            if let Err(error) = unsafe { self.through_native(index, true, &rows) } {
                log::error!("could not upload a surface drawn bigger, {error}");
            }
        }
    }

    fn clear(&mut self, index: usize, pixel: &[u8]) -> Result<(), String> {
        let _timed = timed(3);
        self.surfaces[index].version = next_version();
        let kind = self.surfaces[index].kind;
        let framebuffer = match kind {
            Kind::Color(_) => self.framebuffer(Some(index), None)?,
            Kind::Depth(_) => self.framebuffer(None, Some(index))?,
        };
        let (texture, pixel) = (self.surfaces[index].texture, pixel.to_vec());
        let gl = self.gl;
        let deferred = !self.worker.here();
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                let _ = (deferred, framebuffer);
                vk(|vk| vk.clear(texture, kind, &pixel));
                return;
            }
            local(|local| {
                local.clears.retain(|clear| clear.texture != texture);
                if deferred {
                    local.clears.push(Clear { texture, framebuffer, kind, pixel });
                    return;
                }
                local.disturbed = true;
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                    clear_bound(&gl, kind, &pixel);
                }
            })
        });
        Ok(())
    }

    pub(crate) fn filled(&mut self, addr: u32, bytes: &[u8]) -> Result<(), String> {
        let _timed = timed(11);
        self.current()?;
        let end = addr as u64 + bytes.len() as u64;
        for index in 0..self.surfaces.len() {
            let surface = &self.surfaces[index];
            if !surface.overlaps(addr, bytes.len() as u32) {
                continue;
            }
            let size = surface.size() as usize;
            if surface.addr < addr || surface.addr as u64 + size as u64 > end {
                self.surfaces[index].checked = false;
                continue;
            }
            let offset = (surface.addr - addr) as usize;
            let filled = &bytes[offset..offset + size];
            let bpp = surface.kind.bytes() as usize;
            let uniform = filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]);
            if !uniform {
                let surface = &mut self.surfaces[index];
                surface.dirty = None;
                surface.checked = false;
                continue;
            }
            let pixel = filled[..bpp].to_vec();
            self.clear(index, &pixel)?;
            let surface = &mut self.surfaces[index];
            surface.shadow.clear();
            surface.shadow.extend_from_slice(&bytes[offset..offset + size]);
            surface.dirty = None;
            surface.checked = false;
            surface.picture = None;
        }
        Ok(())
    }

    pub(crate) fn fill_only(&mut self, addr: u32, len: u32, pattern: &[u8]) -> Result<bool, String> {
        if !crate::fast_with(crate::speedup::CLEARS) {
            return Ok(false);
        }
        let Some(index) = self.surfaces.iter().position(|s| s.addr == addr && s.size() == len) else { return Ok(false) };
        let bpp = self.surfaces[index].kind.bytes() as usize;
        if !bpp.is_multiple_of(pattern.len()) {
            return Ok(false);
        }
        let pixel: Vec<u8> = pattern.iter().copied().cycle().take(bpp).collect();
        self.current()?;
        self.clear(index, &pixel)?;
        let surface = &mut self.surfaces[index];
        crate::mark_drawn(surface.addr, surface.size());
        surface.dirty = Some((0, surface.height));
        surface.checked = false;
        surface.picture = None;
        let end = addr as u64 + len as u64;
        for (other, s) in self.surfaces.iter_mut().enumerate() {
            if other != index && s.dirty.is_some() && s.addr >= addr && s.addr as u64 + s.size() as u64 <= end {
                (s.dirty, s.picture) = (None, None);
            }
        }
        Ok(true)
    }

    pub(crate) fn prepare_read<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, texture: Option<&crate::raster::DrawnTexture>) -> Result<(), String> {
        if self.surfaces.iter().any(|s| s.dirty_overlaps(addr, len)) {
            let details = match texture {
                Some(t) => format!("a {}x{} {:?} texture", t.width, t.height, t.format),
                None => "a texture in a format no drawing has".to_owned(),
            };
            left_to_cpu("a texture read", addr, len, details, &self.surfaces);
            sync_why("sync to read");
            self.sync(memory, addr, len)?;
        }
        Ok(())
    }

    pub(crate) fn before_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, width: u32) -> Result<(), String> {
        let end = addr as u64 + len as u64;
        let (dropped, mut partial): (Vec<usize>, Vec<usize>) = (0..self.surfaces.len())
            .filter(|&i| {
                let s = &self.surfaces[i];
                s.dirty_overlaps(addr, len) && (s.addr < addr || s.addr as u64 + s.size() as u64 > end)
            })
            .partition(|&i| matches!(self.surfaces[i].kind, Kind::Depth(_)) && crate::fast_with(crate::speedup::CLEARS));
        for index in dropped {
            let s = &mut self.surfaces[index];
            s.shadow.resize(s.size() as usize, 0);
            memory.read(s.addr, &mut s.shadow);
            (s.dirty, s.checked, s.picture) = (None, false, None);
        }
        let gpu_only = crate::fast_with(crate::speedup::CLEARS) && self.surfaces.iter().find(|s| s.addr == addr && s.size() == len).is_some_and(|s| s.kind.bytes().is_multiple_of(width));
        partial.retain(|&index| {
            let took = self.fill_takes_rows(index, addr, end);
            if took && !gpu_only {
                let s = &mut self.surfaces[index];
                (s.stale, s.checked, s.shadow) = (true, false, Vec::new());
            }
            !took
        });
        if !partial.is_empty() {
            self.write_back(memory, partial)?;
        }
        Ok(())
    }

    fn fill_takes_rows(&mut self, index: usize, addr: u32, end: u64) -> bool {
        let s = &mut self.surfaces[index];
        let Some((first, last)) = s.dirty else { return false };
        let (rows, size) = (if s.tiled { 8 } else { 1 }, s.size() as i64);
        let unit = (s.row_bytes() * rows) as i64;
        let (from, to) = (addr as i64 - s.addr as i64, end as i64 - s.addr as i64);
        if !matches!(s.kind, Kind::Color(_)) || (from > 0 && from % unit != 0) || (to < size && to % unit != 0) {
            return false;
        }
        let (from, to) = (from.max(0) as u32 / unit as u32 * rows, if to >= size { s.height } else { to as u32 / unit as u32 * rows });
        s.dirty = match (from <= first, to >= last) {
            (true, true) => None,
            (true, false) if to > first => Some((to, last)),
            (false, true) if from < last => Some((first, from)),
            _ => return false,
        };
        true
    }

    pub(crate) fn drawn_over(&self, ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
        self.surfaces.iter().filter(|s| s.dirty.is_some()).map(|s| (s.addr, s.size())).filter(|range| ranges.contains(range)).collect()
    }

    pub(crate) fn forget<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        self.surfaces.iter_mut().for_each(|s| s.dirty = None);
        let all: Vec<usize> = (0..self.surfaces.len()).collect();
        self.let_go_of(memory, &all)?;
        (self.fragment, self.stamped, self.tables) = (None, None, None);
        Ok(())
    }

    pub(crate) fn before_overwrite<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        let end = addr as u64 + len as u64;
        for s in &mut self.surfaces {
            let Some((start, stop)) = s.dirty else { continue };
            let (from, to) = (s.addr as u64 + (start * s.row_bytes()) as u64, s.addr as u64 + (stop * s.row_bytes()) as u64);
            if addr as u64 <= from && to <= end {
                s.dirty = None;
                s.shadow = Vec::new();
                s.picture = None;
            }
        }
        sync_why("sync before overwriting");
        self.sync(memory, addr, len)
    }

    pub(crate) fn flush<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        if !self.worker.here() {
            let worker = self.worker.clone();
            wait_from("flush");
            return worker.run(|| self.flush(memory));
        }
        let dirty = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].dirty.is_some()).collect();
        self.write_back(memory, dirty)?;
        self.end_batch();
        Ok(())
    }

    fn end_batch(&mut self) {
        for surface in &mut self.surfaces {
            surface.checked = false;
        }
        #[cfg(feature = "vulkan")]
        if vulkan() {
            self.worker.post_keeping(|| {
                if let Err(error) = vk(|vk| vk.send()) {
                    log::error!("Vulkan could not send a batch, {error}");
                }
            });
        }
        self.flushes += 1;
        let flushes = self.flushes;
        if flushes.is_multiple_of(60) && std::env::var_os("ZAKURO_GLES_TIMES").is_some() {
            report_times();
        }
        if counts_draws() && flushes.is_multiple_of(DRAW_COUNT_FLUSHES) {
            DRAW_COUNTS.report();
        }
        if flushes.is_multiple_of(600) {
            log::debug!("{} surfaces, {} textures, {} programs", self.surfaces.len(), self.textures.len(), self.programs.len());
        }
        if flushes.is_multiple_of(120) && self.room_made.is_none_or(|at| flushes - at > self.room_wait) {
            if let Some((available, low)) = memory_available_mib().filter(|&(mib, low)| mib < low) {
                let most = if programs::low_ram() && available < 64 { 600 } else { 9600 };
                self.room_wait = if self.room_made.is_some() && available < self.room_left + 32 { (self.room_wait * 2).min(most) } else { 600 };
                self.room_left = available;
                self.make_room(&format!("{available} MiB of memory left, under {low}"));
            }
        }
        let mut gone = Vec::new();
        self.textures.retain(|_, texture| {
            let replaced = Arc::strong_count(&texture.token) == 1;
            let keep = flushes - texture.used < TEXTURE_KEEP_FLUSHES && !replaced;
            if !keep {
                gone.extend([Some(texture.texture), texture.alpha].into_iter().flatten());
            }
            keep
        });
        if !gone.is_empty() {
            let gl = self.gl;
            self.worker.post_keeping(move || {
                disturb();
                for texture in gone {
                    unsafe { delete_texture(&gl, texture) };
                }
            });
        }
    }

    fn make_room(&mut self, why: &str) {
        if self.room_made == Some(self.flushes) {
            return;
        }
        self.room_made = Some(self.flushes);
        if self.scaled() {
            self.retire_at = self.flushes;
        }
        let mut textures = Vec::new();
        let flushes = self.flushes;
        self.textures.retain(|_, texture| {
            let keep = texture.used == flushes;
            if !keep {
                textures.extend([Some(texture.texture), texture.alpha].into_iter().flatten());
            }
            keep
        });
        let recent = self.flushes.saturating_sub(PROGRAM_KEEP_FLUSHES);
        let mut programs = Vec::new();
        let used = &self.program_used;
        self.programs.retain(|_, program| {
            let keep = used.get(program).is_some_and(|&at| at >= recent);
            if !keep {
                programs.push(*program);
            }
            keep
        });
        for program in &programs {
            self.program_used.remove(program);
            self.fingerprints.1.remove(program);
        }
        self.fragment = None;
        self.stamped = None;
        log::warn!("{why}: letting go of {} textures, {} programs and the vertex arrays kept on the GPU", textures.len(), programs.len());
        let gl = self.gl;
        self.worker.post_keeping(move || {
            disturb();
            local(|local| {
                local.resident.buffers.clear();
                for (buffer, _, _) in local.resident.slabs.drain(..) {
                    unsafe { gl.delete_buffer(buffer) };
                }
                (local.resident.bytes, local.resident.filled) = (0, 0);
                (local.cache.resident, local.cache.stride) = (None, None);
            });
            unsafe {
                textures.into_iter().for_each(|texture| delete_texture(&gl, texture));
                programs.into_iter().for_each(|program| delete_program(&gl, program));
                gl.finish();
            }
            programs::trim_heap();
        });
    }

    pub(crate) fn cpu_wrote(&mut self, addr: u32, len: u32) {
        self.surfaces.iter_mut().filter(|s| s.overlaps(addr, len)).for_each(|s| s.checked = false);
    }

    pub(crate) fn sync<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        if !self.surfaces.iter().any(|s| s.dirty_overlaps(addr, len)) {
            self.surfaces.iter_mut().filter(|s| s.overlaps(addr, len)).for_each(|s| s.checked = false);
            return Ok(());
        }
        if !self.worker.here() {
            let worker = self.worker.clone();
            wait_from(SYNC_WHY.with(|cell| cell.replace("sync")));
            return worker.run(|| self.sync(memory, addr, len));
        }
        let overlapping: Vec<usize> = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].overlaps(addr, len)).collect();
        let dirty: Vec<usize> = overlapping.iter().copied().filter(|&i| self.surfaces[i].dirty_overlaps(addr, len)).collect();
        self.write_back(memory, dirty)?;
        for i in overlapping {
            self.surfaces[i].checked = false;
        }
        Ok(())
    }

    fn graphics(&self, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
        link(&self.gl, vertex, fragment)
    }

    pub(crate) fn present(&mut self, shown: [Option<(crate::PanelImage, [i32; 4])>; 2], cursor: Option<(i32, i32)>, overlays: Vec<Arc<crate::Overlay>>, smooth: bool, interpolate: Option<crate::Timing>, ticks_since_last: u32) {
        let hold = Hold { ticks_since_last, swaps: held_swaps(interpolate) };
        DrawCounts::add(&DRAW_COUNTS.presents, 1);
        if self.precache.is_some() {
            self.precache_some(std::time::Duration::from_millis(100));
        }
        #[cfg(feature = "vulkan")]
        if self.kept_pipelines.is_some() {
            self.make_kept_pipelines(std::time::Duration::from_millis(100));
        }
        let mut parts = Vec::new();
        for (index, item) in shown.into_iter().enumerate() {
            let Some((image, area)) = item else { continue };
            match image {
                crate::PanelImage::Gpu(screen) => {
                    let (width, height) = screen.size;
                    let found = self.surfaces.iter().find(|s| {
                        s.addr == screen.addr && s.width == width && s.height == height && s.kind == Kind::Color(screen.format) && !s.tiled
                    });
                    if let Some(s) = found {
                        let up = |length: u32| self.up(length) as i32;
                        let screen = [up(screen.rows.1), up(screen.columns), up(s.height), up(screen.rows.0)];
                        let top = index == 0;
                        let smooth = smooth && (top || self.scaled());
                        let mid = self.mids.iter().flatten().find(|mid| top && mid.addr == s.addr && mid.version == Some(s.version)).map(|mid| mid.texture);
                        parts.push(Part::Surface { texture: s.texture, screen, area, smooth, top, picture: interpolate.filter(|_| top).map(|timing| (s.version, timing)), mid });
                    }
                }
                crate::PanelImage::Pixels(pixels, width, height) => parts.push(Part::Pixels { index, pixels, width, height, area, smooth: smooth && index == 0 }),
            }
        }
        if let Some((x, y)) = cursor {
            parts.push(Part::Cursor { x, y });
        }
        parts.extend(overlays.into_iter().map(Part::Overlay));
        let held = std::time::Instant::now();
        panel_hold().begin(held);
        while self.presenting.load(std::sync::atomic::Ordering::Acquire) >= 2 {
            std::thread::park_timeout(std::time::Duration::from_millis(2));
        }
        panel_hold().end(std::time::Instant::now());
        crate::PANEL_HELD.fetch_add(held.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        self.presenting.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        begin_showing();
        let (presenting, waiter) = (self.presenting.clone(), std::thread::current());
        let gl = self.gl;
        self.worker.post_now(move || {
            let mut parts = parts;
            #[cfg(feature = "vulkan")]
            let mut reads = Vec::new();
            for (_index, part) in parts.iter_mut().enumerate() {
                if let Part::Surface { texture, .. } = part {
                    flush_clears(Some(*texture));
                }
                #[cfg(feature = "vulkan")]
                if let (true, Part::Surface { texture, top, .. }) = (vulkan(), part) {
                    match unsafe { mirrored(&gl, *texture, !*top as usize) } {
                        Some(mirror) => *texture = mirror,
                        None => match unsafe { plane_later(&gl, *texture) } {
                            Some((read, plane)) => reads.push((_index, read, Some(plane))),
                            None => match vk(|vk| vk.read_later(*texture)) {
                                Ok(read) => reads.push((_index, read, None)),
                                Err(error) => log::error!("Vulkan could not show a screen, {error}"),
                            },
                        },
                    }
                }
            }
            sim_present(&gl);
            #[cfg(feature = "vulkan")]
            if !reads.is_empty() || late_done().is_some() {
                if let Err(error) = vk(|vk| vk.send()) {
                    log::error!("Vulkan could not send its work, {error}");
                }
                LATE.with_borrow_mut(|late| late.push_back(Late { parts, reads, hold, presenting, waiter }));
                return;
            }
            show_counted(gl, parts, hold, &presenting, &waiter);
        });
    }

    pub(crate) fn present_again(&mut self, interpolate: Option<crate::Timing>) {
        let Some(swaps) = held_swaps(interpolate) else { return };
        let gl = self.gl;
        begin_showing();
        self.worker.post_now(move || {
            if let Err(error) = show_again(gl, swaps) {
                log::error!("could not show the screens again, {error}");
            }
            finish_showing();
        });
    }

    fn read_depth(&mut self, index: usize, native: Option<glow::Texture>, (x, y, w, h): (i32, i32, i32, i32), data: &mut [u8]) -> Result<(), String> {
        let _timed = timed(4);
        disturb();
        let (depth, stencil, empty) = match self.packers {
            Some(packers) => packers,
            None => {
                let depth = self.graphics(PACK_VERTEX_SOURCE, PACK_DEPTH_SOURCE)?;
                let stencil = self.graphics(PACK_VERTEX_SOURCE, PACK_STENCIL_SOURCE)?;
                let empty = unsafe { self.gl.create_vertex_array()? };
                self.packers = Some((depth, stencil, empty));
                (depth, stencil, empty)
            }
        };
        let gl = &self.gl;
        let surface = &mut self.surfaces[index];
        let (width, height, texture) = (surface.width as i32, surface.height as i32, native.unwrap_or(surface.texture));
        let with_stencil = surface.kind == Kind::Depth(4);
        unsafe {
            let (_, framebuffer) = match surface.packed {
                Some(made) => made,
                None => {
                    let packed = gl.create_texture()?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(packed));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width, height);
                    let framebuffer = gl.create_framebuffer()?;
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                    gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(packed), 0);
                    surface.packed = Some((packed, framebuffer));
                    (packed, framebuffer)
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.viewport(0, 0, width, height);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(x, y, w, h);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.bind_vertex_array(Some(empty));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.color_mask(true, true, true, true);
            gl.clear_buffer_f32_slice(glow::COLOR, 0, &[0.0; 4]);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::DEPTH_STENCIL_TEXTURE_MODE, glow::DEPTH_COMPONENT as i32);
            let pending = timed(15);
            if pending.is_some() {
                gl.finish();
            }
            drop(pending);
            let pass = timed(12);
            gl.use_program(Some(depth));
            gl.uniform_1_i32(gl.get_uniform_location(depth, "depth").as_ref(), 0);
            gl.color_mask(true, true, true, false);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if pass.is_some() {
                gl.finish();
            }
            drop(pass);
            if with_stencil {
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::DEPTH_STENCIL_TEXTURE_MODE, glow::STENCIL_INDEX as i32);
                let pass = timed(13);
                gl.use_program(Some(stencil));
                gl.uniform_1_i32(gl.get_uniform_location(stencil, "stencil").as_ref(), 0);
                gl.color_mask(false, false, false, true);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::DEPTH_STENCIL_TEXTURE_MODE, glow::DEPTH_COMPONENT as i32);
                if pass.is_some() {
                    gl.finish();
                }
                drop(pass);
            }
            let _pass = timed(14);
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.read_buffer(glow::COLOR_ATTACHMENT0);
            gl.read_pixels(x, y, w, h, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(data)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
        Ok(())
    }

    fn write_back<M: GpuMemory>(&mut self, memory: &mut M, mut dirty: Vec<usize>) -> Result<(), String> {
        if dirty.is_empty() {
            return Ok(());
        }
        if !self.worker.here() {
            let worker = self.worker.clone();
            wait_from("write_back");
            return worker.run(|| self.write_back(memory, dirty));
        }
        let _timed = timed(5);
        sim_wait(&self.gl);
        self.current()?;
        dirty.sort_by_key(|&i| self.surfaces[i].version);
        for index in dirty {
            let s = &self.surfaces[index];
            let (width, height, tiled, kind, texture) = (s.width, s.height, s.tiled, s.kind, s.texture);
            let (first, last) = s.dirty.unwrap_or((0, height));
            let (addr, size) = (s.addr, s.size() as usize);
            let (from, to) = (first as usize * s.row_bytes() as usize, (last as usize * s.row_bytes() as usize).min(size - s.tail_gap as usize));
            let written = s.shadow.len() == size
                && match memory.slice(addr + from as u32, to - from) {
                    Some(now) => now != &s.shadow[from..to],
                    None => {
                        let mut now = vec![0u8; to - from];
                        memory.read(addr + from as u32, &mut now);
                        now != s.shadow[from..to]
                    }
                };
            if written {
                log::debug!("the CPU wrote over 0x{addr:08X} since it was drawn, the drawing stays out of memory");
                let surface = &mut self.surfaces[index];
                (surface.dirty, surface.checked, surface.picture) = (None, false, None);
                continue;
            }
            let mut data = vec![0u8; (width * height * 4) as usize];
            let native = if self.scaled() { Some(unsafe { self.through_native(index, false, &[(0, height)])? }) } else { None };
            let _ = texture;
            match kind {
                #[cfg(feature = "vulkan")]
                Kind::Color(_) if vulkan() => data = vk(|vk| vk.read(native.map_or(texture, |(native, _)| native), 4))?,
                #[cfg(feature = "vulkan")]
                Kind::Depth(_) if vulkan() => data = vk(|vk| vk.read_depth(native.map_or(texture, |(native, _)| native)))?,
                Kind::Color(_) => {
                    let framebuffer = match native {
                        Some((_, framebuffer)) => framebuffer,
                        None => self.framebuffer(Some(index), None)?,
                    };
                    disturb();
                    let gl = &self.gl;
                    unsafe {
                        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
                        gl.read_buffer(glow::COLOR_ATTACHMENT0);
                        gl.read_pixels(0, 0, width as i32, height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut data)));
                        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
                    }
                }
                Kind::Depth(_) => self.read_depth(index, native.map(|(texture, _)| texture), (0, 0, width as i32, height as i32), &mut data)?,
            }
            let s = &self.surfaces[index];
            let bpp = kind.bytes() as usize;
            let mut bytes = vec![0u8; (width * height) as usize * bpp];
            let rows = (first, last);
            match kind {
                Kind::Color(ColorFormat::Rgba8) => store_rows::<4>(&data, &mut bytes, width, height, tiled, rows, |p| [p[3], p[2], p[1], p[0]]),
                Kind::Color(ColorFormat::Rgb8) => store_rows::<3>(&data, &mut bytes, width, height, tiled, rows, |p| [p[2], p[1], p[0]]),
                Kind::Color(format) => store_rows::<2>(&data, &mut bytes, width, height, tiled, rows, |p| {
                    let mut out = [0; 2];
                    format.encode(p, &mut out);
                    out
                }),
                Kind::Depth(sample) => {
                    for y in first..last {
                        for x in 0..width {
                            let at = (((height - 1 - y) * width + x) * 4) as usize;
                            let out = morton_offset(x, y, width, sample) as usize;
                            let d24 = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0]);
                            match sample {
                                2 => {
                                    let d16 = ((d24 as u64 * 0xFFFF + 0x7F_FFFF) / 0xFF_FFFF) as u16;
                                    bytes[out..out + 2].copy_from_slice(&d16.to_le_bytes());
                                }
                                3 => bytes[out..out + 3].copy_from_slice(&d24.to_le_bytes()[..3]),
                                _ => bytes[out..out + 4].copy_from_slice(&(d24 | (data[at + 3] as u32) << 24).to_le_bytes()),
                            }
                        }
                    }
                }
            }
            let row = s.row_bytes() as usize;
            let end = (last as usize * row).min(bytes.len() - s.tail_gap as usize);
            memory.write(addr + (first as usize * row) as u32, &bytes[first as usize * row..end]);
            let (written, to) = (addr as usize + first as usize * row, addr as usize + end);
            for (i, x) in self.surfaces.iter_mut().enumerate() {
                let (at, row) = (x.addr as usize, x.row_bytes() as usize);
                let Some((a, b)) = x.dirty.filter(|_| i != index && x.shadow.len() == x.size() as usize) else { continue };
                let (from, until) = (written.max(at + a as usize * row), to.min(at + b as usize * row));
                if from < until {
                    x.shadow[from - at..until - at].copy_from_slice(&bytes[from - addr as usize..until - addr as usize]);
                }
            }
            if (first, last) != (0, height) {
                memory.read(addr, &mut bytes);
            }
            let surface = &mut self.surfaces[index];
            surface.shadow = bytes;
            surface.dirty = None;
        }
        self.end_batch();
        Ok(())
    }

    fn texture(&mut self, bound: &BoundTexture) -> Result<(glow::Texture, Option<glow::Texture>), String> {
        let _timed = timed(6);
        if let Some(material) = &bound.replacement {
            if let Some(texture) = self.replacement(material)? {
                return Ok((texture, None));
            }
        }
        let key = Arc::as_ptr(&bound.token) as usize;
        if let Some(texture) = self.textures.get_mut(&key) {
            texture.used = self.flushes;
            return Ok((texture.texture, texture.alpha));
        }
        if bound.texels.is_empty() && bound.packed.is_none() {
            return Err("the texture's bytes were let go of".into());
        }
        let texture = self.texture_name()?;
        let alpha = match bound.packed {
            Some((Packing::Etc1A4, _)) => Some(self.texture_name()?),
            _ => None,
        };
        let (gl, texels, packed, width, height, levels, cube) = (self.gl, bound.texels.clone(), bound.packed.clone(), bound.width as i32, bound.height as i32, bound.levels as i32, bound.cube);
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                use glow::{GREEN, ONE, RED, ZERO};
                let (internal, swizzle, bytes_each, bytes) = match &packed {
                    Some((Packing::Rgb565, bytes)) => (glow::RGB565, None, 2, &bytes[..]),
                    Some((Packing::Rgba5551, bytes)) => (glow::RGB5_A1, None, 2, &bytes[..]),
                    Some((Packing::Rgba4, bytes)) => (glow::RGBA4, None, 2, &bytes[..]),
                    Some((Packing::Luminance, bytes)) => (glow::R8, Some([RED, RED, RED, ONE]), 1, &bytes[..]),
                    Some((Packing::Alpha, bytes)) => (glow::R8, Some([ZERO, ZERO, ZERO, RED]), 1, &bytes[..]),
                    Some((Packing::LuminanceAlpha, bytes)) => (glow::RG8, Some([RED, RED, RED, GREEN]), 2, &bytes[..]),
                    Some((Packing::Hilo, bytes)) => (glow::RG8, Some([ZERO, RED, GREEN, ONE]), 2, &bytes[..]),
                    Some((Packing::Etc1 | Packing::Etc1A4, _)) => {
                        log::error!("Vulkan has no ETC1 textures yet");
                        return;
                    }
                    None => (glow::RGBA8, None, 4, texels.as_flattened()),
                };
                let (width, height, levels) = (width as u32, height as u32, levels as u32);
                let mut parts = Vec::new();
                let mut at = 0;
                for layer in 0..if cube { 6 } else { 1 } {
                    for level in 0..levels {
                        let (width, height) = (width >> level, height >> level);
                        parts.push((level, layer, width, height, at));
                        at += (width * height) as usize * bytes_each;
                    }
                }
                if let Err(error) = vk(|vk| vk.storage(texture, internal, (width, height), levels, cube, swizzle).and_then(|_| vk.upload_levels(texture, &bytes[..at], &parts))) {
                    log::error!("Vulkan could not make a texture, {error}");
                }
                return;
            }
            disturb();
            unsafe {
                gl.bind_texture(if cube { glow::TEXTURE_CUBE_MAP } else { glow::TEXTURE_2D }, Some(texture));
                match packed {
                    Some((packing @ (Packing::Etc1 | Packing::Etc1A4), blocks)) => {
                        gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::COMPRESSED_RGB8_ETC2, width, height);
                        if let (Packing::Etc1A4, Some(alpha)) = (packing, alpha) {
                            gl.bind_texture(glow::TEXTURE_2D, Some(alpha));
                            gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::R8, width, height);
                        }
                        let mut at = 0;
                        for level in 0..levels {
                            let (width, height) = (width >> level, height >> level);
                            let (size, alphas) = ((width * height / 2) as usize, (width * height) as usize);
                            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                            gl.compressed_tex_sub_image_2d(glow::TEXTURE_2D, level, 0, 0, width, height, glow::COMPRESSED_RGB8_ETC2, glow::CompressedPixelUnpackData::Slice(&blocks[at..at + size]));
                            at += size;
                            if let (Packing::Etc1A4, Some(alpha)) = (packing, alpha) {
                                gl.bind_texture(glow::TEXTURE_2D, Some(alpha));
                                gl.tex_sub_image_2d(glow::TEXTURE_2D, level, 0, 0, width, height, glow::RED, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&blocks[at..at + alphas])));
                                at += alphas;
                            }
                        }
                    }
                    Some((packing, bytes)) => {
                        use glow::{GREEN, ONE, RED, ZERO};
                        let (internal, format, kind, swizzle, bytes_each) = match packing {
                            Packing::Rgb565 => (glow::RGB565, glow::RGB, glow::UNSIGNED_SHORT_5_6_5, None, 2),
                            Packing::Rgba5551 => (glow::RGB5_A1, glow::RGBA, glow::UNSIGNED_SHORT_5_5_5_1, None, 2),
                            Packing::Rgba4 => (glow::RGBA4, glow::RGBA, glow::UNSIGNED_SHORT_4_4_4_4, None, 2),
                            Packing::Luminance => (glow::R8, glow::RED, glow::UNSIGNED_BYTE, Some([RED, RED, RED, ONE]), 1),
                            Packing::Alpha => (glow::R8, glow::RED, glow::UNSIGNED_BYTE, Some([ZERO, ZERO, ZERO, RED]), 1),
                            Packing::LuminanceAlpha => (glow::RG8, glow::RG, glow::UNSIGNED_BYTE, Some([RED, RED, RED, GREEN]), 2),
                            Packing::Hilo => (glow::RG8, glow::RG, glow::UNSIGNED_BYTE, Some([ZERO, RED, GREEN, ONE]), 2),
                            Packing::Etc1 | Packing::Etc1A4 => unreachable!(),
                        };
                        if let Some(swizzle) = swizzle {
                            for (parameter, source) in [glow::TEXTURE_SWIZZLE_R, glow::TEXTURE_SWIZZLE_G, glow::TEXTURE_SWIZZLE_B, glow::TEXTURE_SWIZZLE_A].into_iter().zip(swizzle) {
                                gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, source as i32);
                            }
                        }
                        gl.tex_storage_2d(glow::TEXTURE_2D, levels, internal, width, height);
                        let mut at = 0;
                        for level in 0..levels {
                            let (width, height) = (width >> level, height >> level);
                            let size = (width * height) as usize * bytes_each;
                            gl.tex_sub_image_2d(glow::TEXTURE_2D, level, 0, 0, width, height, format, kind, glow::PixelUnpackData::Slice(Some(&bytes[at..at + size])));
                            at += size;
                        }
                    }
                    None if cube => {
                        gl.tex_storage_2d(glow::TEXTURE_CUBE_MAP, levels, glow::RGBA8, width, height);
                        let mut at = 0;
                        for face in 0..6 {
                            for level in 0..levels {
                                let (width, height) = (width >> level, height >> level);
                                let size = (width * height) as usize;
                                gl.tex_sub_image_2d(glow::TEXTURE_CUBE_MAP_POSITIVE_X + face, level, 0, 0, width, height, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(texels[at..at + size].as_flattened())));
                                at += size;
                            }
                        }
                    }
                    None => {
                        gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::RGBA8, width, height);
                        let mut at = 0;
                        for level in 0..levels {
                            let (width, height) = (width >> level, height >> level);
                            let size = (width * height) as usize;
                            gl.tex_sub_image_2d(glow::TEXTURE_2D, level, 0, 0, width, height, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(texels[at..at + size].as_flattened())));
                            at += size;
                        }
                    }
                }
            }
        });
        self.textures.insert(key, Texture { texture, alpha, token: bound.token.clone(), used: self.flushes });
        Ok((texture, alpha))
    }

    fn replacement(&mut self, material: &Arc<crate::pack::Material>) -> Result<Option<glow::Texture>, String> {
        if let Some(&texture) = self.replaced.get(&material.hash()) {
            return Ok(Some(texture));
        }
        if vulkan() {
            return Ok(None);
        }
        let Some(picture) = material.picture(4096) else { return Ok(None) };
        let texture = self.texture_name()?;
        let gl = self.gl;
        self.worker.post_keeping(move || {
            disturb();
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_storage_2d(glow::TEXTURE_2D, picture.levels.len() as i32, glow::RGBA8, picture.width as i32, picture.height as i32);
                for (index, level) in picture.levels.iter().enumerate() {
                    let bytes = &picture.texels[level.offset..level.offset + (level.width * level.height * 4) as usize];
                    gl.tex_sub_image_2d(glow::TEXTURE_2D, index as i32, 0, 0, level.width as i32, level.height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)));
                }
            }
        });
        material.release();
        self.replaced.insert(material.hash(), texture);
        Ok(Some(texture))
    }

    fn sampler(&mut self, linear: bool, s: Wrap, t: Wrap, lod: Lod, sizes: bool) -> Result<glow::Sampler, String> {
        let lod = Lod { bias: 0, ..lod };
        let lod = if sizes { lod } else { Lod { min: 0, max: 0, between: false, ..lod } };
        if let Some(&sampler) = self.samplers.get(&(linear, s, t, lod, sizes)) {
            return Ok(sampler);
        }
        let mode = |wrap: Wrap| match wrap {
            Wrap::Repeat => glow::REPEAT,
            Wrap::MirroredRepeat => glow::MIRRORED_REPEAT,
            _ => glow::CLAMP_TO_EDGE,
        } as i32;
        let filter = if linear { glow::LINEAR } else { glow::NEAREST } as i32;
        let minify = match (sizes, lod.linear, lod.between) {
            (false, false, _) => glow::NEAREST,
            (false, true, _) => glow::LINEAR,
            (true, false, false) => glow::NEAREST_MIPMAP_NEAREST,
            (true, true, false) => glow::LINEAR_MIPMAP_NEAREST,
            (true, false, true) => glow::NEAREST_MIPMAP_LINEAR,
            (true, true, true) => glow::LINEAR_MIPMAP_LINEAR,
        } as i32;
        let sampler = pooled(&self.worker, self.gl, (&mut self.sampler_names, &mut self.samplers_coming), |gl| match vulkan() {
            #[cfg(feature = "vulkan")]
            true => Some(vk(|vk| vk.reserve_sampler())),
            _ => unsafe { gl.create_sampler() }.ok(),
        }, "sampler")?;
        let (gl, wrap_s, wrap_t) = (self.gl, mode(s), mode(t));
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                if let Err(error) = vk(|vk| vk.make_sampler(sampler, minify as u32, filter as u32, (lod.min as f32, lod.max as f32), (wrap_s as u32, wrap_t as u32))) {
                    log::error!("Vulkan could not make a sampler, {error}");
                }
                return;
            }
            unsafe {
                gl.sampler_parameter_i32(sampler, glow::TEXTURE_MIN_FILTER, minify);
                gl.sampler_parameter_i32(sampler, glow::TEXTURE_MAG_FILTER, filter);
                gl.sampler_parameter_f32(sampler, glow::TEXTURE_MIN_LOD, lod.min as f32);
                gl.sampler_parameter_f32(sampler, glow::TEXTURE_MAX_LOD, lod.max as f32);
                gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_S, wrap_s);
                gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_T, wrap_t);
            }
        });
        self.samplers.insert((linear, s, t, lod, sizes), sampler);
        Ok(sampler)
    }

    fn upload_tables(&mut self, tables: &Tables, procedural: &proctex::Tables, fog: &crate::fog::Table) {
        let _timed = timed(7);
        use std::hash::Hasher;
        let generation = (tables.generation(), procedural.generation(), fog.generation());
        if self.tables == Some(generation) {
            return;
        }
        self.tables = Some(generation);
        let mut key = [0u64; 26];
        for (table, (changed, hash)) in self.table_hashes.iter_mut().enumerate() {
            if *changed != tables.changed()[table] {
                let mut hasher = rustc_hash::FxHasher::default();
                tables.entries()[table].iter().for_each(|[value, step]| hasher.write_u64((value.to_bits() as u64) << 32 | step.to_bits() as u64));
                *hash = hasher.finish();
                *changed = tables.changed()[table];
            }
            key[table] = *hash;
        }
        key[24] = procedural.generation();
        key[25] = fog.generation();
        if self.table_sets.len() > 256 {
            self.table_sets.clear();
        }
        let (id, bytes) = match self.table_sets.get(&key) {
            Some((id, bytes)) => (*id, bytes.clone()),
            None => {
                let (colors, steps) = procedural.colors();
                let parts = [
                    tables.entries().as_flattened().as_flattened(),
                    procedural.maps().as_flattened().as_flattened(),
                    colors.as_flattened(),
                    steps.as_flattened(),
                    fog.entries().as_flattened(),
                ];
                let mut bytes = Vec::with_capacity(TABLES_SIZE);
                for part in parts {
                    for value in part {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
                bytes.resize(TABLES_SIZE, 0);
                let bytes: Arc<[u8]> = bytes.into();
                self.table_set_ids += 1;
                self.table_sets.insert(key, (self.table_set_ids, bytes.clone()));
                (self.table_set_ids, bytes)
            }
        };
        self.tables_due = Some((id, bytes));
    }

    fn triangles(triangles: &[[Screen; 3]], (width, height): (f32, f32), depth_map: DepthMap) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(triangles.len() * 3 * VERTEX_SIZE);
        for v in triangles.iter().flatten() {
            let w = 1.0 / v.inv_w;
            let x = v.x / width * 2.0 - 1.0;
            let y = v.y / height * 2.0 - 1.0;
            let depth = v.z * depth_map.scale + depth_map.offset;
            let (c, t, q, view) = (v.color_over_w, v.texcoords_over_w, v.quaternion_over_w, v.view_over_w);
            let values: [f32; 24] = [
                x * w,
                y * w,
                0.0,
                w,
                c[0] * w,
                c[1] * w,
                c[2] * w,
                c[3] * w,
                t[0][0] * w,
                t[0][1] * w,
                t[1][0] * w,
                t[1][1] * w,
                t[2][0] * w,
                t[2][1] * w,
                depth,
                0.0,
                q[0] * w,
                q[1] * w,
                q[2] * w,
                q[3] * w,
                view[0] * w,
                view[1] * w,
                view[2] * w,
                view[3] * w,
            ];
            for value in values {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        bytes
    }

    pub(super) fn draw<M: GpuMemory>(&mut self, memory: &mut M, draw: &Draw) -> Result<(), String> {
        let _timed = timed(8);
        let empty = match draw.geometry {
            Geometry::Triangles(triangles) => triangles.is_empty(),
            Geometry::Shaded(shading) => shading.indices.is_empty(),
        };
        let [left, bottom, right, top] = draw.scissor;
        let (left, bottom) = (left.max(0), bottom.max(0));
        let (right, top) = (right.min(draw.width as i32), top.min(draw.height as i32));
        if empty || right <= left || top <= bottom {
            return Ok(());
        }
        #[cfg(feature = "vulkan")]
        if vulkan() && crate::raster::vulkan::SHORT.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.out_of_memory(memory)?;
        }
        if self.flushes >= self.retire_at {
            self.retire(memory)?;
        }
        self.current()?;
        let vertex = match draw.geometry {
            Geometry::Shaded(shading) => self.drawn_vertex_stage(shading.unit, shading.semantics)?,
            Geometry::Triangles(_) => 0,
        };
        let flip = matches!(draw.geometry, Geometry::Shaded(_)) && super::upside_down(draw.registers);
        let vertex = if flip { self.flipped(vertex) } else { vertex };

        let (cull, count) = match draw.geometry {
            Geometry::Shaded(shading) => (shading.cull | (flip as u32) << 2, shading.indices.len()),
            Geometry::Triangles(triangles) => (0, triangles.len() * 3),
        };
        let r = draw.registers;
        let mesh = (r[crate::registers::REG_ATTRIBUTE_BASE] << 3).wrapping_add(r[crate::registers::REG_INDEX_ARRAY] & 0x0FFF_FFFF);
        let signature = || format!("{vertex:016x}/{cull}/{:x}/{:x}/{}x{}/{mesh:x}", r[REG_DEPTH_COLOR_MASK] & 0x1F01, draw.target, draw.width, draw.height);
        let (dropped, thin) = draw_filter(signature, count);
        if dropped || (count <= 6 && drops().depth.iter().any(|prefix| signature().starts_with(prefix.as_str())) && draw.textures.iter().flatten().filter_map(|texture| texture.drawn.as_ref()).any(|drawn| self.texture_source(drawn).is_some_and(|(index, _)| matches!(self.surfaces[index].kind, Kind::Depth(_))))) {
            return Ok(());
        }
        let rows = ((draw.height as i32 - top) as u32, (draw.height as i32 - bottom) as u32);
        let shadow_write = r[REG_COLOR_OPERATION] & 3 == 3;
        if shadow_write && (draw.format != ColorFormat::Rgba8 || !SHADOW_WRITES.load(std::sync::atomic::Ordering::Relaxed) || !vulkan() && display::FRAMEBUFFER_PARAMETER.load(std::sync::atomic::Ordering::Relaxed) == 0) {
            return Ok(());
        }
        let draw_depth = draw.depth.filter(|_| !shadow_write);
        let height = self.taller(draw.target, Kind::Color(draw.format), draw.width, draw.height);
        let height = match draw_depth {
            Some((addr, bytes)) if self.taller(addr, Kind::Depth(bytes), draw.width, draw.height) != height => draw.height,
            _ => height,
        };
        let raise = (height - draw.height) as i32;
        let (color, depth) = loop {
            let size = (draw.width, height);
            let color = self.surface_rows(memory, draw.target, size, Kind::Color(draw.format), true, Some(rows))?;
            let depth = match draw_depth {
                Some((addr, bytes)) => Some(self.surface_rows(memory, addr, size, Kind::Depth(bytes), true, Some(rows))?),
                None => None,
            };
            if self.surfaces[color].checked && depth.is_none_or(|d| self.surfaces[d].checked) {
                break (color, depth);
            }
        };
        let (bottom, top) = (bottom + raise, top + raise);

        let mut bound = [(self.blank, None); 6];
        let mut cube = None;
        let mut sources = [None; 3];
        let (mut enabled, mut split) = (0, 0);
        for (unit, texture) in draw.textures.iter().enumerate() {
            if let Some(texture) = texture {
                let sampler = self.sampler(texture.linear, texture.wrap_s, texture.wrap_t, texture.lod, texture.levels > 1 && texture.drawn.is_none())?;
                let image = match &texture.drawn {
                    Some(drawn) => match self.whole_surface(drawn).filter(|&index| index != color && self.surfaces[index].dirty.is_some()) {
                        Some(index) => {
                            self.surfaces[index].used = self.flushes;
                            sources[unit] = Some(self.surfaces[index].texture);
                            self.surfaces[index].texture
                        }
                        None => self.copy_texture(memory, drawn)?,
                    },
                    None => {
                        let (image, alpha) = self.texture(texture)?;
                        if let Some(alpha) = alpha {
                            bound[3 + unit] = (alpha, Some(sampler));
                            split |= 1 << unit;
                        }
                        image
                    }
                };
                match texture.cube {
                    true => cube = Some((image, sampler)),
                    false => bound[unit] = (image, Some(sampler)),
                }
                enabled |= 1 << unit;
            }
        }
        if draw.lighting.is_some() || draw.proctex || draw.fog {
            self.upload_tables(draw.tables, draw.proctex_tables, draw.fog_table);
        }

        let depth_map = draw.depth_map;
        let shaded = matches!(draw.geometry, Geometry::Shaded(_));
        let mapped = (depth_map.offset, depth_map.offset - depth_map.scale);
        let (writes_depth, depth_range) = match draw.geometry {
            _ if depth_map.w_buffer => (true, (0.0, 1.0)),
            Geometry::Triangles(_) => (false, (0.0, 1.0)),
            Geometry::Shaded(_) if [mapped.0, mapped.1].iter().all(|d| (0.0..=1.0).contains(d)) => (false, mapped),
            Geometry::Shaded(_) => (true, (0.0, 1.0)),
        };

        let worded = timed(19);
        static CHECK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let check = *CHECK.get_or_init(|| crate::switch("ZAKURO_CHECK_REUSE", "reused colour words checked"));
        let key = (draw.fragment_state, enabled | split << 4, sources.map(|source| source.is_some()), shaded, writes_depth, vertex);
        let same = self.fragment.as_ref().is_some_and(|(last, ..)| *last == key);
        let (words, program, hash) = if same && !check {
            let (_, last, program, hash) = self.fragment.as_ref().expect("the last draw's");
            (last.clone(), *program, *hash)
        } else {
            let mut words = WORDS.take(UNIFORM_WORDS);
            for base in STAGE_REGISTERS {
                words.extend([r[base], r[base + 1], r[base + 2], r[base + 3], r[base + 4], 0, 0, 0]);
            }
            let texture_config = (r[REG_TEXTURE_CONFIG] & !7) | enabled;
            words.extend([r[REG_UPDATE_BUFFER], r[REG_BUFFER_COLOR], r[REG_ALPHA_TEST], texture_config]);
            for (unit, (base, source)) in TEXTURE_UNIT_BASES.into_iter().zip(sources).enumerate() {
                let bias = ((r[base + 3] << 19) as i32 >> 19) as u16 as u32;
                words.extend([r[base + 2], r[base], source.is_some() as u32 | bias << 16, split >> unit & 1]);
            }
            let depth_flags = depth_map.w_buffer as u32 | (shaded as u32) << 1;
            words.extend([depth_flags, draw.lighting.is_some() as u32, depth_map.scale.to_bits(), depth_map.offset.to_bits()]);
            match draw.lighting {
                Some(lighting) => lighting.pack(&mut words),
                None => words.resize(UNIFORM_WORDS - PROCTEX_WORDS - COLOR_WORDS - FOG_WORDS, 0),
            }
            let base = proctex::REG_CONFIG;
            words.extend([r[base], r[base + 1], r[base + 2], r[base + 3], r[base + 4], r[base + 5], 0, 0]);
            words.extend(color_words(r));
            let half = |bits: u32| crate::proctex::half_to_f32(bits as u16).to_bits();
            words.extend([r[crate::fog::REG_COLOR], r[TEXTURE_UNIT_BASES[0] + 10], half(r[REG_SHADOW]), half(r[REG_SHADOW] >> 16)]);

            let sources = sources.map(|source| source.is_some());
            let (mut constants, mut lighting) = fragment_constants(r, enabled, split, sources, depth_flags, writes_depth, draw.lighting.map(|_| &words[LIGHTING_BASE..]));
            if self.generic {
                constants = generic_constants(&constants);
            }
            static GENERIC_LIGHTING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if self.generic || *GENERIC_LIGHTING.get_or_init(|| crate::switch("ZAKURO_GENERIC_LIGHTING", "generic lighting")) {
                lighting.clear();
            }
            let flags = enabled | split << 4 | sources.into_iter().enumerate().map(|(unit, source)| (source as u32) << (8 + unit)).sum::<u32>() | depth_flags << 12 | (writes_depth as u32) << 16 | (draw.lighting.is_some() as u32) << 17;
            let inputs = || std::iter::once(format!("{flags:x}")).chain(key_registers().filter(|&register| r[register] != 0).map(|register| format!("{register:x}={:x}", r[register]))).collect::<Vec<_>>().join(" ");
            let mut exact = true;
            let ready = draw.small && self.programs.contains_key(&(generic_constants(&constants), writes_depth, Vec::new(), 0));
            let wait = waits_for_own(draw.small, shadow_write, ready);
            let built = match draw.stand_in && !shadow_write && (!draw.small || ready) {
                true => Ok(self.programs.get(&(constants, writes_depth, lighting.clone(), vertex)).copied()),
                false => self.program(&constants, writes_depth, &lighting, vertex, wait, Some(&inputs)),
            };
            let program = match built {
                Ok(Some(program)) => program,
                Ok(None) if vertex != 0 => match (separable() && !shadow_write).then(|| self.program(&generic_constants(&constants), writes_depth, &[], vertex, false, None)) {
                    Some(Ok(Some(program))) => {
                        exact = false;
                        program
                    }
                    _ => return Err(COMPILING.to_owned()),
                },
                Ok(None) if draw.skippable => {
                    WAITED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Ok(());
                }
                Ok(None) if shadow_write => return Ok(()),
                Ok(None) => {
                    exact = false;
                    self.program(&generic_constants(&constants), writes_depth, &[], 0, true, None)?.ok_or("no generic program")?
                }
                Err(error) => {
                    if vertex != 0 {
                        for translation in self.translated.values_mut() {
                            if *translation == Some(vertex) {
                                *translation = None;
                            }
                        }
                    }
                    return Err(error);
                }
            };
            if same {
                let (_, last, last_program, _) = self.fragment.as_ref().expect("the last draw's");
                if last[..] != words[..] || *last_program != program {
                    let changed: Vec<usize> = (0..words.len()).filter(|&i| last.get(i) != words.get(i)).collect();
                    log::warn!("reused colour words differ at {changed:?}, program the same {}", *last_program == program);
                }
            }
            let hash = words_hash(&words);
            let shared = SHARED.copy(&words);
            WORDS.give(words);
            if exact {
                if let Some((_, old, ..)) = self.fragment.replace((key, shared.clone(), program, hash)) {
                    SHARED.give(old);
                }
            } else {
                count_stand_in_draw();
            }
            (shared, program, hash)
        };
        if self.stamped != Some((program, self.flushes)) {
            self.stamped = Some((program, self.flushes));
            self.program_used.insert(program, self.flushes);
        }

        drop(worded);
        let color_mask = if r[REG_COLOR_BUFFER_WRITE] != 0 { (r[REG_DEPTH_COLOR_MASK] >> 8) & 0xF } else { 0 };
        let mask = r[REG_DEPTH_COLOR_MASK];
        let writable = r[REG_DEPTH_STENCIL_WRITE] != 0;
        let depth_test = mask & 1 != 0;
        let depth_write = writable && mask & (1 << 12) != 0;
        let stencil_test = draw_depth.is_some_and(|(_, bytes)| bytes == 4) && super::Stencil::read(r, writable).is_some();
        let stencil_compare = match r[REG_STENCIL_TEST] & 1 {
            0 => r[REG_STENCIL_TEST] & !0x70 | 0x10,
            _ => r[REG_STENCIL_TEST],
        };
        let blend = (r[REG_COLOR_OPERATION] & 0x100 != 0).then_some(r[REG_BLEND_FUNC]);
        let mut color_mask = color_mask;
        match LogicOp::read(r) {
            Some(LogicOp::Noop) => color_mask = 0,
            Some(LogicOp::Copy) | None => {}
            Some(op) => {
                if !self.warned_logic_op {
                    log::warn!("OpenGL ES has no logic op {op:?}, drawing as copy");
                    self.warned_logic_op = true;
                }
            }
        }

        if shadow_write {
            color_mask = 0;
        }
        if color_mask != 0 || shadow_write {
            self.surfaces[color].drew(rows);
        }
        if let Some(depth) = depth {
            if depth_write || (stencil_test && writable) {
                self.surfaces[depth].drew(rows);
            }
        }
        let framebuffer = if shadow_write { self.bare_framebuffer(color)? } else { self.framebuffer(Some(color), depth)? };

        let k = self.quarters as f32 / 4.0;
        let up = |length: i32| (length as f32 * k).round() as i32;
        let geometry = match draw.geometry {
            Geometry::Triangles(triangles) => Submit::Triangles {
                viewport: [0, up(raise), up(draw.width as i32), up(draw.height as i32)],
                vertices: Self::triangles(triangles, (draw.width as f32, draw.height as f32), depth_map),
                count: (triangles.len() * 3) as i32,
            },
            Geometry::Shaded(shading) => {
                let (x, y, width, height) = shading.viewport;
                let y = if flip { draw.height as f32 - y - height } else { y };
                let viewport = [(x * k).round() as i32, ((y + raise as f32) * k).round() as i32, (width * k).round() as i32, (height * k).round() as i32];
                let shaded = timed(16);
                let (uniforms, uniforms_hash, inputs, stride) = Self::shading_bytes(&mut self.vertex_words, shading, depth_map);
                let attributes = match shading.fetched {
                    Some(fetched) if crate::fast_with(crate::speedup::ARRAYS) => {
                        let read = shading.unit.inputs_read();
                        let mut slots = SLOTS.take(INPUT_REGISTERS);
                        slots.extend((0..INPUT_REGISTERS).filter(|r| read & (1 << r) != 0).map(|register| match fetched.inputs[register] {
                            Input::Array { array, offset, ty, count } => (array, Attribute::Array { offset: offset as usize, ty, count, stride: fetched.arrays[array].stride }),
                            Input::Constant(value) => (0, Attribute::Constant(value)),
                        }));
                        let mut arrays = ARRAYS.take(fetched.arrays.len());
                        arrays.extend(fetched.arrays.iter().map(|array| array.bytes.clone()));
                        Attributes::Resident { arrays, slots, streamed: fetched.arrays.iter().enumerate().fold(0, |streamed, (index, array)| streamed | ((array.changed && array.bytes.len() <= STREAMED_BYTES) as u32) << index) }
                    }
                    Some(fetched) => {
                        let mut bytes = BYTES.take(fetched.arrays.iter().map(|array| array.bytes.len() + 16).sum());
                        let mut starts = Vec::with_capacity(fetched.arrays.len());
                        for array in &fetched.arrays {
                            bytes.resize(bytes.len().next_multiple_of(16), 0);
                            starts.push(bytes.len());
                            bytes.extend_from_slice(&array.bytes);
                        }
                        if bytes.is_empty() {
                            bytes.resize(16, 0);
                        }
                        let read = shading.unit.inputs_read();
                        let slots = (0..INPUT_REGISTERS)
                            .filter(|r| read & (1 << r) != 0)
                            .map(|register| match fetched.inputs[register] {
                                Input::Array { array, offset, ty, count } => {
                                    Attribute::Array { offset: starts[array] + offset as usize, ty, count, stride: fetched.arrays[array].stride }
                                }
                                Input::Constant(value) => Attribute::Constant(value),
                            })
                            .collect();
                        Attributes::Fetched { bytes, slots }
                    }
                    None => Attributes::Packed { bytes: inputs, stride },
                };
                let kept = if thin { shading.indices.len() / 6 * 3 } else { shading.indices.len() };
                let (indices, range, resident_indices) = match shading.prepared {
                    Some((bytes, highest)) if !thin && matches!(attributes, Attributes::Resident { .. }) => (Vec::new(), (0, highest), Some(bytes.clone())),
                    _ => {
                        let range = shading.indices[..kept].iter().fold((u32::MAX, 0), |(low, high), &index| (low.min(index), high.max(index)));
                        let mut indices = BYTES.take(kept * 4);
                        if range.1 <= 0xFFFF {
                            shading.indices[..kept].iter().for_each(|&index| indices.extend_from_slice(&(index as u16).to_le_bytes()));
                        } else {
                            shading.indices[..kept].iter().for_each(|&index| indices.extend_from_slice(&index.to_le_bytes()));
                        }
                        (indices, range, None)
                    }
                };
                drop(shaded);
                Submit::Shaded { viewport, cull, uniforms_hash, uniforms, attributes, indices, count: kept as i32, range, resident_indices }
            }
        };
        static CULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let culled = crate::fast() && !*CULL.get_or_init(|| crate::switch("ZAKURO_NO_CULL", "culling off")) && count >= 300 && color_mask != 0 && !stencil_test;
        let job = DrawJob {
            occlusion: culled.then(|| (mesh as u64 ^ vertex.rotate_left(17) ^ (draw.target as u64) << 32 ^ (left as u64 | (bottom as u64) << 12 | (right as u64) << 24 | (top as u64) << 36).rotate_left(20), self.pictures)),
            framebuffer,
            program,
            fingerprint: self.fingerprints.1.get(&program).copied().unwrap_or(0),
            depth_range,
            scissor: [up(left), up(bottom), up(right) - up(left), up(top) - up(bottom)],
            color_mask,
            blend: blend.map(|config| (config, r[REG_BLEND_COLOR])),
            depth: if depth.is_some() && (depth_test || depth_write) {
                Some(if depth_test { COMPARES[((mask >> 4) & 7) as usize] } else { glow::ALWAYS })
            } else {
                None
            },
            depth_mask: depth.is_some() && depth_write,
            stencil: stencil_test.then(|| (stencil_compare, r[REG_STENCIL_OP] & 0x777, writable)),
            bound,
            cube,
            uniforms_hash: hash,
            uniforms: words,
            vertex_array: self.vertex_array,
            shaded_array: self.shaded_array,
            geometry,
            targets: [(!shadow_write).then_some(self.surfaces[color].texture), depth.map(|depth| self.surfaces[depth].texture)],
            sources,
            tables: self.tables_due.take(),
            shadow: shadow_write.then_some(self.surfaces[color].texture),
        };
        self.worker.post_draw(job, self.gl);
        Ok(())
    }

    // must finish both threads before exit: the driver freeing what a build still uses corrupts the heap
    pub fn stop(&mut self) {
        if let Some(Compiler { jobs, thread, done, .. }) = self.compiler.take() {
            drop((jobs, done));
            let _ = thread.join();
        }
        #[cfg(all(feature = "vulkan", target_os = "android"))]
        {
            let gl = self.gl;
            self.worker.run(move || unsafe { let_go_buffers(&gl) });
        }
        self.worker.run(|| {
            #[cfg(feature = "vulkan")]
            LATE.with_borrow_mut(|late| late.clear());
        });
    }

    fn eye_surfaces(&self, first: [(u32, u32); 2], other: [(u32, u32); 2]) -> Option<[(usize, usize); 2]> {
        let find = |(addr, size): (u32, u32), depth: bool| self.surfaces.iter().position(|s| s.addr == addr && s.tiled && s.size() == size && matches!(s.kind, Kind::Depth(_)) == depth);
        let pairs = [(find(first[0], false)?, find(other[0], false)?), (find(first[1], true)?, find(other[1], true)?)];
        let shape = |i: usize| (self.surfaces[i].width, self.surfaces[i].height, self.surfaces[i].kind);
        pairs.iter().all(|&(a, b)| shape(a) == shape(b)).then_some(pairs)
    }

    pub(crate) fn can_mirror(&self, first: [(u32, u32); 2], other: [(u32, u32); 2]) -> bool {
        self.eye_surfaces(first, other).is_some()
    }

    pub(crate) fn mirror(&mut self, first: [(u32, u32); 2], other: [(u32, u32); 2]) -> Result<(), String> {
        let pairs = self.eye_surfaces(first, other).ok_or("an eye's buffers are gone")?;
        let mut copies = Vec::new();
        for (i, &(from, to)) in pairs.iter().enumerate() {
            let (read, draw) = match i {
                0 => (self.framebuffer(Some(from), None)?, self.framebuffer(Some(to), None)?),
                _ => (self.framebuffer(None, Some(from))?, self.framebuffer(None, Some(to))?),
            };
            let mask = if i == 0 { glow::COLOR_BUFFER_BIT } else { glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT };
            let size = (self.up(self.surfaces[from].width) as i32, self.up(self.surfaces[from].height) as i32);
            copies.push((read, draw, mask, size, self.surfaces[from].texture, self.surfaces[to].texture));
        }
        let gl = self.gl;
        self.worker.post_keeping(move || {
            #[cfg(feature = "vulkan")]
            if vulkan() {
                for &(.., (width, height), from, to) in &copies {
                    if let Err(error) = vk(|vk| vk.copy_rects(from, to, &[[0, 0, 0, 0, width, height]])) {
                        log::error!("Vulkan could not copy an eye over the other, {error}");
                    }
                }
                return;
            }
            for &(.., from, to) in &copies {
                flush_clears(Some(from));
                flush_clears(Some(to));
            }
            disturb();
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.color_mask(true, true, true, true);
                gl.depth_mask(true);
                gl.stencil_mask(0xFF);
                for (read, draw, mask, (width, height), ..) in copies {
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(draw));
                    gl.blit_framebuffer(0, 0, width, height, 0, 0, width, height, mask, glow::NEAREST);
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
        });
        for (_, to) in pairs {
            let height = self.surfaces[to].height;
            self.surfaces[to].drew((0, height));
            self.surfaces[to].used = self.flushes;
        }
        Ok(())
    }

    pub fn flush_draws(&self) {
        self.worker.flush();
    }

    fn drawn_vertex_stage(&mut self, unit: &ShaderUnit, semantics: [u32; SEMANTICS]) -> Result<u64, String> {
        let read = unit.switches_read();
        let switches = (read != 0 && !switches_kept() && !self.generic).then_some(unit.bool_uniforms & read);
        let program = (unit.fingerprint(), unit.entry_point, semantics);
        if let Some(found) = self.translated.get(&(program, switches)) {
            return found.ok_or_else(|| "the vertex program stays on the CPU".to_owned());
        }
        if switches.is_some() && (self.switch_variants.get(&program).is_some_and(|&sets| sets >= SWITCH_SETS) || self.translated.contains_key(&(program, None))) {
            let found = self.vertex_stage(unit, semantics, None);
            let whole = self.translated[&(program, None)];
            self.translated.insert((program, switches), whole);
            return found;
        }
        if switches.is_some() && !self.precached.is_empty() {
            let whole = self.vertex_stage(unit, semantics, None);
            if whole.as_ref().is_ok_and(|hash| self.precached.keys().any(|key| key.3 == *hash)) {
                self.translated.insert((program, switches), self.translated[&(program, None)]);
                return whole;
            }
            self.translated.remove(&(program, None));
        }
        self.vertex_stage(unit, semantics, switches)
    }

    fn vertex_stage(&mut self, unit: &ShaderUnit, semantics: [u32; SEMANTICS], switches: Option<u16>) -> Result<u64, String> {
        let read = unit.switches_read();
        let switches = switches.map(|switches| switches & read).filter(|_| read != 0);
        let program = (unit.fingerprint(), unit.entry_point, semantics);
        if let Some(found) = self.translated.get(&(program, switches)) {
            return found.ok_or_else(|| "the vertex program stays on the CPU".to_owned());
        }
        if switches.is_some() {
            let sets = self.switch_variants.entry(program).or_default();
            *sets = sets.saturating_add(1);
        }
        let prepared = unit.prepared();
        let uploaded = prepared.as_ref().and_then(|decoded| decoded.key);
        let translated = prepared
            .ok_or_else(|| "the program was not prepared".to_owned())
            .and_then(|decoded| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| glsl::translate(&decoded, program.1, &program.2, switches)))
                    .unwrap_or_else(|_| Err("the translation panicked".to_owned()))
            })
            .and_then(|source| vertex_es(&source));
        let result = match translated {
            Ok(source) => {
                let hash = fnv(&[&source]);
                self.vertex_sources.insert(hash, source);
                self.vertex_inputs.insert(hash, (program, uploaded, switches));
                if let Some(path) = manifest_path() {
                    let file = vertex_path(&path, program.0);
                    let bytes: Vec<u8> = unit.program.iter().chain(unit.descriptors.iter()).flat_map(|word| word.to_le_bytes()).collect();
                    if std::fs::metadata(&file).map(|meta| meta.len()).ok() != Some(bytes.len() as u64) {
                        let _ = file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&file, bytes));
                    }
                }
                Some(hash)
            }
            Err(error) => {
                log::warn!("program {:016X} from {} stays on the CPU, {error}", program.0, program.1);
                None
            }
        };
        self.translated.insert((program, switches), result);
        result.ok_or_else(|| "the vertex program stays on the CPU".to_owned())
    }

    fn shading_bytes(last: &mut Option<(Arc<[u32]>, u64)>, shading: &Shading, depth_map: DepthMap) -> (Arc<[u32]>, u64, Vec<u8>, usize) {
        let unit = shading.unit;
        let read = unit.inputs_read();
        let registers = || (0..INPUT_REGISTERS).filter(move |r| read & (1 << r) != 0);
        let count = registers().count();
        let floats: &[u32] = unsafe { std::slice::from_raw_parts(unit.float_uniforms.as_ptr().cast(), FLOAT_UNIFORMS * 4) };
        let mut rest = [0; 28];
        for (words, [count, start, step, _]) in rest.as_chunks_mut::<4>().0.iter_mut().zip(unit.int_uniforms) {
            *words = [count as u32, start as u32, step as i8 as u32, 0];
        }
        let (x, y, width, height) = shading.viewport;
        rest[16..].copy_from_slice(&[unit.bool_uniforms as u32, unit.entry_point, count as u32, 0, depth_map.scale.to_bits(), depth_map.offset.to_bits(), shading.wide.0.to_bits(), shading.wide.1.to_bits(), x.to_bits(), y.to_bits(), width.to_bits(), height.to_bits()]);
        let (words, hash) = match last {
            Some((words, hash)) if words[..floats.len()] == *floats && words[floats.len()..] == rest => (words.clone(), *hash),
            _ => {
                let mut all = [0; FLOAT_UNIFORMS * 4 + 28];
                all[..floats.len()].copy_from_slice(floats);
                all[floats.len()..].copy_from_slice(&rest);
                let words = SHARED.copy(&all);
                let hash = words_hash(&words);
                if let Some((old, _)) = last.replace((words.clone(), hash)) {
                    SHARED.give(old);
                }
                (words, hash)
            }
        };
        if shading.fetched.is_some() {
            return (words, hash, Vec::new(), count);
        }
        let mut inputs = BYTES.take((shading.inputs.len() * count).max(1) * 16);
        for input in shading.inputs {
            for register in registers() {
                for value in input[register] {
                    inputs.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        if inputs.is_empty() {
            inputs.resize(16, 0);
        }
        (words, hash, inputs, count)
    }
}

fn waits_for_own(small: bool, shadow_write: bool, stand_in_ready: bool) -> bool {
    shadow_write || small && !stand_in_ready
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_raster_program_draws_the_same_through_vulkan() {
        use super::super::vulkan::{self, Baked, Device};
        use ash::vk;
        const SIZE: i32 = 64;
        let gles = Gles::new().map_err(|error| eprintln!("no OpenGL ES here, Vulkan alone: {error}")).ok();
        let device = match Device::new() {
            Ok(device) => device,
            Err(error) => return crate::skipped(format_args!("no Vulkan here: {error}")),
        };
        let mut constants = [0u32; FRAGMENT_CONSTANTS];
        constants[0] = 0x00E0_00E0;
        constants[1..6].fill(0x000F_000F);
        constants[12] = 0x0001_0001;
        let mut uniforms = vec![0u32; UNIFORM_WORDS];
        let colors = UNIFORM_WORDS - FOG_WORDS - COLOR_WORDS;
        for (i, c) in [0.75f32, 0.5, 1.0, 0.8].into_iter().enumerate() {
            uniforms[colors + i] = c.to_bits();
        }
        let vertex = |x: f32, y: f32, w: f32, color: [f32; 4]| {
            let mut v = [0f32; 24];
            v[..4].copy_from_slice(&[x * w, y * w, 0.0, w]);
            v[4..8].copy_from_slice(&color);
            v[12..16].copy_from_slice(&[0.0, 0.0, 0.5, 0.0]);
            v
        };
        let vertices: Vec<f32> = [vertex(-0.8, -0.9, 1.0, [1.0, 0.0, 0.0, 1.0]), vertex(0.9, -0.6, 2.0, [0.0, 1.0, 0.0, 0.5]), vertex(-0.3, 0.95, 0.5, [0.0, 0.0, 1.0, 1.0])].concat();
        let vertex_bytes: Vec<u8> = vertices.iter().flat_map(|v| v.to_le_bytes()).collect();
        let fragment = sources::fragment_source(&constants, false, &[]);
        let (gl_fragment, gl_bytes, gl_uniforms) = (fragment.clone(), vertex_bytes.clone(), uniforms.clone());
        let drawn_gl = gles.as_ref().map(|gles| gles.worker.run(move || {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            unsafe {
                let program = link(gl, VERTEX_SOURCE, &gl_fragment).unwrap();
                let texture = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, SIZE, SIZE);
                let framebuffer = gl.create_framebuffer().unwrap();
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
                disturb();
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::BLEND);
                gl.disable(glow::DEPTH_TEST);
                gl.disable(glow::STENCIL_TEST);
                gl.disable(glow::CULL_FACE);
                gl.color_mask(true, true, true, true);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                gl.viewport(0, 0, SIZE, SIZE);
                bind_program(gl, program);
                let array = gl.create_vertex_array().unwrap();
                gl.bind_vertex_array(Some(array));
                let buffer = gl.create_buffer().unwrap();
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &gl_bytes, glow::STATIC_DRAW);
                for location in 0..6 {
                    gl.enable_vertex_attrib_array(location);
                    gl.vertex_attrib_pointer_f32(location, 4, glow::FLOAT, false, VERTEX_SIZE as i32, (location * 16) as i32);
                }
                let ubo = gl.create_buffer().unwrap();
                gl.bind_buffer(glow::UNIFORM_BUFFER, Some(ubo));
                gl.buffer_data_u8_slice(glow::UNIFORM_BUFFER, word_bytes(&gl_uniforms), glow::STATIC_DRAW);
                gl.bind_buffer_base(glow::UNIFORM_BUFFER, 3, Some(ubo));
                let ssbo = gl.create_buffer().unwrap();
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(ssbo));
                gl.buffer_data_u8_slice(glow::SHADER_STORAGE_BUFFER, &vec![0u8; TABLES_SIZE], glow::STATIC_DRAW);
                gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 4, Some(ssbo));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
                gl.read_pixels(0, 0, SIZE, SIZE, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
                gl.bind_vertex_array(None);
                for name in [buffer, ubo, ssbo] {
                    gl.delete_buffer(name);
                }
                gl.delete_vertex_array(array);
                gl.delete_framebuffer(framebuffer);
                gl.delete_texture(texture);
                delete_program(gl, program);
                disturb();
                pixels
            }
        }));
        let vertex_spirv = vulkan::spirv(naga::ShaderStage::Vertex, &sources::vulkan_glsl(VERTEX_SOURCE)).unwrap();
        let fragment_spirv = vulkan::spirv(naga::ShaderStage::Fragment, &sources::vulkan_glsl(&fragment)).unwrap();
        let size = SIZE as u32;
        let mut image = device.image(vk::Format::R8G8B8A8_UNORM, (size, size), vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::COLOR_ATTACHMENT).unwrap();
        let layout = device.raster_layout().unwrap();
        let pass = device.pass(Some(vk::Format::R8G8B8A8_UNORM), None).unwrap();
        let framebuffer = device.framebuffer(pass, &[image.view], (size, size)).unwrap();
        let (vertex_module, fragment_module) = (device.module(&vertex_spirv).unwrap(), device.module(&fragment_spirv).unwrap());
        let (bindings, attributes) = vulkan::triangles_input();
        let pipeline = device.pipeline(vk::PipelineCache::null(), &layout, pass, vertex_module, fragment_module, Baked { blend: None, color_mask: 0xF, depth_only: false }, (&bindings, &attributes, [0x34; 16])).unwrap();
        let fill = |bytes: &[u8], usage| {
            let buffer = device.buffer(bytes.len() as u64, usage).unwrap();
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.mapped, bytes.len()) };
            buffer
        };
        let vertex_buffer = fill(&vertex_bytes, vk::BufferUsageFlags::VERTEX_BUFFER);
        let draw_buffer = fill(word_bytes(&uniforms), vk::BufferUsageFlags::UNIFORM_BUFFER);
        let tables_buffer = fill(&vec![0u8; TABLES_SIZE], vk::BufferUsageFlags::STORAGE_BUFFER);
        device
            .now(|command| unsafe {
                device.transition(command, &mut image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
                let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
                device.device.cmd_clear_color_image(command, image.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.0; 4] }, &[range]);
                device.transition(command, &mut image, vk::ImageLayout::GENERAL);
                let area = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: vk::Extent2D { width: size, height: size } };
                device.device.cmd_begin_render_pass(command, &vk::RenderPassBeginInfo::default().render_pass(pass).framebuffer(framebuffer).render_area(area), vk::SubpassContents::INLINE);
                device.device.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, pipeline);
                device.device.cmd_set_viewport(command, 0, &[vk::Viewport { x: 0.0, y: 0.0, width: SIZE as f32, height: SIZE as f32, min_depth: 0.0, max_depth: 1.0 }]);
                device.device.cmd_set_scissor(command, 0, &[area]);
                device.device.cmd_set_blend_constants(command, &[0.0; 4]);
                device.device.cmd_set_stencil_compare_mask(command, vk::StencilFaceFlags::FRONT_AND_BACK, 0xFF);
                device.device.cmd_set_stencil_write_mask(command, vk::StencilFaceFlags::FRONT_AND_BACK, 0);
                device.device.cmd_set_stencil_reference(command, vk::StencilFaceFlags::FRONT_AND_BACK, 0);
                let dynamic = device.dynamic.as_ref().unwrap();
                dynamic.cmd_set_cull_mode(command, vk::CullModeFlags::NONE);
                dynamic.cmd_set_front_face(command, vk::FrontFace::CLOCKWISE);
                dynamic.cmd_set_depth_test_enable(command, false);
                dynamic.cmd_set_depth_write_enable(command, false);
                dynamic.cmd_set_depth_compare_op(command, vk::CompareOp::ALWAYS);
                dynamic.cmd_set_stencil_test_enable(command, false);
                dynamic.cmd_set_stencil_op(command, vk::StencilFaceFlags::FRONT_AND_BACK, vk::StencilOp::KEEP, vk::StencilOp::KEEP, vk::StencilOp::KEEP, vk::CompareOp::ALWAYS);
                let draw_info = [vk::DescriptorBufferInfo::default().buffer(draw_buffer.buffer).range(vk::WHOLE_SIZE)];
                let tables_info = [vk::DescriptorBufferInfo::default().buffer(tables_buffer.buffer).range(vk::WHOLE_SIZE)];
                let writes = [
                    vk::WriteDescriptorSet::default().dst_binding(vulkan::DRAW).descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&draw_info),
                    vk::WriteDescriptorSet::default().dst_binding(vulkan::TABLES).descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&tables_info),
                ];
                device.push.as_ref().unwrap().cmd_push_descriptor_set(command, vk::PipelineBindPoint::GRAPHICS, layout.pipeline, 0, &writes);
                dynamic.cmd_bind_vertex_buffers2(command, 0, &[vertex_buffer.buffer], &[0], None, Some(&[vulkan::VERTEX_STRIDE as u64]));
                device.device.cmd_draw(command, 3, 1, 0, 0);
                device.device.cmd_end_render_pass(command);
            })
            .unwrap();
        let drawn_vk = device.read(&mut image, 4).unwrap();
        let gl_name = gles.as_ref().map_or("nothing", |gles| gles.name.as_str());
        let drawn_gl = drawn_gl.unwrap_or_else(|| drawn_vk.clone());
        let differ: Vec<usize> = (0..drawn_gl.len() / 4).filter(|&p| drawn_gl[p * 4..p * 4 + 4] != drawn_vk[p * 4..p * 4 + 4]).collect();
        let worst = (0..drawn_gl.len()).map(|i| drawn_gl[i].abs_diff(drawn_vk[i])).max().unwrap_or(0);
        let covered = drawn_gl.chunks(4).filter(|p| p != &[0, 0, 0, 0]).count();
        eprintln!("vulkan {} vs {}: {covered} px covered, {} differ, worst by {worst}, first {:?}", device.name, gl_name, differ.len(), differ.iter().take(4).map(|&p| (p % SIZE as usize, p / SIZE as usize, &drawn_gl[p * 4..p * 4 + 4], &drawn_vk[p * 4..p * 4 + 4])).collect::<Vec<_>>());
        unsafe {
            device.device.destroy_pipeline(pipeline, None);
            device.device.destroy_shader_module(vertex_module, None);
            device.device.destroy_shader_module(fragment_module, None);
            device.device.destroy_framebuffer(framebuffer, None);
            device.device.destroy_render_pass(pass, None);
            device.device.destroy_pipeline_layout(layout.pipeline, None);
            device.device.destroy_descriptor_set_layout(layout.set, None);
        }
        for buffer in [vertex_buffer, draw_buffer, tables_buffer] {
            device.destroy_buffer(&buffer);
        }
        device.destroy_image(image);
        assert!(covered > 500, "the triangle covers {covered} px");
        assert!(worst <= 1 && differ.len() < 64, "{} px differ, worst by {worst}", differ.len());
    }

    #[test]
    fn scale_kept_to_the_gpu_and_memory() {
        assert_eq!(most_quarters(16384, None), 64);
        assert_eq!(most_quarters(8192, None), 32);
        assert_eq!(most_quarters(4096, Some(4 << 10)), 16);
        assert_eq!(most_quarters(16384, Some(256)), 20);
        assert_eq!(most_quarters(16384, Some(1024)), 40);
        assert_eq!(most_quarters(512, Some(64)), 4);
    }

    #[test]
    fn resident_constants_compare_float_bits() {
        assert!(Attribute::Constant([0.0; 4]) != Attribute::Constant([-0.0, 0.0, 0.0, 0.0]));
        let nan = f32::from_bits(0x7fc0_1234);
        assert!(Attribute::Constant([nan; 4]) == Attribute::Constant([nan; 4]));
        assert!(Attribute::Constant([nan; 4]) != Attribute::Constant([f32::from_bits(0x7fc0_1235); 4]));
        let array = |offset| Attribute::Array { offset, ty: 3, count: 4, stride: 16 };
        assert!(array(0) == array(0));
        assert!(array(0) != array(16));
    }

    #[test]
    fn resident_cache_hits_keep_vertices_alive_for_new_indices() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => { eprintln!("no OpenGL ES here, skipped: {error}"); return; }
        };
        let (vertex_array, shaded_array, blank) = (gles.vertex_array, gles.shaded_array, gles.blank);
        let observed = gles.worker.run(|| {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            unsafe {
                eprintln!("resident-lifetime GLES renderer: {}; vendor: {}", gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VENDOR));
                let vertex = "#version 310 es\nlayout(location = 0) in vec4 first;\nlayout(location = 0) out vec4 passed;\nvoid main() { vec2 p = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0); gl_Position = vec4(p, 0.0, 1.0); passed = first; }\n";
                let fragment = "#version 310 es\nprecision highp float;\nlayout(location = 0) in vec4 passed;\nlayout(location = 0) out vec4 color;\nvoid main() { color = passed; }\n";
                let program = link(gl, vertex, fragment).unwrap();
                let image = gl.create_renderbuffer().unwrap();
                gl.bind_renderbuffer(glow::RENDERBUFFER, Some(image));
                gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, 1, 1);
                let framebuffer = gl.create_framebuffer().unwrap();
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(image));
                assert_eq!(gl.check_framebuffer_status(glow::FRAMEBUFFER), glow::FRAMEBUFFER_COMPLETE);
                disturb();
                let mut bytes = vec![0; RESIDENT_BYTES];
                let red: Vec<u8> = [1.0f32, 0.0, 0.0, 1.0].into_iter().flat_map(f32::to_le_bytes).collect();
                for vertex in bytes[..48].chunks_exact_mut(16) { vertex.copy_from_slice(&red); }
                let vertices: Arc<[u8]> = bytes.into();
                let key = (Arc::as_ptr(&vertices) as *const u8 as usize, vertices.len());
                let index_bytes = || [0u16, 1, 2].into_iter().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
                let mut observations = Vec::new();
                let mut original_buffer = None;
                for step in 0..3 {
                    gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    gl.clear(glow::COLOR_BUFFER_BIT);
                    let prepared = (step > 0).then(|| Arc::<[u8]>::from(index_bytes()));
                    let geometry = Submit::Shaded {
                        viewport: [0, 0, 1, 1], cull: 0, uniforms: Arc::from([0; 4]), uniforms_hash: words_hash(&[0; 4]),
                        attributes: Attributes::Resident { arrays: vec![vertices.clone()], slots: vec![(0, Attribute::Array { offset: 0, ty: 3, count: 4, stride: 16 })], streamed: 0 },
                        indices: if prepared.is_none() { index_bytes() } else { Vec::new() },
                        count: 3, range: (0, 2), resident_indices: prepared,
                    };
                    let job = DrawJob {
                        occlusion: None, framebuffer, program, fingerprint: 0, depth_range: (0.0, 1.0), scissor: [0, 0, 1, 1], color_mask: 0xF,
                        blend: None, depth: None, depth_mask: false, stencil: None, bound: [(blank, None); 6], cube: None,
                        uniforms: Arc::from([0; 4]), uniforms_hash: words_hash(&[0; 4]), vertex_array, shaded_array, geometry, targets: [None, None], sources: [None; 3], tables: None, shadow: None,
                    };
                    job.submit(GlRef(gl)).unwrap();
                    let current = local(|local| local.resident.buffers.get(&key).map(|(buffer, _, _, used)| (*buffer, *used == local.resident.draws)));
                    if step == 0 { original_buffer = current.map(|(buffer, _)| buffer); }
                    let alive = original_buffer.is_some_and(|buffer| gl.is_buffer(buffer));
                    let mut pixel = [0u8; 4];
                    gl.read_pixels(0, 0, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixel)));
                    observations.push((current == original_buffer.map(|buffer| (buffer, true)), alive, pixel, gl.get_error()));
                }
                gl.delete_program(program); gl.delete_framebuffer(framebuffer); gl.delete_renderbuffer(image);
                disturb();
                observations
            }
        });
        gles.stop();
        assert_eq!(observed.len(), 3);
        for (step, (same_and_current, alive, pixel, error)) in observed.into_iter().enumerate() {
            assert!(same_and_current && alive, "step {step}: cached vertex buffer lost before draw");
            assert_eq!(pixel, [255, 0, 0, 255], "step {step}: current/next cache hit pixels");
            assert_eq!(error, glow::NO_ERROR, "step {step}: GL error");
        }
    }


    struct Flat(Vec<u8>);

    impl GpuMemory for Flat {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            out.copy_from_slice(&self.0[addr as usize..addr as usize + out.len()]);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.0[addr as usize..addr as usize + data.len()].copy_from_slice(data);
        }
    }

    fn read_copy(gles: &mut Gles, texture: &DrawnTexture) -> Vec<u8> {
        let (_, framebuffer) = gles.copies[texture];
        let (gl, width, height) = (gles.gl, texture.width, texture.height);
        let worker = gles.worker.clone();
        worker.run(move || unsafe {
            let mut data = vec![0u8; (width * height * 4) as usize];
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.read_pixels(0, 0, width as i32, height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut data)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            data
        })
    }

    #[test]
    fn a_program_the_driver_turned_down_is_not_built_again() {
        let gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let dir = std::env::temp_dir().join(format!("zakuro-refused-{}", std::process::id()));
        let cached = dir.join("0.bin");
        let broken = "#version 310 es\nvoid main() { not a shader }\n";
        let build = || gles.worker.run(|| build_program(&gles.gl, broken, broken, Some(&cached)));
        assert!(build().is_err());
        assert!(cached.with_extension("refused").exists());
        assert_eq!(build().unwrap_err(), REFUSED);
        std::fs::write(cached.with_extension("refused"), "could not link a program, ").unwrap();
        assert_ne!(build().unwrap_err(), REFUSED);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_drawn_texture_that_starts_in_memory_is_copied_on_the_gpu() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let format = ColorFormat::Rgba8;
        let (base, width, lead, drawn) = (0x1000u32, 32u32, 16u32, 32u32);
        let mut memory = Flat(vec![0; 0x20000]);
        let bytes = width * (lead + drawn) * 4;
        for (i, byte) in memory.0[base as usize..(base + bytes) as usize].iter_mut().enumerate() {
            *byte = (i * 29 + i / 3) as u8;
        }
        let decoded = |memory: &Flat, addr: u32, rows: u32| {
            let mut out = vec![0u8; (width * rows * 4) as usize];
            for y in 0..rows {
                for x in 0..width {
                    let at = (addr + pixel_offset(true, x, y, width, 4) as u32) as usize;
                    let o = ((y * width + x) * 4) as usize;
                    out[o..o + 4].copy_from_slice(&format.decode(&memory.0[at..at + 4]));
                }
            }
            out
        };
        let drawing = base + lead / 8 * 8 * width * 4;
        let index = gles.surface_rows(&mut memory, drawing, (width, drawn), Kind::Color(format), true, None).unwrap();
        gles.surfaces[index].drew((0, drawn));
        let inside = DrawnTexture { addr: drawing, width, height: drawn, format };
        assert!(gles.holds(&inside));
        gles.copy_texture(&mut memory, &inside).unwrap();
        assert_eq!(read_copy(&mut gles, &inside), decoded(&memory, drawing, drawn));
        let over = DrawnTexture { addr: base, width, height: lead + drawn, format };
        assert!(gles.holds(&over));
        gles.copy_texture(&mut memory, &over).unwrap();
        assert_eq!(read_copy(&mut gles, &over), decoded(&memory, base, lead + drawn));
        gles.copy_texture(&mut memory, &over).unwrap();
        assert_eq!(read_copy(&mut gles, &over), decoded(&memory, base, lead + drawn));
        for byte in &mut memory.0[base as usize..base as usize + 64] {
            *byte ^= 0x5A;
        }
        gles.copy_texture(&mut memory, &over).unwrap();
        assert_eq!(read_copy(&mut gles, &over), decoded(&memory, base, lead + drawn));
        assert!(gles.surfaces.iter().any(|s| s.addr == drawing && s.dirty.is_some()));
    }

    #[test]
    fn a_texture_the_cache_replaced_goes_with_its_batch() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let bound = |texels: Arc<[[u8; 4]]>, token: Arc<()>| BoundTexture { texels, packed: None, replacement: None, token, drawn: None, cube: false, linear: false, wrap_s: Wrap::ClampToEdge, wrap_t: Wrap::ClampToEdge, width: 8, height: 8, border: [0.0; 4], levels: 1, lod: Lod::default() };
        let kept = Arc::new(());
        gles.texture(&bound(vec![[1, 2, 3, 4]; 64].into(), kept.clone())).unwrap();
        for picture in 0..50u8 {
            gles.texture(&bound(vec![[picture; 4]; 64].into(), Arc::new(()))).unwrap();
            gles.worker.clone().run(|| ());
            gles.end_batch();
        }
        assert_eq!(gles.textures.len(), 1, "the kept texture alone");
        assert!(gles.textures.values().any(|texture| Arc::ptr_eq(&texture.token, &kept)));
    }

    #[test]
    fn a_texture_inside_a_drawing_of_another_width_is_copied_on_the_gpu() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let format = ColorFormat::Rgba8;
        let (base, width, height) = (0x1000u32, 256u32, 128u32);
        let mut memory = Flat(vec![0; 0x40000]);
        for (i, byte) in memory.0[base as usize..(base + width * height * 4) as usize].iter_mut().enumerate() {
            *byte = (i * 31 + i / 7) as u8;
        }
        let index = gles.surface_rows(&mut memory, base, (width, height), Kind::Color(format), true, None).unwrap();
        gles.surfaces[index].drew((0, height));
        for (offset, w, h) in [(0x10000u32, 64u32, 32u32), (0x8000, 128, 64), (0, 512, 16)] {
            let texture = DrawnTexture { addr: base + offset, width: w, height: h, format };
            assert!(gles.retiled_sources(&texture).is_some());
            gles.copy_texture(&mut memory, &texture).unwrap();
            let mut expected = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let at = (texture.addr + pixel_offset(true, x, y, w, 4) as u32) as usize;
                    let o = ((y * w + x) * 4) as usize;
                    expected[o..o + 4].copy_from_slice(&format.decode(&memory.0[at..at + 4]));
                }
            }
            assert_eq!(read_copy(&mut gles, &texture), expected, "{w}x{h} at {offset:X}");
        }
        assert!(gles.surfaces[index].dirty.is_some(), "the drawing stayed on the GPU");
        let (top, below) = (0x20000u32, 0x20000 + 256 * 64 * 4);
        for (i, byte) in memory.0[top as usize..(top + 0x20000) as usize].iter_mut().enumerate() {
            *byte = (i * 13 + i / 5) as u8;
        }
        for (addr, w, h) in [(top, 256, 64), (below, 128, 64)] {
            let index = gles.surface_rows(&mut memory, addr, (w, h), Kind::Color(format), true, None).unwrap();
            gles.surfaces[index].drew((0, h));
        }
        let small = gles.surface_rows(&mut memory, top + 256 * 112 * 4, (64, 16), Kind::Color(ColorFormat::Rgb5A1), true, None).unwrap();
        gles.surfaces[small].drew((0, 16));
        for (height, pieces, apart) in [(96, 2, 0), (128, 3, 1)] {
            let texture = DrawnTexture { addr: top, width: 256, height, format };
            assert_eq!(gles.retiled_sources(&texture).map(|(pieces, apart)| (pieces.len(), apart.len())), Some((pieces, apart)));
            gles.copy_texture(&mut memory, &texture).unwrap();
            let mut expected = vec![0u8; (256 * height * 4) as usize];
            for y in 0..height {
                for x in 0..256 {
                    let at = (top + pixel_offset(true, x, y, 256, 4) as u32) as usize;
                    let o = ((y * 256 + x) * 4) as usize;
                    expected[o..o + 4].copy_from_slice(&format.decode(&memory.0[at..at + 4]));
                }
            }
            assert_eq!(read_copy(&mut gles, &texture), expected, "256x{height} over two drawings");
        }
        assert!(gles.surfaces[small].dirty.is_none(), "the small drawing was written back");
    }

    #[test]
    fn a_texture_past_a_drawing_leaves_drawings_of_other_kinds_below_it_alone() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (base, width, format) = (0x1000u32, 64u32, ColorFormat::Rgba8);
        let mut memory = Flat(vec![0; 0x20000]);
        let index = gles.surface_rows(&mut memory, base, (width, 40), Kind::Color(format), true, None).unwrap();
        gles.surfaces[index].drew((0, 40));
        let below = base + width * 48 * 4;
        let small = gles.surface_rows(&mut memory, below, (16, 16), Kind::Color(ColorFormat::Rgb5A1), true, None).unwrap();
        gles.surfaces[small].drew((0, 16));
        let depth = gles.surface_rows(&mut memory, below + 16 * 16 * 2, (16, 16), Kind::Depth(4), true, None).unwrap();
        gles.surfaces[depth].drew((0, 16));
        let texture = DrawnTexture { addr: base, width, height: 64, format };
        assert_eq!(gles.texture_source(&texture), Some((index, 0)));
        gles.copy_texture(&mut memory, &texture).unwrap();
        assert!(gles.surfaces[small].dirty.is_some() && gles.surfaces[depth].dirty.is_some(), "nothing was written back");
    }

    #[test]
    fn a_fill_over_a_drawings_first_rows_takes_them_from_it() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let base = 0x1000u32;
        let mut memory = Flat(vec![0; 0x100000]);
        let picture = gles.surface_rows(&mut memory, base, (512, 400), Kind::Color(ColorFormat::Rgba8), true, None).unwrap();
        for (from, len, dirty) in [(0, 256 * 320 * 4, Some((160, 400))), (512 * 4 * 8 * 30, 512 * 4 * 8 * 20, Some((0, 240))), (512 * 4 * 8 * 30, 512 * 4 * 8, None), (4, 256 * 320 * 4, None)] {
            gles.surfaces[picture].dirty = Some((0, 400));
            let took = gles.fill_takes_rows(picture, base + from, (base + from + len) as u64);
            assert_eq!(took, dirty.is_some());
            assert_eq!(gles.surfaces[picture].dirty, dirty.or(Some((0, 400))));
        }
        gles.surfaces[picture].dirty = Some((160, 240));
        assert!(gles.fill_takes_rows(picture, base, base as u64 + 512 * 4 * 304));
        assert_eq!(gles.surfaces[picture].dirty, None);
    }

    #[test]
    fn only_a_drawing_flushed_by_itself_is_read_after() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (addr, len) = (0x1000u32, 64 * 64 * 2);
        let mut memory = Flat(vec![0; 0x10000]);
        let face = gles.surface_rows(&mut memory, addr, (64, 64), Kind::Color(ColorFormat::Rgba4), true, None).unwrap();
        assert!(gles.drawn_over(&[(addr, len)]).is_empty(), "nothing drawn yet");
        gles.surfaces[face].drew((0, 64));
        assert!(gles.drawn_over(&[(0, 0x10000), (addr, len / 2), (addr + 8, len)]).is_empty(), "flushes of more, less and elsewhere");
        assert_eq!(gles.drawn_over(&[(0, 0x10000), (addr, len)]), [(addr, len)]);
    }

    fn as_this_driver_samples_depth(gles: &Gles, words: &[u8]) -> Vec<u8> {
        const FLOAT_BITS_SOURCE: &str = "#version 310 es\nprecision highp float;\nprecision highp int;\nuniform highp sampler2D depth;\nlayout(location = 0) out highp uvec4 color;\nvoid main() { color = uvec4(floatBitsToUint(texelFetch(depth, ivec2(gl_FragCoord.xy), 0).r)) >> uvec4(0, 8, 16, 24) & 255u; }\n";
        let words: Vec<u32> = words.chunks_exact(4).map(|word| u32::from_le_bytes(word.try_into().unwrap())).collect();
        let uploaded: Vec<u8> = words.iter().flat_map(|word| word.rotate_left(8).to_ne_bytes()).collect();
        let mut sampled = vec![0u8; uploaded.len()];
        let width = words.len() as i32;
        gles.worker.run(|| unsafe {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            disturb();
            let texture = |format| {
                let texture = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, format, width, 1);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
                texture
            };
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            let bits = texture(glow::RGBA8UI);
            let depth = texture(glow::DEPTH24_STENCIL8);
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, width, 1, glow::DEPTH_STENCIL, glow::UNSIGNED_INT_24_8, glow::PixelUnpackData::Slice(Some(&uploaded)));
            let framebuffer = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(bits), 0);
            gl.viewport(0, 0, width, 1);
            for test in [glow::SCISSOR_TEST, glow::BLEND, glow::DEPTH_TEST, glow::STENCIL_TEST, glow::CULL_FACE] {
                gl.disable(test);
            }
            gl.color_mask(true, true, true, true);
            gl.bind_vertex_array(Some(gl.create_vertex_array().unwrap()));
            gl.use_program(Some(link(gl, PACK_VERTEX_SOURCE, FLOAT_BITS_SOURCE).unwrap()));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.read_pixels(0, 0, width, 1, glow::RGBA_INTEGER, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut sampled)));
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        });
        let one_float_step = 1;
        words
            .iter()
            .zip(sampled.chunks_exact(4))
            .flat_map(|(word, bits)| {
                let (depth, bits) = (word & 0xFF_FFFF, u32::from_le_bytes(bits.try_into().unwrap()));
                let exact = (depth as f64 / 16_777_215.0) as f32;
                assert!(bits.abs_diff(exact.to_bits()) <= one_float_step, "the driver samples depth {depth:06X} as {}, not {exact}", f32::from_bits(bits));
                let back = (f32::from_bits(bits) * 16_777_215.0).round_ties_even() as u32;
                (word & 0xFF00_0000 | back).to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn a_depth_buffer_from_memory_goes_back_to_it_as_it_came() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (addr, width, height) = (0x1000u32, 32u32, 16u32);
        let len = (width * height * 4) as usize;
        let mut memory = Flat(vec![0; 0x10000]);
        for (i, byte) in memory.0[addr as usize..addr as usize + len].iter_mut().enumerate() {
            *byte = (i * 37 + i / 5) as u8;
        }
        let mut expected = memory.0.clone();
        let came = as_this_driver_samples_depth(&gles, &memory.0[addr as usize..addr as usize + len]);
        expected[addr as usize..addr as usize + len].copy_from_slice(&came);
        let depth = gles.surface_rows(&mut memory, addr, (width, height), Kind::Depth(4), true, None).unwrap();
        gles.surfaces[depth].drew((0, height));
        memory.0[addr as usize..addr as usize + len].fill(0);
        gles.surfaces[depth].shadow.fill(0);
        gles.write_back(&mut memory, vec![depth]).unwrap();
        assert!(memory.0 == expected, "depth and stencil came back changed");
    }

    #[test]
    fn a_game_program_gets_its_combiners_as_straight_code() {
        let fragment = fragment_source(&[0u32; FRAGMENT_CONSTANTS], false, &[]);
        assert!(!fragment.lines().any(|line| line.trim_start().starts_with("combine_stage(")), "the combiner stages went in as calls");
    }

    #[test]
    fn every_generic_stand_in_builds() {
        let gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let worker = gles.worker.clone();
        let times = worker.run(|| {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            let mut times = Vec::new();
            for writes_depth in [false, true] {
                for unbordered in [0, 0x400] {
                    for lighting in [0, 1] {
                        let mut constants = [0u32; FRAGMENT_CONSTANTS];
                        constants[25] = unbordered;
                        constants[26] = lighting;
                        constants[28] = if writes_depth { WRITES_DEPTH } else { 0 };
                        let fragment = fragment_source(&generic_constants(&constants), writes_depth, &[]);
                        let started = std::time::Instant::now();
                        if let Err(error) = build_program(gl, VERTEX_SOURCE, &fragment, None) {
                            panic!("a stand-in did not build, {error}");
                        }
                        times.push(started.elapsed().as_millis());
                    }
                }
            }
            times
        });
        eprintln!("the stand-ins built in {times:?} ms");
    }

    #[test]
    fn separable_stages_put_together_validate() {
        let gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        if (0..PIPELINE_FNS.len()).any(|index| pipeline_fn(index) == 0) {
            crate::skipped("no program pipelines here");
            return;
        }
        let worker = gles.worker.clone();
        let failures = worker.run(|| {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            let mut failures = Vec::new();
            for writes_depth in [false, true] {
                for lighting in [0, 1] {
                    let mut constants = [0u32; FRAGMENT_CONSTANTS];
                    constants[26] = lighting;
                    constants[28] = if writes_depth { WRITES_DEPTH } else { 0 };
                    let fragment = fragment_source(&generic_constants(&constants), writes_depth, &[]);
                    let token = build_separable(gl, VERTEX_SOURCE, &fragment).expect("the stages build");
                    let (vertex, fragment) = SEPARATE.lock().unwrap().as_ref().unwrap()[&(SHARE_GROUP.get(), token)];
                    unsafe {
                        let generate: extern "system" fn(i32, *mut u32) = std::mem::transmute(pipeline_fn(1));
                        let stages_of: extern "system" fn(u32, u32, u32) = std::mem::transmute(pipeline_fn(3));
                        let mut pipeline = 0u32;
                        generate(1, &mut pipeline);
                        stages_of(pipeline, VERTEX_SHADER_BIT, vertex.0.get());
                        stages_of(pipeline, FRAGMENT_SHADER_BIT, fragment.0.get());
                        let validate: extern "system" fn(u32) = std::mem::transmute(pipeline_fn(5));
                        let status: extern "system" fn(u32, u32, *mut i32) = std::mem::transmute(pipeline_fn(6));
                        let log: extern "system" fn(u32, i32, *mut i32, *mut u8) = std::mem::transmute(pipeline_fn(7));
                        validate(pipeline);
                        let mut valid = 0;
                        status(pipeline, glow::VALIDATE_STATUS, &mut valid);
                        if valid == 0 {
                            let mut text = vec![0u8; 4096];
                            let mut length = 0;
                            log(pipeline, text.len() as i32, &mut length, text.as_mut_ptr());
                            failures.push(format!("depth {writes_depth}, lighting {lighting}: {}", String::from_utf8_lossy(&text[..length.max(0) as usize])));
                        }
                    }
                    delete_program(gl, token);
                }
            }
            failures
        });
        assert!(failures.is_empty(), "pipelines that did not validate: {failures:#?}");
    }

    #[test]
    fn draws_alike_but_for_their_meshes_go_as_one() {
        let name = |n: u32| std::num::NonZeroU32::new(n).unwrap();
        let mesh = |base: u8, vertices: usize, indices: &[u16], prepared: bool, uniform: u32| {
            let positions: Arc<[u8]> = (0..vertices * 8).map(|i| base.wrapping_add(i as u8)).collect::<Vec<u8>>().into();
            let colors: Arc<[u8]> = (0..vertices * 4).map(|i| 200u8.wrapping_add(base).wrapping_add(i as u8)).collect::<Vec<u8>>().into();
            let bytes: Vec<u8> = indices.iter().flat_map(|index| index.to_le_bytes()).collect();
            let low = *indices.iter().min().unwrap() as u32;
            let geometry = Submit::Shaded {
                viewport: [0, 0, 400, 240], cull: 0, uniforms: Arc::from([uniform; 8]), uniforms_hash: words_hash(&[uniform; 8]),
                attributes: Attributes::Resident {
                    arrays: vec![positions, colors],
                    slots: vec![(0, Attribute::Array { offset: 0, ty: 3, count: 2, stride: 8 }), (1, Attribute::Array { offset: 0, ty: 1, count: 4, stride: 4 }), (0, Attribute::Constant([1.0; 4]))],
                    streamed: 0,
                },
                indices: if prepared { Vec::new() } else { bytes.clone() },
                count: indices.len() as i32,
                range: (low, vertices as u32 - 1),
                resident_indices: prepared.then(|| Arc::from(bytes)),
            };
            Held::Draw(
                DrawJob {
                    occlusion: None, framebuffer: glow::NativeFramebuffer(name(1)), program: glow::NativeProgram(name(2)), fingerprint: 0, depth_range: (0.0, 1.0), scissor: [0, 0, 400, 240], color_mask: 0xF,
                    blend: None, depth: Some(glow::LESS), depth_mask: true, stencil: None, bound: [(glow::NativeTexture(name(3)), None); 6], cube: None,
                    uniforms: Arc::from([7; 4]), uniforms_hash: words_hash(&[7; 4]), vertex_array: glow::NativeVertexArray(name(4)), shaded_array: glow::NativeVertexArray(name(5)),
                    geometry, targets: [None, None], sources: [None; 3], tables: None, shadow: None,
                },
                GlRef(std::ptr::null()),
            )
        };
        let mut big = vec![mesh(0, 3, &[0, 1, 2], false, 1), mesh(0, MERGED_BYTES / 12, &[0, 1, 2], false, 1)];
        merge_alike(&mut big);
        assert_eq!(big.len(), 2);
        let mut held = vec![mesh(0, 3, &[0, 1, 2], false, 1), mesh(50, 4, &[1, 2, 3], false, 1), mesh(100, 3, &[0, 2, 1], true, 1), mesh(150, 3, &[0, 1, 2], false, 2)];
        assert_eq!(draws_and_alike(&held), (4, 2));
        merge_alike(&mut held);
        assert_eq!(held.len(), 2, "the three alike go as one, the one with other shading stays apart");
        let Held::Draw(job, _) = &held[0] else { panic!("a draw") };
        let Submit::Shaded { attributes: Attributes::Fetched { bytes, slots }, indices, count, range, resident_indices, .. } = &job.geometry else { panic!("merged into fetched arrays") };
        assert_eq!((*count, *range, resident_indices.is_none()), (9, (0, 9), true));
        let indices: Vec<u16> = indices.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        assert_eq!(indices, [0, 1, 2, 4, 5, 6, 7, 9, 8]);
        assert!(slots[0] == Attribute::Array { offset: 0, ty: 3, count: 2, stride: 8 });
        assert!(slots[1] == Attribute::Array { offset: 80, ty: 1, count: 4, stride: 4 });
        assert!(slots[2] == Attribute::Constant([1.0; 4]));
        let expect_positions: Vec<u8> = (0..24).map(|i| i as u8).chain((0..32).map(|i| 50 + i as u8)).chain((0..24).map(|i| 100 + i as u8)).collect();
        assert_eq!(&bytes[..80], &expect_positions[..]);
        let expect_colors: Vec<u8> = (0..12).map(|i| 200 + i as u8).chain((0..16).map(|i| 250u8.wrapping_add(i as u8))).chain((0..12).map(|i| 44 + i as u8)).collect();
        assert_eq!(&bytes[80..120], &expect_colors[..]);
    }

    #[test]
    fn a_separable_stage_goes_with_the_last_program_that_had_it() {
        let gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        if (0..PIPELINE_FNS.len()).any(|index| pipeline_fn(index) == 0) {
            crate::skipped("no program pipelines here");
            return;
        }
        let worker = gles.worker.clone();
        worker.run(|| {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            let held = |stage: glow::Program| STAGE_PROGRAMS.lock().unwrap().as_ref().unwrap().iter().any(|(&(group, _, _), &kept)| group == SHARE_GROUP.get() && kept == stage);
            let tokens: Vec<glow::Program> = [0, 1]
                .map(|lighting| {
                    let mut constants = [0u32; FRAGMENT_CONSTANTS];
                    constants[26] = lighting;
                    build_separable(gl, VERTEX_SOURCE, &fragment_source(&generic_constants(&constants), false, &[])).expect("the stages build")
                })
                .into();
            let stages: Vec<(glow::Program, glow::Program)> = tokens.iter().map(|token| SEPARATE.lock().unwrap().as_ref().unwrap()[&(SHARE_GROUP.get(), *token)]).collect();
            assert_eq!(stages[0].0, stages[1].0, "the two share their vertex stage");
            delete_program(gl, tokens[0]);
            assert!(held(stages[0].0), "the vertex stage the other program has stays");
            assert!(!held(stages[0].1), "the fragment stage only the first had goes");
            delete_program(gl, tokens[1]);
            assert!(!held(stages[1].0) && !held(stages[1].1), "the last program takes its stages with it");
        });
    }

    #[test]
    fn only_a_small_draw_without_a_stand_in_or_a_shadow_map_waits_for_its_own_program() {
        assert!(!waits_for_own(false, false, false), "others are skipped or go with a stand-in");
        assert!(waits_for_own(true, false, false), "a small draw is never left out");
        assert!(!waits_for_own(true, false, true), "but goes with a built stand-in");
        assert!(waits_for_own(false, true, true), "no stand-in writes a shadow map");
    }

    #[test]
    fn the_compiler_queue_takes_what_draws_need_before_stand_ins() {
        let job = |name: &str, stand_in: bool| {
            let mut constants = [0u32; FRAGMENT_CONSTANTS];
            constants[29] = stand_in as u32;
            Compile { key: (constants, false, Vec::new(), 0), vertex: name.to_owned(), fragment: String::new(), cached: None, preload: false, saved: false, load: false }
        };
        let queue = Queue::new();
        for (name, stand_in) in [("stand-in 1", true), ("stand-in 2", true), ("draw 1", false), ("stand-in 3", true), ("draw 2", false)] {
            assert!(queue.send(job(name, stand_in)).is_ok());
        }
        let order: Vec<String> = std::iter::from_fn(|| {
            let mut jobs = queue.jobs.lock().unwrap();
            jobs.0.pop_front().or_else(|| jobs.1.pop_front()).map(|job| job.vertex)
        })
        .collect();
        assert_eq!(order, ["draw 1", "draw 2", "stand-in 1", "stand-in 2", "stand-in 3"]);
        queue.close();
        assert!(queue.take().is_none());
        assert!(queue.send(job("late", false)).is_err());
    }

    #[test]
    fn the_start_waits_on_builds_and_loads_go_on_behind_the_game() {
        let job = |id: u32, preload: bool, load: bool| {
            let mut constants = [0u32; FRAGMENT_CONSTANTS];
            constants[0] = id;
            Compile { key: (constants, false, Vec::new(), 0), vertex: id.to_string(), fragment: String::new(), cached: None, preload, saved: false, load }
        };
        let queue = Queue::new();
        for (id, preload, load) in [(1, true, true), (2, true, false), (3, true, true), (4, true, false), (5, false, false), (6, false, true)] {
            assert!(queue.send(job(id, preload, load)).is_ok());
        }
        queue.bump(&job(3, true, true).key);
        let order: Vec<String> = std::iter::from_fn(|| queue.jobs.lock().unwrap().0.pop_front().map(|job| job.vertex)).collect();
        assert_eq!(order, ["3", "5", "6", "2", "4", "1"]);
    }

    #[test]
    fn a_vertex_program_is_built_for_the_switches_it_reads() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let mut unit = ShaderUnit::new();
        for k in 0..4u32 {
            let at = 3 * k as usize;
            unit.program[at] = 0x27 << 26 | k << 22 | (at as u32 + 2) << 10 | 1;
            unit.program[at + 1] = 0x13 << 26 | k << 12;
            unit.program[at + 2] = 0x13 << 26 | (k + 4) << 12;
        }
        unit.program[12] = 0x22 << 26;
        unit.descriptors[0] = 0xF | 0x1B << 5;
        unit.prepare();
        let semantics: [u32; SEMANTICS] = std::array::from_fn(|i| if i < 4 { i as u32 } else { u32::MAX });
        let mut built = |gles: &mut Gles, bools: u16| {
            unit.bool_uniforms = bools;
            gles.drawn_vertex_stage(&unit, semantics).expect("translated")
        };
        assert_eq!(built(&mut gles, 0b1), built(&mut gles, 0b1_0000_0001));
        let variants: std::collections::HashSet<u64> = (0..8).map(|bools| built(&mut gles, bools)).collect();
        assert_eq!(variants.len(), 8);
        let rest: Vec<u64> = (8..16).map(|bools| built(&mut gles, bools)).collect();
        let whole = gles.vertex_stage(&unit, semantics, None).expect("translated");
        assert!(!variants.contains(&whole));
        assert!(rest.iter().all(|&built| built == whole));
    }

    #[test]
    fn a_ring_takes_more_than_a_quarter_of_itself() {
        let gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (size, at, read) = gles.worker.run(|| {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            let mut ring = Ring::new(gl, glow::ARRAY_BUFFER, 1 << 20, 16).unwrap();
            ring.push(gl, glow::ARRAY_BUFFER, &[1; 1000]).unwrap();
            let big: Vec<u8> = (0..600_000u32).map(|k| k as u8).collect();
            let at = ring.push(gl, glow::ARRAY_BUFFER, &big).unwrap();
            let read = ring.mapped.as_ref().map(|(base, _)| unsafe { std::slice::from_raw_parts(base.add(at), big.len()) } == big.as_slice());
            (ring.size, at, read)
        });
        assert!(size >= 4 * 600_016, "{size}");
        assert!(read != Some(false), "{at}");
    }

    #[test]
    fn programs_sharing_a_vertex_stage_compile_it_once() {
        let gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        if separable() {
            return;
        }
        const VERTEX: &str = "#version 310 es\nvoid main() { gl_Position = vec4(0.0, 0.0, 0.0, 1.0); }\n";
        let fragment = |red: f32| format!("#version 310 es\nprecision mediump float;\nlayout(location = 0) out vec4 color;\nvoid main() {{ color = vec4({red:.1}, 0.0, 0.0, 1.0); }}\n");
        let (first, second) = (fragment(0.5), fragment(1.0));
        let worker = gles.worker.clone();
        let kept = worker.run(move || {
            let gl = GL_CONTEXT.with(|gl| gl.get()).expect("the GL thread's context");
            assert!(build_program(gl, VERTEX, &first, None).is_ok());
            let after_one = SHADERS.with(|shaders| shaders.borrow().len());
            assert!(build_program(gl, VERTEX, &second, None).is_ok());
            assert!(build_program(gl, VERTEX, "#version 310 es\nthis is not glsl\n", None).is_err());
            assert!(build_program(gl, VERTEX, &first, None).is_ok());
            (after_one, SHADERS.with(|shaders| shaders.borrow().len()))
        });
        assert_eq!(kept, (2, 3));
    }

    #[test]
    fn a_shrinking_transfer_from_memory_into_a_drawing_matches_the_console() {
        shrinking_transfer(false);
        shrinking_transfer(true);
    }

    fn shrinking_transfer(drawing_first: bool) {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let format = ColorFormat::Rgba8;
        let (input, output, width, lead, drawn) = (0x1000u32, 0x10000u32, 32u32, 16u32, 32u32);
        let mut memory = Flat(vec![0; 0x20000]);
        let bytes = width * (lead + drawn) * 4;
        for (i, byte) in memory.0[input as usize..(input + bytes) as usize].iter_mut().enumerate() {
            *byte = (i * 37 + i / 5) as u8;
        }
        let drawing = if drawing_first { input } else { input + lead / 8 * 8 * width * 4 };
        let index = gles.surface_rows(&mut memory, drawing, (width, drawn), Kind::Color(format), true, None).unwrap();
        gles.surfaces[index].drew((0, drawn));
        let (out_width, out_height) = (width / 2, (lead + drawn) / 2);
        let transfer = Transfer {
            input,
            output,
            input_width: width,
            input_height: lead + drawn,
            output_width: out_width,
            output_height: out_height,
            copy: (out_width, out_height),
            scale: (2, 2),
            flip: false,
            input_linear: false,
            output_tiled: true,
            input_format: format,
            output_format: format,
            column: 0,
        };
        let mut expected = vec![0u8; (out_width * out_height * 4) as usize];
        for y in 0..out_height {
            for x in 0..out_width {
                let mut sum = [0u32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let at = (input + pixel_offset(true, x * 2 + dx, y * 2 + dy, width, 4) as u32) as usize;
                    let pixel = format.decode(&memory.0[at..at + 4]);
                    for c in 0..4 {
                        sum[c] += pixel[c] as u32;
                    }
                }
                let at = pixel_offset(true, x, y, out_width, 4);
                format.encode(sum.map(|c| ((c + 2) / 4) as u8), &mut expected[at..at + 4]);
            }
        }
        assert!(gles.display_transfer(&mut memory, &transfer).unwrap());
        assert!(gles.surfaces.iter().any(|s| s.addr == drawing && s.dirty.is_some()));
        gles.flush(&mut memory).unwrap();
        assert_eq!(&memory.0[output as usize..output as usize + expected.len()], &expected[..], "drawing first {drawing_first}");
    }

    #[test]
    fn a_transfer_out_of_a_linear_picture_stays_on_the_gpu() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let format = ColorFormat::Rgba8;
        let (input, output, width, height) = (0x1000u32, 0x10000u32, 32u32, 48u32);
        let mut memory = Flat(vec![0; 0x20000]);
        for (i, byte) in memory.0[input as usize..(input + width * height * 4) as usize].iter_mut().enumerate() {
            *byte = (i * 37 + i / 5) as u8;
        }
        for flip in [false, true] {
            let index = gles.surface_rows(&mut memory, input, (width, height), Kind::Color(format), false, None).unwrap();
            gles.surfaces[index].drew((0, height));
            let transfer = Transfer {
                input,
                output,
                input_width: width,
                input_height: height,
                output_width: width,
                output_height: height,
                copy: (width, height),
                scale: (1, 1),
                flip,
                input_linear: true,
                output_tiled: true,
                input_format: format,
                output_format: format,
                column: 0,
            };
            let mut expected = vec![0u8; (width * height * 4) as usize];
            for y in 0..height {
                for x in 0..width {
                    let from = if flip { height - 1 - y } else { y };
                    let at = (input + pixel_offset(false, x, from, width, 4) as u32) as usize;
                    let to = pixel_offset(true, x, y, width, 4);
                    expected[to..to + 4].copy_from_slice(&memory.0[at..at + 4]);
                }
            }
            assert!(gles.display_transfer(&mut memory, &transfer).unwrap());
            assert!(gles.surfaces.iter().any(|s| s.addr == input && !s.tiled && s.dirty.is_some()), "the picture stayed on the GPU");
            gles.flush(&mut memory).unwrap();
            assert_eq!(&memory.0[output as usize..output as usize + expected.len()], &expected[..], "flip {flip}");
        }
    }

    #[test]
    fn a_drawn_transfer_writes_the_same_bytes_as_a_computed_one() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        if vulkan() {
            return;
        }
        let formats = [ColorFormat::Rgba8, ColorFormat::Rgb8, ColorFormat::Rgb565, ColorFormat::Rgb5A1, ColorFormat::Rgba4];
        let shapes = [(false, 32, 48, 48, 0, 0), (true, 32, 48, 48, 0, 0), (false, 24, 40, 48, 0, 8), (true, 24, 40, 40, 0, 8), (false, 16, 48, 48, 8, 0), (true, 16, 48, 48, 8, 0)];
        let (input, output, width, height) = (0x1000u32, 0x10000u32, 32u32, 48u32);
        for quarters in [4, 8] {
            for input_format in formats {
                for output_format in formats {
                    for (flip, copy_width, copy_height, output_height, column, first_row) in shapes {
                        let [computed, drawn] = [false, true].map(|drawn| {
                            let mut memory = Flat((0..0x20000usize).map(|i| (i * 37 + i / 5 + i / 251) as u8).collect());
                            gles.forget(&mut memory).unwrap();
                            gles.rescale(&mut memory, quarters).unwrap();
                            gles.draws_transfers = drawn;
                            let index = gles.surface_rows(&mut memory, input, (width, height), Kind::Color(input_format), true, None).unwrap();
                            gles.surfaces[index].drew((0, height));
                            let transfer = Transfer {
                                input: input + first_row * width * Kind::Color(input_format).bytes(),
                                output,
                                input_width: width,
                                input_height: height - first_row,
                                output_width: width,
                                output_height,
                                copy: (copy_width, copy_height),
                                scale: (1, 1),
                                flip,
                                input_linear: false,
                                output_tiled: false,
                                input_format,
                                output_format,
                                column,
                            };
                            assert!(gles.display_transfer(&mut memory, &transfer).unwrap());
                            gles.flush(&mut memory).unwrap();
                            memory.0[output as usize..].to_vec()
                        });
                        assert!(computed == drawn, "{input_format:?} to {output_format:?} flip {flip} {copy_width}x{copy_height} column {column} row {first_row} at {quarters} quarters");
                    }
                }
            }
        }
        assert!(gles.transfer_drawer.is_some());
    }

    #[test]
    fn a_transfer_of_a_drawn_depth_buffer_stays_on_the_gpu_and_sends_its_bytes() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (width, height) = (32u32, 48u32);
        for (case, (flip, output_tiled, first, rows)) in [(true, false, 0, height), (false, false, 0, height), (false, true, 8, 32), (true, true, 16, 32)].into_iter().enumerate() {
            let input = 0x1000 + case as u32 * 0x10000;
            let output = input + 0x8000;
            let mut memory = Flat(vec![0; 0x50000]);
            let size = (width * height * 4) as usize;
            for (i, byte) in memory.0[input as usize..input as usize + size].iter_mut().enumerate() {
                *byte = (i * 37 + i / 5) as u8;
            }
            let start = input + first / 8 * 8 * width * 4;
            let sampled = as_this_driver_samples_depth(&gles, &memory.0[start as usize..input as usize + size]);
            let mut expected = vec![0u8; (width * rows * 4) as usize];
            for y in 0..rows {
                for x in 0..width {
                    let from = pixel_offset(true, x, y, width, 4);
                    let to = pixel_offset(output_tiled, x, if flip { rows - 1 - y } else { y }, width, 4);
                    expected[to..to + 4].copy_from_slice(&sampled[from..from + 4]);
                }
            }
            let depth = gles.surface_rows(&mut memory, input, (width, height), Kind::Depth(4), true, None).unwrap();
            gles.surfaces[depth].drew((0, height));
            let transfer = Transfer {
                input: start,
                output,
                input_width: width,
                input_height: rows,
                output_width: width,
                output_height: rows,
                copy: (width, rows),
                scale: (1, 1),
                flip,
                input_linear: false,
                output_tiled,
                input_format: ColorFormat::Rgba8,
                output_format: ColorFormat::Rgba8,
                column: 0,
            };
            assert!(gles.display_transfer(&mut memory, &transfer).unwrap(), "flip {flip}");
            assert!(gles.surfaces.iter().any(|s| s.kind == Kind::Depth(4) && s.dirty.is_some()), "the depth buffer wasn't read back");
            gles.flush(&mut memory).unwrap();
            assert!(memory.0[output as usize..output as usize + expected.len()] == expected[..], "flip {flip} tiled {output_tiled} from {first}");
        }
    }

    #[test]
    fn a_texture_copy_of_a_drawing_stays_on_the_gpu_and_copies_it_exactly() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (source, target, width, height) = (0x1000u32, 0x8000u32, 32u32, 32u32);
        for format in [ColorFormat::Rgba8, ColorFormat::Rgb565] {
            let size = width * height * format.bytes_per_pixel() as u32;
            let mut memory = Flat(vec![0; 0x20000]);
            for (i, byte) in memory.0[source as usize..(source + size) as usize].iter_mut().enumerate() {
                *byte = (i * 37 + i / 5) as u8;
            }
            let index = gles.surface_rows(&mut memory, source, (width, height), Kind::Color(format), true, None).unwrap();
            gles.surfaces[index].drew((0, height));
            let tile_rows = 8 * width * format.bytes_per_pixel() as u32;
            assert!(gles.texture_copy(&mut memory, source + tile_rows, target, 2 * tile_rows, (0, 0), (0, 0)).unwrap());
            gles.flush(&mut memory).unwrap();
            let copied = &memory.0[target as usize..(target + 2 * tile_rows) as usize];
            let original = &memory.0[(source + tile_rows) as usize..(source + 3 * tile_rows) as usize];
            assert_eq!(copied, original, "{format:?}");
            let tile = 64 * format.bytes_per_pixel() as u32;
            for (first_tile, tiles, rows_of_tiles) in [(0u32, 2u32, 3u32), (1, 1, 2), (2, 2, 1)] {
                let start = source + tile_rows + first_tile * tile;
                let (line, skip) = (tiles * tile, tile_rows - tiles * tile);
                let size = line * rows_of_tiles;
                let mut expected = Vec::new();
                for i in 0..rows_of_tiles {
                    let at = (start + i * (line + skip)) as usize;
                    expected.extend_from_slice(&memory.0[at..at + line as usize]);
                }
                let target = 0xC000;
                let index = gles.surfaces.iter().position(|s| s.addr == source && s.kind == Kind::Color(format)).unwrap();
                gles.surfaces[index].drew((0, height));
                assert!(gles.texture_copy(&mut memory, start, target, size, (line, skip), (line, 0)).unwrap(), "{format:?} {first_tile} {tiles}");
                gles.flush(&mut memory).unwrap();
                assert_eq!(&memory.0[target as usize..(target + size) as usize], &expected[..], "{format:?} {first_tile} {tiles}");
            }
            {
                let index = gles.surfaces.iter().position(|s| s.addr == source && s.kind == Kind::Color(format)).unwrap();
                gles.surfaces[index].drew((0, height));
                let (line, skip) = (tile_rows - tile, tile);
                let size = line * 2;
                let target = 0x14000usize;
                for (i, byte) in memory.0[target..target + 2 * tile_rows as usize].iter_mut().enumerate() {
                    *byte = (i * 11) as u8;
                }
                let mut expected = memory.0[target..target + 2 * tile_rows as usize].to_vec();
                for i in 0..2usize {
                    let from = (source + tile_rows) as usize + i * tile_rows as usize;
                    let to = i * tile_rows as usize;
                    expected[to..to + line as usize].copy_from_slice(&memory.0[from..from + line as usize]);
                }
                assert!(gles.texture_copy(&mut memory, source + tile_rows, target as u32, size, (line, skip), (line, skip)).unwrap(), "{format:?} strided");
                gles.flush(&mut memory).unwrap();
                assert_eq!(&memory.0[target..target + 2 * tile_rows as usize], &expected[..], "{format:?} strided");
            }
            assert!(!gles.texture_copy(&mut memory, source + 16, target, tile_rows, (0, 0), (0, 0)).unwrap());
        }
    }

    #[test]
    fn a_copy_into_a_wider_texture_whose_padding_holds_the_drawing_stays_on_the_gpu() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (width, height, padded) = (240u32, 400u32, 256u32);
        let source = 0x80000u32;
        let (line, skip) = (8 * width * 4, 8 * (padded - width) * 4);
        let target = source - (height / 8 * (line + skip) - skip);
        let size = width * height * 4;
        let mut memory = Flat(vec![0; 0x100000]);
        for (i, byte) in memory.0[source as usize..(source + size) as usize].iter_mut().enumerate() {
            *byte = (i * 37 + i / 5) as u8;
        }
        let drawn = memory.0[source as usize..(source + size) as usize].to_vec();
        let index = gles.surface_rows(&mut memory, source, (width, height), Kind::Color(ColorFormat::Rgba8), true, None).unwrap();
        gles.surfaces[index].drew((0, height));
        assert!(gles.texture_copy(&mut memory, source, target, size, (line, 0), (line, skip)).unwrap());
        assert!(gles.surfaces[index].dirty.is_some(), "the drawing was not read back");
        gles.flush(&mut memory).unwrap();
        for row in 0..height / 8 {
            let at = (target + row * (line + skip)) as usize;
            assert_eq!(&memory.0[at..at + line as usize], &drawn[(row * line) as usize..((row + 1) * line) as usize], "row of tiles {row}");
        }
        assert_eq!(&memory.0[source as usize..(source + size) as usize], &drawn[..], "the drawing under the padding");
    }

    #[test]
    fn a_texture_copy_running_past_a_drawing_takes_the_rest_from_memory() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (source, target, width, height) = (0x1000u32, 0x8000u32, 32u32, 24u32);
        let tile_rows = 8 * width * 4;
        let mut memory = Flat(vec![0; 0x20000]);
        for (i, byte) in memory.0[source as usize..(source + 4 * tile_rows) as usize].iter_mut().enumerate() {
            *byte = (i * 37 + i / 5) as u8;
        }
        let index = gles.surface_rows(&mut memory, source, (width, height), Kind::Color(ColorFormat::Rgba8), true, None).unwrap();
        gles.surfaces[index].drew((0, height));
        assert!(gles.texture_copy(&mut memory, source, target, 4 * tile_rows, (0, 0), (0, 0)).unwrap());
        gles.flush(&mut memory).unwrap();
        assert_eq!(&memory.0[target as usize..(target + 4 * tile_rows) as usize], &memory.0[source as usize..(source + 4 * tile_rows) as usize]);
    }

    #[test]
    fn a_copy_from_memory_into_part_of_a_drawing_keeps_it_on_the_gpu() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (target, source, width, height) = (0x1000u32, 0x40000u32, 256u32, 64u32);
        let tile_row = 8 * width * 4;
        let (line, skip, size) = (512u32, tile_row - 512, 512 * height / 8);
        let mut memory = Flat(vec![0; 0x80000]);
        for (i, byte) in memory.0[source as usize..(source + size) as usize].iter_mut().enumerate() {
            *byte = (i * 37 + i / 5) as u8;
        }
        let index = gles.surface_rows(&mut memory, target, (width, height), Kind::Color(ColorFormat::Rgba8), true, None).unwrap();
        gles.current().unwrap();
        gles.clear(index, &[1, 2, 3, 4]).unwrap();
        gles.surfaces[index].drew((0, height));
        assert!(gles.texture_copy(&mut memory, source, target + tile_row - line, size, (line, 0), (line, skip)).unwrap());
        assert!(gles.surfaces[index].dirty.is_some(), "the drawing was not read back");
        gles.flush(&mut memory).unwrap();
        for row in 0..height / 8 {
            let at = (target + row * tile_row) as usize;
            let strip = (source + row * line) as usize;
            assert_eq!(&memory.0[at + skip as usize..at + tile_row as usize], &memory.0[strip..strip + line as usize], "strip, row of tiles {row}");
            assert!(memory.0[at..at + skip as usize].chunks(4).all(|p| p == [1, 2, 3, 4]), "drawing, row of tiles {row}");
        }
    }

    #[test]
    fn a_fill_in_memory_over_a_drawings_first_rows_takes_only_those() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (target, width, height) = (0x1000u32, 32u32, 64u32);
        let half = width * 4 * height / 2;
        let mut memory = Flat(vec![0; 0x8000]);
        let index = gles.surface_rows(&mut memory, target, (width, height), Kind::Color(ColorFormat::Rgba8), true, None).unwrap();
        gles.current().unwrap();
        gles.clear(index, &[1, 2, 3, 4]).unwrap();
        gles.surfaces[index].drew((0, height));
        let (start, end) = (target - 0x800, target + half);
        gles.before_fill(&mut memory, start, end - start, 4).unwrap();
        assert_eq!(gles.surfaces[index].dirty, Some((height / 2, height)), "the drawing was read back");
        memory.0[start as usize..end as usize].fill(0);
        crate::journal::note(start, end - start);
        gles.filled(start, &memory.0[start as usize..end as usize].to_vec()).unwrap();
        assert_eq!(gles.surface_rows(&mut memory, target, (width, height), Kind::Color(ColorFormat::Rgba8), true, None).unwrap(), index);
        gles.surfaces[index].drew((0, height));
        gles.flush(&mut memory).unwrap();
        assert!(memory.0[target as usize..(target + half) as usize].iter().all(|&b| b == 0), "the fill");
        assert!(memory.0[(target + half) as usize..(target + 2 * half) as usize].chunks(4).all(|p| p == [1, 2, 3, 4]), "the drawing");
    }

    #[test]
    fn stored_rows_match_encoding_each_pixel() {
        let (width, height) = (24u32, 16u32);
        let data: Vec<u8> = (0..width * height * 4).map(|i| (i * 37 + i / 7) as u8).collect();
        for format in [ColorFormat::Rgba8, ColorFormat::Rgb8, ColorFormat::Rgb565, ColorFormat::Rgb5A1, ColorFormat::Rgba4] {
            let bpp = format.bytes_per_pixel();
            for tiled in [true, false] {
                for rows in [(0, height), (3, 11)] {
                    let mut expected = vec![0u8; (width * height) as usize * bpp];
                    for y in rows.0..rows.1 {
                        for x in 0..width {
                            let at = (((height - 1 - y) * width + x) * 4) as usize;
                            let out = pixel_offset(tiled, x, y, width, bpp as u32);
                            format.encode([data[at], data[at + 1], data[at + 2], data[at + 3]], &mut expected[out..out + bpp]);
                        }
                    }
                    let mut stored = vec![0u8; expected.len()];
                    match bpp {
                        4 => store_rows::<4>(&data, &mut stored, width, height, tiled, rows, |p| [p[3], p[2], p[1], p[0]]),
                        3 => store_rows::<3>(&data, &mut stored, width, height, tiled, rows, |p| [p[2], p[1], p[0]]),
                        _ => store_rows::<2>(&data, &mut stored, width, height, tiled, rows, |p| {
                            let mut out = [0; 2];
                            format.encode(p, &mut out);
                            out
                        }),
                    }
                    assert!(stored == expected, "{format:?}, tiled {tiled}, rows {rows:?}");
                }
            }
        }
    }

    #[test]
    fn a_drawing_in_another_format_over_a_surface_goes_over_through_memory_s_bytes() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let (addr, len) = (0x1000u32, 0x20000usize);
        let mut memory = Flat(vec![0; 0x30000]);
        let fill = |memory: &mut Flat, seed: usize| {
            for (i, byte) in memory.0[addr as usize..addr as usize + len].iter_mut().enumerate() {
                *byte = (i * seed + i / 7) as u8;
            }
        };
        fill(&mut memory, 11);
        let rgba4 = gles.surface_rows(&mut memory, addr, (256, 256), Kind::Color(ColorFormat::Rgba4), true, None).unwrap();
        fill(&mut memory, 29);
        let drawn = memory.0.clone();
        let rgba8 = gles.surface_rows(&mut memory, addr, (128, 256), Kind::Color(ColorFormat::Rgba8), true, None).unwrap();
        gles.surfaces[rgba8].drew((0, 256));
        fill(&mut memory, 3);
        assert!(gles.reinterpret(rgba4, rgba8).unwrap());
        assert_eq!((gles.surfaces[rgba4].dirty, gles.surfaces[rgba8].dirty), (Some((0, 256)), None));
        let framebuffer = gles.framebuffer(Some(rgba4), None).unwrap();
        let (gl, worker) = (gles.gl, gles.worker.clone());
        let read = worker.run(move || unsafe {
            let mut data = vec![0u8; 256 * 256 * 4];
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.read_pixels(0, 0, 256, 256, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut data)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            data
        });
        for y in 0..256u32 {
            for x in 0..256u32 {
                let at = (addr + pixel_offset(true, x, y, 256, 2) as u32) as usize;
                let o = (((255 - y) * 256 + x) * 4) as usize;
                assert_eq!(read[o..o + 4], ColorFormat::Rgba4.decode(&drawn[at..at + 2]), "at ({x}, {y})");
            }
        }
        assert!(gles.reinterpret(rgba8, rgba4).unwrap());
        let framebuffer = gles.framebuffer(Some(rgba8), None).unwrap();
        let read = worker.run(move || unsafe {
            let mut data = vec![0u8; 128 * 256 * 4];
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.read_pixels(0, 0, 128, 256, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut data)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            data
        });
        for y in 0..256u32 {
            for x in 0..128u32 {
                let at = (addr + pixel_offset(true, x, y, 128, 4) as u32) as usize;
                let o = (((255 - y) * 128 + x) * 4) as usize;
                assert_eq!(read[o..o + 4], ColorFormat::Rgba8.decode(&drawn[at..at + 4]), "back at ({x}, {y})");
            }
        }
    }
    #[test]
    fn a_drawing_at_the_end_of_a_taller_one_s_memory_is_sampled_from_itself() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let format = ColorFormat::Rgba8;
        let (base, width) = (0x1000u32, 256u32);
        let half = width * 256 * 4;
        let mut memory = Flat(vec![0; (base + 2 * half) as usize + 0x1000]);
        for (i, byte) in memory.0[base as usize..(base + 2 * half) as usize].iter_mut().enumerate() {
            *byte = (i * 7 + i / 11) as u8;
        }
        let tall = gles.surface_rows(&mut memory, base, (width, 512), Kind::Color(format), true, None).unwrap();
        gles.surfaces[tall].drew((0, 256));
        for (i, byte) in memory.0[(base + half) as usize..(base + 2 * half) as usize].iter_mut().enumerate() {
            *byte = (i * 13 + 5) as u8;
        }
        let end = gles.surface_rows(&mut memory, base + half, (width, 256), Kind::Color(format), true, None).unwrap();
        gles.surfaces[end].drew((0, 256));
        let decoded = |memory: &Flat, addr: u32| {
            let mut out = vec![0u8; (width * 256 * 4) as usize];
            for y in 0..256 {
                for x in 0..width {
                    let at = (addr + pixel_offset(true, x, y, width, 4) as u32) as usize;
                    let o = ((y * width + x) * 4) as usize;
                    out[o..o + 4].copy_from_slice(&format.decode(&memory.0[at..at + 4]));
                }
            }
            out
        };
        let texture = DrawnTexture { addr: base + half, width, height: 256, format };
        assert!(gles.holds(&texture));
        assert_eq!(gles.texture_source(&texture), Some((end, 0)), "the drawing over its rows, not the taller one");
        gles.copy_texture(&mut memory, &texture).unwrap();
        assert_eq!(read_copy(&mut gles, &texture), decoded(&memory, base + half));
        let start = DrawnTexture { addr: base, width, height: 256, format };
        assert_eq!(gles.texture_source(&start), Some((tall, 0)));
        gles.write_back(&mut memory, vec![end]).unwrap();
        assert!(!gles.holds(&texture), "read from memory");
    }

}
