use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::thread;

use ash::vk;

use super::{BoundTexture, DepthMap, DrawnTexture, Pass, Screen, Wrap, TEXTURE_UNIT_BASES};
use crate::blend::LogicOp;
use crate::fog;
use crate::hitch::{self, Part};
use crate::pack::Material;
use crate::proctex;
use crate::{Picture, ScreenRef};

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static FENCE_WAITS: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));
static READBACKS: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));
pub static GPU_WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy)]
enum Caller {
    Sync,
    Fill,
    Rows,
    Read,
    Flush,
    Picture,
    Room,
}

static CALLERS: [(AtomicU32, AtomicU64); 7] = [const { (AtomicU32::new(0), AtomicU64::new(0)) }; 7];

fn qa_clock() -> Option<std::time::Instant> {
    option_env!("ZAKURO_QA_TRACE").is_some().then(std::time::Instant::now)
}

fn qa_readback(line: std::fmt::Arguments) {
    if option_env!("ZAKURO_QA_TRACE").is_none() {
        return;
    }
    static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static SECOND: AtomicU64 = AtomicU64::new(0);
    static LINES: AtomicU32 = AtomicU32::new(0);
    static TOTAL: AtomicU32 = AtomicU32::new(0);
    let second = SINCE.get_or_init(std::time::Instant::now).elapsed().as_secs();
    if SECOND.swap(second, Ordering::Relaxed) != second {
        LINES.store(0, Ordering::Relaxed);
    }
    if LINES.fetch_add(1, Ordering::Relaxed) < 8 && TOTAL.fetch_add(1, Ordering::Relaxed) < 2000 {
        log::info!(target: "zakuro_gpu::qa", "qa readback {line}");
    }
}

fn note_caller(caller: Caller, start: std::time::Instant) {
    note_wait(&CALLERS[caller as usize], start);
}

pub fn take_caller_stats() -> [(u32, std::time::Duration); 7] {
    std::array::from_fn(|i| (CALLERS[i].0.swap(0, Ordering::Relaxed), std::time::Duration::from_nanos(CALLERS[i].1.swap(0, Ordering::Relaxed))))
}

fn note_wait(bucket: &(AtomicU32, AtomicU64), start: std::time::Instant) {
    bucket.0.fetch_add(1, Ordering::Relaxed);
    bucket.1.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

pub static GPU_TIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GPU_BUSY: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));

pub fn take_gpu_time() -> Option<std::time::Duration> {
    let batches = GPU_BUSY.0.swap(0, Ordering::Relaxed);
    let time = std::time::Duration::from_nanos(GPU_BUSY.1.swap(0, Ordering::Relaxed));
    (batches != 0).then_some(time)
}

pub fn take_wait_stats() -> (u32, std::time::Duration, u32, std::time::Duration) {
    let take = |bucket: &(AtomicU32, AtomicU64)| (bucket.0.swap(0, Ordering::Relaxed), std::time::Duration::from_nanos(bucket.1.swap(0, Ordering::Relaxed)));
    let (waits, wait_time) = take(&FENCE_WAITS);
    let (reads, read_time) = take(&READBACKS);
    (waits, wait_time, reads, read_time)
}
use crate::format::{morton_offset, ColorFormat};
use crate::lighting::{self, Lighting, Tables};
use crate::registers::*;
use crate::device::SharedDevice;
use crate::shader::glsl::{self, SEMANTICS};
use crate::shader::{Program, ShaderUnit, Vec4, DESCRIPTOR_SIZE, INPUT_REGISTERS, PROGRAM_SIZE};
use crate::GpuMemory;
use hasher::{QuickMap, QuickSet};

mod ahead;
mod image_reserve;
use image_reserve::{allocate_block, ImageReserve, PREFETCH_HEADROOM};
mod hasher;
#[cfg(test)]
mod half_step_tests;
#[cfg(test)]
mod pass_tests;
pub(super) mod occlusion;

const SHADE_SPIRV: &[u8] = include_bytes!("../../shaders/shade.vert.spv");
const VERTEX_SPIRV: &[u8] = include_bytes!("../../shaders/raster.vert.spv");
const FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/raster.frag.spv");
const FRAGMENT_DEPTH_SPIRV: &[u8] = include_bytes!("../../shaders/raster_depth.frag.spv");
const TRANSFER_SPIRV: &[u8] = include_bytes!("../../shaders/transfer.comp.spv");
const TRANSFER_HALF_STEP_SPIRV: &[u8] = include_bytes!("../../shaders/transfer_half_step.comp.spv");
const DEPTH_SPIRV: &[u8] = include_bytes!("../../shaders/depth.comp.spv");
const UPRIGHT_SPIRV: &[u8] = include_bytes!("../../shaders/upright.comp.spv");
const UPRIGHT_IMAGE_SPIRV: &[u8] = include_bytes!("../../shaders/upright_image.comp.spv");

const COLOR_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const DEPTH_FORMAT: vk::Format = vk::Format::D24_UNORM_S8_UINT;
const FLOAT_DEPTH_FORMAT: vk::Format = vk::Format::D32_SFLOAT_S8_UINT;

const RING_SIZE: u64 = 64 << 20;
const IN_FLIGHT: usize = 3;
const RING_FLUSH: u64 = RING_SIZE / 2;
const POOL_SETS: usize = 1024;
const MOST_POOLS: usize = 8;
const SPARE_SETS: usize = 64;
const SET_SIZES: [(vk::DescriptorType, u32); 5] = [
    (vk::DescriptorType::COMBINED_IMAGE_SAMPLER, 3),
    (vk::DescriptorType::UNIFORM_BUFFER, 1),
    (vk::DescriptorType::STORAGE_BUFFER, 4),
    (vk::DescriptorType::STORAGE_IMAGE, 2),
    (vk::DescriptorType::SAMPLED_IMAGE, 1),
];
const HEAP_SIZE: u64 = 32 << 20;
const HEAP_FLUSH: u64 = HEAP_SIZE - (8 << 20);
const MOST_ARRAYS: usize = 1 << 14;

const VERTEX_SIZE: usize = 24 * 4;
const PROCTEX_WORDS: usize = 8;
const FOG_WORDS: usize = 4;
const UNIFORM_WORDS: usize = 12 * 4 + 4 + 3 * 4 + 4 + 328 + PROCTEX_WORDS + FOG_WORDS;
const UNIFORM_SIZE: u64 = (UNIFORM_WORDS * 4) as u64;
const TABLES_SIZE: u64 = (24 * 256 + 3 * proctex::MAP_ENTRIES + 4 * proctex::COLOR_ENTRIES + fog::ENTRIES) as u64 * 8;
#[derive(Clone, Copy, PartialEq, Eq)]
struct TablesKey {
    light: [u64; lighting::TABLES],
    procedural: u64,
    fog: u64,
    read: Read,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Read {
    light: u32,
    procedural: bool,
    fog: bool,
}

fn table_hash(table: &[[f32; 2]; 256]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |hash: u64, word: u64| {
        let mixed = (hash ^ word).wrapping_mul(K);
        mixed ^ (mixed >> 29)
    };
    let mut lanes: [u64; 8] = std::array::from_fn(|lane| (lane as u64 + 1).wrapping_mul(0xD6E8_FEB8_6659_FD93));
    for chunk in table.as_chunks::<8>().0 {
        for (lane, &[value, step]) in lanes.iter_mut().zip(chunk) {
            *lane = mix(*lane, u64::from(value.to_bits()) | u64::from(step.to_bits()) << 32);
        }
    }
    lanes.into_iter().fold(0, mix)
}

const PROGRAM_BYTES: u64 = ((PROGRAM_SIZE + DESCRIPTOR_SIZE) * 4) as u64;
const SHADING_WORDS: usize = 96 * 4 + 4 * 4 + 4 + 24 + 4 + 4 + 16 * 4 + 16 * 4;
const SHADING_SIZE: u64 = (SHADING_WORDS * 4) as u64;
pub(super) const MISSING: u32 = u32::MAX;
pub(super) const ZERO: u32 = u32::MAX - 1;

const STAGE_REGISTERS: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
const REG_UPDATE_BUFFER: usize = 0x0E0;
const REG_BUFFER_COLOR: usize = 0x0FD;
const REG_BLEND_COLOR: usize = 0x103;

const COMPARES: [vk::CompareOp; 8] = [
    vk::CompareOp::NEVER,
    vk::CompareOp::ALWAYS,
    vk::CompareOp::EQUAL,
    vk::CompareOp::NOT_EQUAL,
    vk::CompareOp::LESS,
    vk::CompareOp::LESS_OR_EQUAL,
    vk::CompareOp::GREATER,
    vk::CompareOp::GREATER_OR_EQUAL,
];

pub(super) struct Draw<'a> {
    pub(super) registers: &'a [u32],
    pub(super) target: u32,
    pub(super) format: ColorFormat,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) scissor: [i32; 4],
    pub(super) depth: Option<(u32, u32)>,
    pub(super) depth_map: DepthMap,
    pub(super) geometry: Geometry<'a>,
    pub(super) textures: &'a [Option<BoundTexture>; 3],
    pub(super) lighting: Option<&'a Lighting>,
    pub(super) tables: &'a Tables,
    pub(super) proctex: bool,
    pub(super) proctex_tables: &'a proctex::Tables,
    pub(super) fog: bool,
    pub(super) fog_table: &'a fog::Table,
}

type Staged = (u64, u64);

#[derive(Clone, Copy)]
struct ShadingStaged {
    ranges: [Staged; 4],
    index_type: Option<vk::IndexType>,
    kept: bool,
}

#[derive(Clone, Copy, Default)]
struct Set {
    pipeline: Option<vk::Pipeline>,
    viewport: Option<[u32; 6]>,
    cull: Option<vk::CullModeFlags>,
    topology: Option<vk::PrimitiveTopology>,
    scissor: Option<[i32; 4]>,
    depth_test: Option<bool>,
    depth_compare: Option<vk::CompareOp>,
    depth_write: Option<bool>,
    stencil: Option<(bool, u32, u32, bool)>,
    blend_constants: Option<[u32; 4]>,
    blend: Option<(Option<u32>, u32)>,
    logic_op: Option<Option<LogicOp>>,
}

const BINDINGS: usize = 8;

struct Seen {
    watch: u64,
    at: Option<u32>,
}

const HELD_MOST: usize = 256;

const PASS_STAGES: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::from_raw(
    vk::PipelineStageFlags2::FRAGMENT_SHADER.as_raw()
        | vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS.as_raw()
        | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS.as_raw()
        | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT.as_raw(),
);

fn apart(a: (usize, Option<usize>), b: (usize, Option<usize>)) -> bool {
    a.0 != b.0 && (a.1.is_none() || a.1 != b.1) && a.1 != Some(b.0) && b.1 != Some(a.0)
}

#[derive(Clone, Copy)]
struct Recorded {
    color: usize,
    depth: Option<usize>,
    pipeline: vk::Pipeline,
    viewport: vk::Viewport,
    scissor: vk::Rect2D,
    cull: vk::CullModeFlags,
    depth_test: bool,
    depth_compare: vk::CompareOp,
    depth_write: bool,
    stencil_test: bool,
    stencil: (u32, u32),
    writable: bool,
    blend_constants: [f32; 4],
    blend: Option<u32>,
    blend_elided: bool,
    color_mask: u32,
    logic_op: Option<LogicOp>,
    views: [vk::ImageView; 3],
    samplers: [vk::Sampler; 3],
    uniforms: u64,
    tables: u64,
    shaded: Option<ShadingStaged>,
    placed: (u64, u64),
    count: u32,
    topology: vk::PrimitiveTopology,
}

#[allow(clippy::large_enum_variant)]
enum Step {
    Draw(Recorded),
    Clear(vk::ClearAttachment, vk::Rect2D),
}

impl Step {
    fn area(&self) -> vk::Rect2D {
        match self {
            Step::Draw(recorded) => recorded.scissor,
            Step::Clear(_, rect) => *rect,
        }
    }

    fn writes_color(&self) -> bool {
        match self {
            Step::Draw(recorded) => recorded.color_mask != 0,
            Step::Clear(clear, _) => clear.aspect_mask.contains(vk::ImageAspectFlags::COLOR),
        }
    }

    fn writes_depth(&self) -> bool {
        match self {
            Step::Draw(recorded) => recorded.depth_write || (recorded.stencil_test && recorded.writable),
            Step::Clear(..) => !self.writes_color(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TileWork {
    pub(super) passes: u64,
    pub(super) full_loads: u64,
    pub(super) full_stores: u64,
}

const AREA_STEP: i32 = 32;

fn area_around(rects: impl Iterator<Item = vk::Rect2D>, whole: vk::Extent2D) -> vk::Rect2D {
    let [left, top, right, bottom] = rects.fold([i32::MAX, i32::MAX, 0, 0], |[left, top, right, bottom], rect| {
        let (x, y) = (rect.offset.x, rect.offset.y);
        [left.min(x), top.min(y), right.max(x + rect.extent.width as i32), bottom.max(y + rect.extent.height as i32)]
    });
    let (left, top) = (left / AREA_STEP * AREA_STEP, top / AREA_STEP * AREA_STEP);
    let end = |at: i32, most: u32| (at as u32).next_multiple_of(AREA_STEP as u32).min(most);
    let extent = vk::Extent2D { width: end(right, whole.width) - left as u32, height: end(bottom, whole.height) - top as u32 };
    vk::Rect2D { offset: vk::Offset2D { x: left, y: top }, extent }
}

#[derive(Clone, Copy)]
pub(super) enum Geometry<'a> {
    Placed { vertices: &'a [Screen], indices: &'a [u32] },
    Shaded(&'a Shading<'a>),
}

pub(super) struct Shading<'a> {
    pub(super) unit: &'a ShaderUnit,
    pub(super) inputs: Inputs<'a>,
    pub(super) primitives: Primitives<'a>,
    pub(super) semantics: [u32; 24],
    pub(super) viewport: (f32, f32, f32, f32),
    pub(super) narrows: Option<(f32, f32)>,
    pub(super) cull: u32,
}

#[derive(Clone, Copy)]
pub(super) enum Primitives<'a> {
    Triangles(&'a [u32]),
    Raw { strip: bool, order: RawOrder<'a> },
}

#[derive(Clone, Copy)]
pub(super) enum RawOrder<'a> {
    InARow(usize),
    Indexed { bytes: &'a [u8], short: bool, first: u32 },
}

impl RawOrder<'_> {
    pub(super) fn len(&self) -> usize {
        match *self {
            RawOrder::InARow(count) => count,
            RawOrder::Indexed { bytes, short, .. } => bytes.len() >> short as u32,
        }
    }
}

impl Primitives<'_> {
    fn count(&self) -> usize {
        match *self {
            Primitives::Triangles(indices) => indices.len(),
            Primitives::Raw { strip: true, order } => order.len(),
            Primitives::Raw { strip: false, order } => order.len() / 3 * 3,
        }
    }

    pub(super) fn triangles(&self) -> usize {
        match *self {
            Primitives::Raw { strip: true, order } => order.len().saturating_sub(2),
            _ => self.count() / 3,
        }
    }

    fn topology(&self) -> vk::PrimitiveTopology {
        match *self {
            Primitives::Raw { strip: true, .. } => vk::PrimitiveTopology::TRIANGLE_STRIP,
            _ => vk::PrimitiveTopology::TRIANGLE_LIST,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Inputs<'a> {
    Decoded(&'a [[Vec4; INPUT_REGISTERS]]),
    Raw(&'a RawInputs),
}

#[derive(Default)]
pub(super) struct RawInputs {
    pub(super) arrays: Vec<(u32, u32)>,
    pub(super) fields: [Option<RawField>; INPUT_REGISTERS],
    pub(super) defaults: [Vec4; INPUT_REGISTERS],
}

#[derive(Clone, Copy)]
pub(super) struct RawField {
    pub(super) array: usize,
    pub(super) stride: u32,
    pub(super) offset: u32,
    pub(super) ty: u32,
    pub(super) count: u32,
}

#[derive(Default)]
struct Block {
    words: Vec<u32>,
    last: Vec<u32>,
    at: Option<u64>,
}

impl Block {
    fn staged(&self) -> Option<u64> {
        self.at.filter(|_| self.words == self.last)
    }

    fn staged_at(&mut self, offset: u64) {
        std::mem::swap(&mut self.words, &mut self.last);
        self.at = Some(offset);
    }
}

fn vk_error(what: &'static str) -> impl Fn(vk::Result) -> String {
    move |error| format!("could not {what}, {error}")
}

struct Buffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    mapped: *mut u8,
    incoherent: bool,
}

struct Image {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    pooled: Option<(u64, u64)>,
}

const POOL_BLOCK: u64 = 64 << 20;

struct HeapBlock {
    memory: vk::DeviceMemory,
    kind: u32,
    size: u64,
    free: Vec<(u64, u64)>,
}

fn carve(free: &mut Vec<(u64, u64)>, size: u64, align: u64) -> Option<u64> {
    let (index, start) = free.iter().enumerate().find_map(|(i, &(at, len))| {
        let start = at.next_multiple_of(align.max(1));
        (start + size <= at + len).then_some((i, start))
    })?;
    let (at, len) = free.remove(index);
    let mut put = index;
    if start > at {
        free.insert(put, (at, start - at));
        put += 1;
    }
    if start + size < at + len {
        free.insert(put, (start + size, at + len - start - size));
    }
    Some(start)
}

fn uncarve(free: &mut Vec<(u64, u64)>, at: u64, size: u64) {
    let index = free.partition_point(|&(from, _)| from < at);
    free.insert(index, (at, size));
    if index + 1 < free.len() && free[index].0 + free[index].1 == free[index + 1].0 {
        free[index].1 += free[index + 1].1;
        free.remove(index + 1);
    }
    if index > 0 && free[index - 1].0 + free[index - 1].1 == free[index].0 {
        free[index - 1].1 += free[index].1;
        free.remove(index);
    }
}

fn surplus(heap: &[HeapBlock], index: usize) -> bool {
    let empty = |block: &HeapBlock| block.kind == heap[index].kind && block.free == [(0, block.size)];
    empty(&heap[index]) && heap.iter().filter(|block| empty(block)).count() > 1
}

struct Copying {
    staging: Buffer,
    done: Arc<std::sync::atomic::AtomicBool>,
    picture: Arc<crate::pack::Picture>,
    used: u64,
}

struct Films {
    small: Image,
    waiting: Vec<Film>,
}

struct Film {
    buffer: Buffer,
    batch: u64,
    at: Option<u64>,
    screens: [Result<(u32, u32), crate::FilmedScreen>; 2],
}

const FILM_SIZES: [(u32, u32); 2] = [(800, 480), (640, 480)];
const FILMS: usize = 4;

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
    image: Image,
    addr: u32,
    width: u32,
    height: u32,
    kind: Kind,
    tiled: bool,
    shadow: Vec<u8>,
    pixel: Option<[u8; 4]>,
    watch: Option<u64>,
    checked: bool,
    checked_rows: (u32, u32),
    dirty: Option<(u32, u32)>,
    guarded: Option<(u32, u32)>,
    write_guarded: Option<(u32, u32)>,
    cleared: Option<(u32, u32)>,
    stale: Option<(u32, u32)>,
    capture: Option<Capture>,
    native: Option<Image>,
    screen: Option<Capture>,
    upright: Option<Upright>,
    generation: u64,
    twin: Option<Image>,
    twinned: bool,
    twin_generation: u64,
    twin_upright: Option<Upright>,
    read_back: bool,
}

impl Surface {
    fn size(&self) -> u32 {
        self.width * self.height * self.kind.bytes()
    }

    fn overlaps(&self, addr: u32, len: u32) -> bool {
        addr < self.addr + self.size() && self.addr < addr + len
    }

    fn row_bytes(&self) -> u32 {
        self.width * self.kind.bytes()
    }

    fn shadows(&self, range: std::ops::Range<usize>, bytes: &[u8]) -> bool {
        match self.pixel {
            Some(pixel) => {
                debug_assert!(range.start.is_multiple_of(self.kind.bytes() as usize));
                range.end <= self.size() as usize
                    && bytes.len() == range.len()
                    && crate::pattern::holds(bytes, &pixel[..self.kind.bytes() as usize])
            }
            None => self.shadow.get(range) == Some(bytes),
        }
    }

    fn keep(&mut self, bytes: &[u8]) {
        self.watch = None;
        let bpp = self.kind.bytes() as usize;
        let size = self.size() as usize;
        match bytes.get(..bpp).filter(|pixel| bytes.len() == size && crate::pattern::holds(bytes, pixel)) {
            Some(pixel) => self.keep_pixel(pixel),
            None => {
                self.pixel = None;
                self.shadow.clear();
                self.shadow.extend_from_slice(bytes);
            }
        }
    }

    fn keep_pixel(&mut self, pixel: &[u8]) {
        self.watch = None;
        let mut kept = [0; 4];
        kept[..pixel.len()].copy_from_slice(pixel);
        self.pixel = Some(kept);
    }

    fn keep_rows(&mut self, range: std::ops::Range<usize>, pixel: &[u8]) {
        if self.pixel.is_none_or(|kept| kept[..pixel.len()] != *pixel) {
            if let Some(shadow) = self.shadow().get_mut(range) {
                crate::pattern::fill(shadow, pixel);
            }
        }
    }

    fn shadow(&mut self) -> &mut Vec<u8> {
        self.watch = None;
        if let Some(pixel) = self.pixel.take() {
            self.shadow.resize(self.size() as usize, 0);
            crate::pattern::fill(&mut self.shadow, &pixel[..self.kind.bytes() as usize]);
        }
        &mut self.shadow
    }

    fn dirty_overlaps(&self, addr: u32, len: u32) -> bool {
        self.dirty.is_some_and(|(start, end)| {
            let (from, to) = (self.addr + start * self.row_bytes(), self.addr + end * self.row_bytes());
            let overlaps = |from: u32, to: u32| from < to && addr < to && from < addr + len;
            match self.stale {
                Some((stale_from, stale_to)) => {
                    overlaps(from, to.min(self.addr + stale_from)) || overlaps(from.max(self.addr + stale_to), to)
                }
                None => overlaps(from, to),
            }
        })
    }

    fn supersede(&mut self, addr: u32, len: u32) -> bool {
        let start = addr.max(self.addr) - self.addr;
        let end = ((addr as u64 + len as u64).min(self.addr as u64 + self.size() as u64) - self.addr as u64) as u32;
        let joined = match self.stale {
            None => Some((start, end)),
            Some((from, to)) if start <= to && from <= end => Some((from.min(start), to.max(end))),
            Some(_) => None,
        };
        if let Some(span) = joined {
            self.stale = Some(span);
            self.checked = false;
        }
        joined.is_some()
    }

    fn drew(&mut self, (start, end): (u32, u32)) {
        let rows = ((start / 8 * 8).min(self.height), end.div_ceil(8).saturating_mul(8).min(self.height));
        self.dirty = Some(match self.dirty {
            Some((from, to)) => (from.min(rows.0), to.max(rows.1)),
            None => rows,
        });
        self.replaced();
    }

    fn changed(&mut self) {
        self.drew((0, self.height));
    }

    fn guard<M: GpuMemory>(&mut self, memory: &mut M) {
        let row = self.row_bytes();
        if let Some((addr, len)) = widen(&mut self.guarded, self.dirty, self.addr, row) {
            memory.guard(addr, len);
        }
    }

    fn guard_writes<M: GpuMemory>(&mut self, memory: &mut M) {
        let row = self.row_bytes();
        if let Some((addr, len)) = widen(&mut self.write_guarded, self.dirty, self.addr, row) {
            memory.guard_writes(addr, len);
        }
    }

    fn replaced(&mut self) {
        self.generation += 1;
        for capture in [&mut self.capture, &mut self.screen].into_iter().flatten() {
            capture.current = false;
        }
        if let Some(upright) = &mut self.upright {
            upright.current = false;
        }
    }

    fn captured(&self) -> Option<&Capture> {
        self.capture.as_ref().filter(|capture| self.dirty.is_some() && capture.current)
    }

    fn untwin(&mut self) {
        self.twinned = false;
    }

    fn twin_changed(&mut self) {
        self.twin_generation += 1;
    }
}

fn surface_image(kind: Kind, depth_format: vk::Format) -> (vk::Format, vk::ImageUsageFlags, vk::ImageAspectFlags) {
    let (format, usage, aspect) = match kind {
        Kind::Color(_) => (
            COLOR_FORMAT,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::STORAGE,
            vk::ImageAspectFlags::COLOR,
        ),
        Kind::Depth(_) => (
            depth_format,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        ),
    };
    (format, usage | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST, aspect)
}

fn takes_view(usage: vk::ImageUsageFlags) -> bool {
    use vk::ImageUsageFlags as Usage;
    usage.intersects(
        Usage::SAMPLED | Usage::STORAGE | Usage::COLOR_ATTACHMENT | Usage::DEPTH_STENCIL_ATTACHMENT | Usage::INPUT_ATTACHMENT,
    )
}

const MOST_PIPELINE_BYTES: u64 = 64 << 20;

pub(crate) fn pipeline_cache(title: u64) -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(std::path::PathBuf::from);
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Caches"))
    } else {
        var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")))
    }?;
    let dir = dir.join("zakuro");
    let old = dir.join("pipelines.bin");
    if old.exists() {
        match std::fs::remove_file(&old) {
            Ok(()) => log::info!("removed {}, each game keeps its own pipelines now", old.display()),
            Err(error) => log::warn!("could not remove {}, {error}", old.display()),
        }
    }
    Some(dir.join("pipelines").join(format!("{title:016X}.bin")))
}

fn read_pipeline_cache(path: &std::path::Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MOST_PIPELINE_BYTES {
        log::info!("the {} MB of pipelines in {} are compiled again", size >> 20, path.display());
        let _ = std::fs::remove_file(path);
        return None;
    }
    std::fs::read(path).ok()
}

fn save_pipeline_cache(device: &ash::Device, cache: vk::PipelineCache, path: &std::path::Path) {
    let _time = hitch::time(Part::Cache);
    let data = match unsafe { device.get_pipeline_cache_data(cache) } {
        Ok(data) => data,
        Err(error) => {
            log::warn!("could not read the pipeline cache, {error}");
            return;
        }
    };
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let size = data.len();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&partial, data))
        .and_then(|()| std::fs::rename(&partial, path));
    match written {
        Ok(()) => log::debug!(target: "zakuro_gpu::pipelines", "kept {} KB of pipelines in {}", size / 1024, path.display()),
        Err(error) => {
            log::warn!("could not save the pipeline cache to {}, {error}", path.display());
            let _ = std::fs::remove_file(&partial);
        }
    }
}

const SAVE_AFTER_QUIET: std::time::Duration = std::time::Duration::from_secs(3);
const SAVE_AT_MOST_EVERY: std::time::Duration = std::time::Duration::from_secs(15);
const SAVE_AT_LEAST_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

fn save_due_in(since_newest: std::time::Duration, since_saved: std::time::Duration) -> std::time::Duration {
    SAVE_AFTER_QUIET
        .saturating_sub(since_newest)
        .max(SAVE_AT_MOST_EVERY.saturating_sub(since_saved))
        .min(SAVE_AT_LEAST_EVERY.saturating_sub(since_saved))
}

fn warms_pipelines() -> bool {
    crate::backend::renderer_options().map_or(true, |options| options.warm_pipelines)
}

fn exact_ahead() -> bool {
    crate::backend::renderer_options().is_some_and(|options| options.exact_ahead)
}

fn warms_programs() -> bool {
    crate::backend::renderer_options().map_or(true, |options| options.warm_vertex_programs)
}

const MOST_KEYS: usize = 4096;
const MOST_KEY_BYTES: u64 = 16 << 20;
const KEYS_MAGIC: &[u8; 4] = b"ZKPK";
const KEYS_VERSION: u32 = 2;
const DRIVER_BOUND_KEYS_VERSION: u32 = 1;
const DRIVER_BITS: u32 = 3 << 8;
const KEY_BYTES: usize = 1 + 1 + 4 + 4 + FRAGMENT_CONSTANTS * 4;

const LOGIC_OPS: [LogicOp; 16] = [
    LogicOp::Clear,
    LogicOp::And,
    LogicOp::AndReverse,
    LogicOp::Copy,
    LogicOp::Set,
    LogicOp::CopyInverted,
    LogicOp::Noop,
    LogicOp::Invert,
    LogicOp::Nand,
    LogicOp::Or,
    LogicOp::Nor,
    LogicOp::Xor,
    LogicOp::Equivalent,
    LogicOp::AndInverted,
    LogicOp::OrReverse,
    LogicOp::OrInverted,
];

fn keys_path(cache: &std::path::Path) -> std::path::PathBuf {
    cache.with_extension("keys")
}

fn encode_keys(keys: &[PipelineKey]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(12 + keys.len() * KEY_BYTES);
    bytes.extend_from_slice(KEYS_MAGIC);
    bytes.extend_from_slice(&KEYS_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(FRAGMENT_CONSTANTS as u32).to_le_bytes());
    for key in keys.iter().take(MOST_KEYS) {
        let vertex = match key.vertex {
            VertexStage::Placed => 0,
            VertexStage::Interpreted => 1,
            VertexStage::Translated(_) => continue,
        };
        bytes.push(key.blend.is_some() as u8 | (key.depth as u8) << 1 | vertex << 2);
        bytes.push(key.logic_op.map_or(0, |op| LOGIC_OPS.iter().position(|&o| o == op).map_or(0, |i| i as u8 + 1)));
        bytes.extend_from_slice(&key.mask.to_le_bytes());
        bytes.extend_from_slice(&key.blend.unwrap_or(0).to_le_bytes());
        for constant in key.fragment {
            bytes.extend_from_slice(&constant.to_le_bytes());
        }
    }
    bytes
}

fn decode_keys(bytes: &[u8]) -> Vec<PipelineKey> {
    let word = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let constants = match word(4) {
        Some(KEYS_VERSION) => word(8),
        Some(DRIVER_BOUND_KEYS_VERSION) => word(8).map(|header| header & !DRIVER_BITS),
        _ => None,
    };
    if bytes.get(..4) != Some(KEYS_MAGIC) || constants != Some(FRAGMENT_CONSTANTS as u32) {
        return Vec::new();
    }
    let body = &bytes[12..];
    if body.len() % KEY_BYTES != 0 {
        return Vec::new();
    }
    let mut keys = Vec::new();
    for record in body.chunks_exact(KEY_BYTES).take(MOST_KEYS) {
        let word = |at: usize| u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]]);
        let (flags, logic) = (record[0], record[1]);
        let vertex = match flags >> 2 {
            0 => VertexStage::Placed,
            1 => VertexStage::Interpreted,
            _ => return Vec::new(),
        };
        let logic_op = match logic {
            0 => None,
            1..=16 => Some(LOGIC_OPS[logic as usize - 1]),
            _ => return Vec::new(),
        };
        let mut fragment = [0; FRAGMENT_CONSTANTS];
        for (i, constant) in fragment.iter_mut().enumerate() {
            *constant = word(10 + i * 4);
        }
        keys.push(PipelineKey { blend: (flags & 1 != 0).then(|| word(6)), logic_op, mask: word(2), depth: flags & 2 != 0, vertex, fragment });
    }
    keys
}

fn read_keys(path: &std::path::Path) -> Vec<PipelineKey> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() <= MOST_KEY_BYTES => std::fs::read(path).map(|bytes| decode_keys(&bytes)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn save_keys(path: &std::path::Path, keys: &[PipelineKey]) {
    let _time = hitch::time(Part::Cache);
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&partial, encode_keys(keys)))
        .and_then(|()| std::fs::rename(&partial, path));
    if let Err(error) = written {
        log::warn!("could not save the pipeline keys to {}, {error}", path.display());
        let _ = std::fs::remove_file(&partial);
    }
}

fn newest(surface: &Surface, (start, end): (u32, u32)) -> (bool, u32) {
    (surface.dirty.is_some_and(|(from, to)| from < end && start < to), surface.height)
}

fn shown_from<'a>(holding: impl Iterator<Item = (usize, &'a Surface)>, addr: u32, height: u32, guest: &[u8]) -> Option<usize> {
    let mut kept = None;
    for (index, s) in holding {
        let first = (addr - s.addr) / s.row_bytes();
        if newest(s, (first, first + height)).0 {
            return Some(index);
        }
        let shown = (first * s.row_bytes()) as usize..((first + height) * s.row_bytes()) as usize;
        if kept.is_none() && s.shadows(shown, guest) {
            kept = Some(index);
        }
    }
    kept
}

fn rows_filled(surface: &Surface, addr: u32, len: u32) -> Option<(u32, u32)> {
    let row = surface.row_bytes() as u64;
    let start = (addr as u64).max(surface.addr as u64) - surface.addr as u64;
    let end = (addr as u64 + len as u64).min(surface.addr as u64 + surface.size() as u64);
    let end = end.checked_sub(surface.addr as u64)?;
    let whole = |offset: u64| offset.is_multiple_of(row * 8);
    let partial = start > 0 || end < surface.size() as u64;
    (surface.tiled && end > start && partial && whole(start) && whole(end)).then(|| ((start / row) as u32, (end / row) as u32))
}

fn within((from, to): (u32, u32), (start, end): (u32, u32)) -> bool {
    from <= start && end <= to
}

fn joined(known: Option<(u32, u32)>, (start, end): (u32, u32)) -> (u32, u32) {
    match known {
        Some((from, to)) if from <= end && start <= to => (from.min(start), to.max(end)),
        _ => (start, end),
    }
}

fn without((start, end): (u32, u32), (from, to): (u32, u32)) -> Option<(u32, u32)> {
    if from <= start && end <= to {
        None
    } else if from <= start && start < to {
        Some((to, end))
    } else if from < end && end <= to {
        Some((start, from))
    } else {
        Some((start, end))
    }
}

fn decode_color(format: ColorFormat, tiled: bool, size: (u32, u32), bytes: &[u8], out: &mut [u8]) {
    fn take<const BPP: usize>(tiled: bool, (width, height): (u32, u32), bytes: &[u8], out: &mut [u8], decode: impl Fn(&[u8]) -> [u8; 4]) {
        const TILE_ROW: [usize; 8] = [0, 1, 4, 5, 16, 17, 20, 21];
        for y in 0..height {
            let to = ((height - 1 - y) * width) as usize * 4;
            let line = out[to..to + width as usize * 4].as_chunks_mut::<4>().0;
            let whole = if tiled { line.len() / 8 } else { 0 };
            for (tile, eight) in line.as_chunks_mut::<8>().0.iter_mut().take(whole).enumerate() {
                let start = pixel_offset(true, tile as u32 * 8, y, width, BPP as u32);
                let from = &bytes[start..start + 22 * BPP];
                for (rgba, x) in eight.iter_mut().zip(TILE_ROW) {
                    *rgba = decode(&from[x * BPP..(x + 1) * BPP]);
                }
            }
            for (x, rgba) in line.iter_mut().enumerate().skip(whole * 8) {
                let at = pixel_offset(tiled, x as u32, y, width, BPP as u32);
                *rgba = decode(&bytes[at..at + BPP]);
            }
        }
    }
    match format {
        ColorFormat::Rgba8 => take::<4>(tiled, size, bytes, out, |p| ColorFormat::Rgba8.decode(p)),
        ColorFormat::Rgb8 => take::<3>(tiled, size, bytes, out, |p| ColorFormat::Rgb8.decode(p)),
        ColorFormat::Rgb565 => take::<2>(tiled, size, bytes, out, |p| ColorFormat::Rgb565.decode(p)),
        ColorFormat::Rgb5A1 => take::<2>(tiled, size, bytes, out, |p| ColorFormat::Rgb5A1.decode(p)),
        ColorFormat::Rgba4 => take::<2>(tiled, size, bytes, out, |p| ColorFormat::Rgba4.decode(p)),
    }
}

fn pixel_offset(tiled: bool, x: u32, y: u32, width: u32, bpp: u32) -> usize {
    if tiled {
        morton_offset(x, y, width, bpp) as usize
    } else {
        ((y * width + x) * bpp) as usize
    }
}

struct Upright {
    image: Image,
    batch: u64,
    current: bool,
}

struct Capture {
    buffer: Buffer,
    batch: u64,
    current: bool,
    watched: bool,
    pictures: VecDeque<(u64, Arc<Vec<u8>>)>,
}

struct Staging {
    device: Arc<SharedDevice>,
    buffer: Buffer,
    fence: vk::Fence,
    submitted: bool,
}

// SAFETY: the buffer's pointer is to memory that stays mapped while this lives, and only the fence's one holder reads it
unsafe impl Send for Staging {}
unsafe impl Sync for Staging {}

impl Staging {
    fn wait(&self) -> Result<&[u8], String> {
        let device = &self.device.device;
        unsafe {
            hitch::measure(Part::RasterFence, || device.wait_for_fences(&[self.fence], true, u64::MAX)).map_err(vk_error("wait for the GPU"))?;
            if self.buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(self.buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                hitch::measure(Part::Mapping, || device.invalidate_mapped_memory_ranges(&range)).map_err(vk_error("invalidate memory"))?;
            }
            Ok(std::slice::from_raw_parts(self.buffer.mapped, self.buffer.size as usize))
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let device = &self.device.device;
        unsafe {
            if self.submitted {
                let _ = hitch::measure(Part::RasterFence, || device.wait_for_fences(&[self.fence], true, u64::MAX));
            }
            device.destroy_fence(self.fence, None);
            device.destroy_buffer(self.buffer.buffer, None);
            device.free_memory(self.buffer.memory, None);
        }
    }
}

struct Drawn {
    addr: u32,
    rows: (u32, u32),
    width: u32,
    height: u32,
    kind: Kind,
    tiled: bool,
    at: usize,
    len: usize,
    scale2: u32,
    now: Vec<u8>,
    was: Option<Vec<u8>>,
    stale: Option<(usize, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Other,
    Draw,
    Upload,
    Clear,
    Transfer,
    Capture,
    Copy,
    Download,
    Barrier,
    Occlusion,
}

const WORK_NAMES: [&str; 10] = ["other", "draw", "upload", "clear", "transfer", "capture", "copy", "download", "barrier", "occlusion"];

const STATISTICS: vk::QueryPipelineStatisticFlags = vk::QueryPipelineStatisticFlags::from_raw(
    vk::QueryPipelineStatisticFlags::VERTEX_SHADER_INVOCATIONS.as_raw()
        | vk::QueryPipelineStatisticFlags::CLIPPING_PRIMITIVES.as_raw()
        | vk::QueryPipelineStatisticFlags::FRAGMENT_SHADER_INVOCATIONS.as_raw()
        | vk::QueryPipelineStatisticFlags::COMPUTE_SHADER_INVOCATIONS.as_raw(),
);
struct BatchTimes {
    period: f64,
    mask: u64,
    pools: HashMap<vk::CommandBuffer, vk::QueryPool>,
    last_end: Option<u64>,
}

fn busy_ticks(start: u64, end: u64, last_end: Option<u64>, mask: u64) -> u64 {
    let since = |from: u64| {
        let ticks = end.wrapping_sub(from) & mask;
        if ticks > mask / 2 { 0 } else { ticks }
    };
    last_end.map_or(since(start), |last| since(start).min(since(last)))
}

#[test]
fn overlapping_batches_count_once() {
    let mask = u64::MAX >> 16;
    assert_eq!(busy_ticks(100, 150, None, mask), 50);
    assert_eq!(busy_ticks(100, 150, Some(120), mask), 30);
    assert_eq!(busy_ticks(100, 150, Some(80), mask), 50);
    assert_eq!(busy_ticks(100, 150, Some(170), mask), 0);
    assert_eq!(busy_ticks(mask - 9, 40, None, mask), 50);
}

const TIMESTAMPS: u32 = 4096;
const TIMED_BATCHES: u32 = 600;

struct Timing {
    period: f64,
    pools: HashMap<vk::CommandBuffer, (vk::QueryPool, Vec<Work>)>,
    current: Work,
    totals: [f64; WORK_NAMES.len()],
    batches: u32,
    barriers: u64,
    tile_work: TileWork,
    draws: u64,
    statistics: Option<HashMap<vk::CommandBuffer, vk::QueryPool>>,
    counts: [u64; 4],
    waited: [(f64, u32); 2],
}

#[derive(Clone, Copy)]
enum Wait {
    Room,
    Done,
}

// driver bug: Qualcomm's (Adreno 740, 0676.53) writes to freed memory after recording a push descriptor
fn uses_sets(chosen: Option<bool>, driver: vk::DriverId) -> bool {
    chosen.unwrap_or(driver == vk::DriverId::QUALCOMM_PROPRIETARY)
}

fn set_layout_flags(pushes: bool) -> vk::DescriptorSetLayoutCreateFlags {
    match pushes {
        true => vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR,
        false => vk::DescriptorSetLayoutCreateFlags::empty(),
    }
}

fn set_pool(device: &ash::Device) -> Result<vk::DescriptorPool, String> {
    let _time = hitch::time(Part::DriverObjects);
    let sizes = SET_SIZES.map(|(kind, count)| vk::DescriptorPoolSize::default().ty(kind).descriptor_count(count * POOL_SETS as u32));
    let info = vk::DescriptorPoolCreateInfo::default().max_sets(POOL_SETS as u32).pool_sizes(&sizes);
    unsafe { device.create_descriptor_pool(&info, None) }.map_err(vk_error("create a descriptor pool"))
}

#[derive(Default)]
struct SetPools {
    pools: Vec<vk::DescriptorPool>,
    used: usize,
    failed: bool,
}

impl SetPools {
    fn room(&mut self, more: usize, make: impl Fn() -> Result<vk::DescriptorPool, String>) -> bool {
        while self.pools.len() * POOL_SETS < self.used + more {
            if self.pools.len() >= MOST_POOLS {
                return false;
            }
            match make() {
                Ok(pool) => self.pools.push(pool),
                Err(error) => {
                    log::warn!("a batch ends early, {error}");
                    return false;
                }
            }
        }
        true
    }

    fn next(&mut self, make: impl Fn() -> Result<vk::DescriptorPool, String>) -> Result<vk::DescriptorPool, String> {
        if self.used == self.pools.len() * POOL_SETS {
            self.pools.push(make()?);
        }
        let pool = self.pools[self.used / POOL_SETS];
        self.used += 1;
        Ok(pool)
    }

    fn recycle(&mut self) -> &[vk::DescriptorPool] {
        let filled = self.used.div_ceil(POOL_SETS);
        (self.used, self.failed) = (0, false);
        &self.pools[..filled]
    }

    fn destroy(&self, device: &ash::Device) {
        for &pool in &self.pools {
            unsafe { device.destroy_descriptor_pool(pool, None) };
        }
    }
}

struct Frame {
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    ring: Buffer,
    sets: SetPools,
    pending: Option<u64>,
}

pub(crate) struct TileCopy {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) size: u32,
    pub(crate) input_line: (u32, u32),
    pub(crate) output_line: (u32, u32),
}

pub(crate) struct Transfer {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) input_width: u32,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    pub(crate) copy: (u32, u32),
    pub(crate) scale: (u32, u32),
    pub(crate) flip: bool,
    pub(crate) input_linear: bool,
    pub(crate) output_tiled: bool,
    pub(crate) input_format: ColorFormat,
    pub(crate) output_format: ColorFormat,
}

#[derive(Clone, Copy)]
struct Compute {
    shader: vk::ShaderModule,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

struct Local {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
}

struct Copied {
    image: Image,
    surface: usize,
    generation: u64,
    memory: Option<Arc<[[u8; 4]]>>,
    used: u64,
}

struct Texture {
    image: Image,
    _texels: Arc<[[u8; 4]]>,
    used: u64,
}

struct Replaced {
    image: Image,
    bytes: u64,
    used: u64,
    width: u32,
    height: u32,
    levels: u32,
    upscaled: bool,
}

impl Replaced {
    fn smallest(&self, (width, height): (u32, u32)) -> u32 {
        let times = (self.width / width.max(1)).min(self.height / height.max(1));
        times.max(1).ilog2().min(self.levels - 1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Filtering {
    magnify: bool,
    minify: bool,
    between: bool,
    s: Wrap,
    t: Wrap,
    levels: (u8, u8),
    bias: i16,
    anisotropic: bool,
}

impl Filtering {
    fn of(bound: &BoundTexture) -> Filtering {
        let lod = bound.lod;
        match bound.levels {
            1 => Filtering { minify: bound.linear, between: false, levels: (0, 0), bias: 0, ..Filtering::wrapping(bound) },
            _ => Filtering { minify: lod.linear, between: lod.between, levels: (lod.min, lod.max), bias: lod.bias, ..Filtering::wrapping(bound) },
        }
    }

    fn picture(bound: &BoundTexture, smallest: u32) -> Filtering {
        let lod = bound.lod;
        let finer = bound.replacement.as_ref().and_then(|material| material.upscaled_levels());
        if let Some(finer) = finer.filter(|_| bound.levels > 1) {
            let least = if lod.min == 0 { 0 } else { lod.min + finer };
            return Filtering { levels: (least, lod.max + finer), ..Filtering::of(bound) };
        }
        let linear = bound.linear || finer.is_some();
        Filtering {
            magnify: linear,
            minify: linear,
            between: smallest > 0 && linear,
            levels: (0, smallest as u8),
            bias: if smallest > 0 { -128 } else { 0 },
            ..Filtering::wrapping(bound)
        }
    }

    fn wrapping(bound: &BoundTexture) -> Filtering {
        Filtering { s: bound.wrap_s, t: bound.wrap_t, magnify: bound.linear, ..Filtering::OFF }
    }

    const OFF: Filtering =
        Filtering { magnify: false, minify: false, between: false, s: Wrap::ClampToEdge, t: Wrap::ClampToEdge, levels: (0, 0), bias: 0, anisotropic: false };
}

fn copy_apart(job: impl FnOnce() + Send + 'static) {
    static COPIER: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    match COPIER.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(1).thread_name(|_| "picture copy".into()).build().ok()) {
        Some(pool) => pool.spawn(job),
        None => rayon::spawn(job),
    }
}

const REPLACING_TIME: std::time::Duration = std::time::Duration::from_millis(2);
const REPLACING_BYTES: u64 = 64 << 20;
const UPLOAD_BYTES: u64 = 8 << 20;

fn replacement_fits(spent: std::time::Duration, uploaded: u64, bytes: u64) -> bool {
    spent < REPLACING_TIME && (uploaded == 0 || bytes <= REPLACING_BYTES.saturating_sub(uploaded))
}

fn upload_fits(spent: std::time::Duration, uploaded: u64, bytes: u64, deferred: bool) -> bool {
    spent < REPLACING_TIME && (bytes <= UPLOAD_BYTES.saturating_sub(uploaded) || (uploaded == 0 && deferred))
}

const UPSCALED_BYTES: u64 = 512 << 20;
const UPSCALING_MOST: usize = 16;

const RING_PICTURE: u64 = 4 << 20;

const LET_GO: usize = 8;

fn going(stale: usize, room: usize) -> usize {
    let now = stale.min(room.max(stale / 64));
    if now < stale {
        crate::tally(2, 1);
    }
    now
}

const REPLACED_IDLE: u64 = 60;

const WAITING_IDLE: u64 = 120;

const REPLACING_PAUSE: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    blend: Option<u32>,
    logic_op: Option<LogicOp>,
    mask: u32,
    depth: bool,
    vertex: VertexStage,
    fragment: [u32; FRAGMENT_CONSTANTS],
}

impl PipelineKey {
    fn elide_blend(&mut self, constant: [u8; 4], reads_target: impl FnOnce() -> bool) -> bool {
        if self.mask != 0xF
            || self.logic_op.is_some()
            || !self.blend.is_some_and(|config| blend_copies_source(blend_equation(config), constant))
            || reads_target()
        {
            return false;
        }
        self.blend = None;
        true
    }

    fn is_generic(&self) -> bool {
        self.fragment[FRAGMENT_CONSTANTS - 1] != 0
    }

    fn general(self) -> PipelineKey {
        let vertex = match self.vertex {
            VertexStage::Placed => VertexStage::Placed,
            _ => VertexStage::Interpreted,
        };
        PipelineKey { vertex, fragment: generic(&self.fragment), ..self }
    }

    fn for_driver(self, dynamic: Dynamic, logic_ops: bool) -> PipelineKey {
        let (mask, logic_op) = supported_logic(self.mask, self.logic_op, logic_ops);
        PipelineKey {
            blend: self.blend.filter(|_| !dynamic.blend),
            logic_op: logic_op.filter(|_| !dynamic.logic_op),
            mask: if dynamic.blend { 0xF } else { mask },
            ..self
        }
    }
}

fn supported_logic(mask: u32, logic_op: Option<LogicOp>, logic_ops: bool) -> (u32, Option<LogicOp>) {
    match logic_op {
        _ if logic_ops => (mask, logic_op),
        Some(LogicOp::Noop) => (0, None),
        _ => (mask, None),
    }
}

struct FragmentInputs {
    textures: u32,
    lit: bool,
    depth_flags: u32,
    writes_depth: bool,
}

fn key_of(r: &[u32], inputs: FragmentInputs, depth: bool, vertex: VertexStage) -> PipelineKey {
    let mut fragment = [0u32; FRAGMENT_CONSTANTS];
    for (i, base) in STAGE_REGISTERS.into_iter().enumerate() {
        fragment[i] = r[base] & 0x0FFF_0FFF;
        fragment[6 + i] = r[base + 1] & 0x0077_7FFF;
        fragment[12 + i] = r[base + 2] & 0x000F_000F;
        fragment[18 + i] = r[base + 4] & 0x0003_0003;
    }
    fragment[24] = r[REG_UPDATE_BUFFER] & 0xFF00;
    fragment[25] = (r[REG_TEXTURE_CONFIG] & !7 | inputs.textures) & 0x2707;
    fragment[26] = inputs.lit as u32;
    fragment[27] = r[REG_ALPHA_TEST] & 0x71;
    fragment[28] = inputs.depth_flags | ((inputs.writes_depth as u32) * WRITES_DEPTH);
    PipelineKey {
        blend: (r[REG_COLOR_OPERATION] & 0x100 != 0).then_some(r[REG_BLEND_FUNC] & 0xFFFF_0707),
        logic_op: LogicOp::read(r),
        mask: if r[REG_COLOR_BUFFER_WRITE] != 0 { (r[REG_DEPTH_COLOR_MASK] >> 8) & 0xF } else { 0 },
        depth,
        vertex,
        fragment,
    }
}

const FRAGMENT_CONSTANTS: usize = 30;

const GENERIC: [u32; FRAGMENT_CONSTANTS] = {
    let mut constants = [0; FRAGMENT_CONSTANTS];
    constants[FRAGMENT_CONSTANTS - 1] = 1;
    constants
};

fn generic(fragment: &[u32; FRAGMENT_CONSTANTS]) -> [u32; FRAGMENT_CONSTANTS] {
    let mut generic = GENERIC;
    generic[25] = fragment[25] & 0x400;
    generic[26] = fragment[26];
    generic[28] = fragment[28] & WRITES_DEPTH;
    generic
}

const WRITES_DEPTH: u32 = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Dynamic {
    pub(crate) blend: bool,
    pub(crate) logic_op: bool,
}

fn generic_keys(shades: bool) -> Vec<PipelineKey> {
    let vertices: &[VertexStage] = if shades { &[VertexStage::Interpreted, VertexStage::Placed] } else { &[VertexStage::Placed] };
    let mut keys = Vec::new();
    for &vertex in vertices {
        for depth in [true, false] {
            for lighting in [0, 1] {
                for procedural in [0, 0x400] {
                    for writes in [0, WRITES_DEPTH] {
                        let mut fragment = GENERIC;
                        fragment[25] = procedural;
                        fragment[26] = lighting;
                        fragment[28] = writes;
                        keys.push(PipelineKey { blend: None, logic_op: None, mask: 0xF, depth, vertex, fragment });
                    }
                }
            }
        }
    }
    keys
}

fn unique(keys: impl Iterator<Item = PipelineKey>) -> Vec<PipelineKey> {
    let mut seen = QuickSet::default();
    keys.filter(|key| seen.insert(*key)).collect()
}

fn fallback_keys(shades: bool, recorded: &[PipelineKey]) -> Vec<PipelineKey> {
    unique(generic_keys(shades).into_iter().chain(recorded.iter().map(|key| key.general())))
}

fn blend_equation(config: u32) -> vk::ColorBlendEquationEXT {
    let factor = |raw: u32| {
        if raw & 0xF == 15 {
            vk::BlendFactor::ONE
        } else {
            vk::BlendFactor::from_raw((raw & 0xF) as i32)
        }
    };
    let equation = |raw: u32| {
        if raw & 7 > 4 {
            vk::BlendOp::ADD
        } else {
            vk::BlendOp::from_raw((raw & 7) as i32)
        }
    };
    vk::ColorBlendEquationEXT::default()
        .color_blend_op(equation(config))
        .alpha_blend_op(equation(config >> 8))
        .src_color_blend_factor(factor(config >> 16))
        .dst_color_blend_factor(factor(config >> 20))
        .src_alpha_blend_factor(factor(config >> 24))
        .dst_alpha_blend_factor(factor(config >> 28))
}

fn blend_copies_source(equation: vk::ColorBlendEquationEXT, constant: [u8; 4]) -> bool {
    use vk::BlendFactor as Factor;
    let matches_factor = |factor, alpha, one| {
        let value = if one { 255 } else { 0 };
        let channels = if alpha { &constant[3..] } else { &constant[..3] };
        match factor {
            Factor::ZERO => !one,
            Factor::ONE => one,
            Factor::CONSTANT_COLOR => channels.iter().all(|&c| c == value),
            Factor::ONE_MINUS_CONSTANT_COLOR => channels.iter().all(|&c| c == 255 - value),
            Factor::CONSTANT_ALPHA => constant[3] == value,
            Factor::ONE_MINUS_CONSTANT_ALPHA => constant[3] == 255 - value,
            Factor::SRC_ALPHA_SATURATE => alpha && one,
            _ => false,
        }
    };
    equation.color_blend_op == vk::BlendOp::ADD
        && equation.alpha_blend_op == vk::BlendOp::ADD
        && matches_factor(equation.src_color_blend_factor, false, true)
        && matches_factor(equation.dst_color_blend_factor, false, false)
        && matches_factor(equation.src_alpha_blend_factor, true, true)
        && matches_factor(equation.dst_alpha_blend_factor, true, false)
}

fn fragment_module([plain, writing]: [vk::ShaderModule; 2], key: &PipelineKey) -> vk::ShaderModule {
    if key.fragment[28] & WRITES_DEPTH != 0 {
        writing
    } else {
        plain
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum VertexStage {
    Placed,
    Interpreted,
    Translated(vk::ShaderModule),
}

type ProgramKey = (u64, u32, [u32; SEMANTICS]);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Translation {
    Pending,
    Failed,
    Done(vk::ShaderModule),
}

enum Job {
    Translate(ProgramKey, Arc<Program>),
    Compile(PipelineKey, vk::ShaderModule),
    Help { helper: Helper, pushes: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Asked,
    General,
    Recorded,
    Scanned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Helper {
    Transfer,
    HalfStepTransfer,
    Depth,
    Upright,
    UprightImage,
}

const HELPERS: usize = 5;

impl Helper {
    fn make(self, device: &ash::Device, cache: vk::PipelineCache, pushes: bool) -> Result<Compute, String> {
        use vk::DescriptorType as Type;
        let images: &[Type] = &[Type::STORAGE_IMAGE; 2];
        let (spirv, bindings, push) = match self {
            Helper::Transfer => (TRANSFER_SPIRV, images, 12 * 4),
            Helper::HalfStepTransfer => (TRANSFER_HALF_STEP_SPIRV, images, 12 * 4),
            Helper::Depth => (DEPTH_SPIRV, &[Type::STORAGE_BUFFER, Type::STORAGE_BUFFER, Type::STORAGE_IMAGE][..], 7 * 4),
            Helper::Upright => (UPRIGHT_SPIRV, &[Type::STORAGE_IMAGE, Type::STORAGE_BUFFER][..], 2 * 4),
            Helper::UprightImage => (UPRIGHT_IMAGE_SPIRV, images, 2 * 4),
        };
        make_compute(device, cache, pushes, spirv, bindings, push)
    }
}

enum Made {
    Translated(ProgramKey, Result<(Vec<u32>, String), String>),
    Compiled(PipelineKey, Result<vk::Pipeline, String>),
    Helped(Helper, Result<Compute, String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PipelineWork {
    Graphics(PipelineKey),
    Compute(Helper),
}

impl Job {
    fn pipeline_work(&self) -> Option<PipelineWork> {
        match self {
            Self::Compile(key, _) => Some(PipelineWork::Graphics(*key)),
            Self::Help { helper, .. } => Some(PipelineWork::Compute(*helper)),
            Self::Translate(..) => None,
        }
    }
}

#[derive(Default)]
struct CompilerWorker {
    priority: crate::threads::CompilerPriority,
    work: Option<PipelineWork>,
    boosted: bool,
}

impl CompilerWorker {
    fn boost_for(&mut self, work: PipelineWork, boost: impl FnOnce(&crate::threads::CompilerPriority) -> bool) -> bool {
        if self.work != Some(work) {
            return false;
        }
        self.boosted = boost(&self.priority);
        self.boosted
    }

    fn take_up(&mut self, work: Option<PipelineWork>, playing: bool) {
        self.work = work;
        self.boosted = !playing && self.priority.boost();
    }

    fn end_boost(&mut self) -> bool {
        if std::mem::take(&mut self.boosted) {
            self.priority.background();
            return true;
        }
        false
    }
}

struct Queue {
    workers: [CompilerWorker; 3],
    translations: VecDeque<Job>,
    generic: VecDeque<Job>,
    compiles: Vec<Job>,
    warm: VecDeque<Job>,
    scanned: VecDeque<Job>,
    scanned_left: usize,
    warm_running: usize,
    warm_limit: usize,
    warm_left: usize,
    warm_started: Option<std::time::Instant>,
    keys: Option<Vec<PipelineKey>>,
    keys_saved: usize,
    stopped: bool,
    trials: Option<Arc<Mutex<ahead::Trials>>>,
    compiled: usize,
    saved: std::time::Instant,
    newest: std::time::Instant,
    save_now: bool,
}

impl Queue {
    fn next(&mut self) -> Option<(Job, Origin)> {
        let urgent = (self.translations.pop_front().map(|job| (job, Origin::Asked)))
            .or_else(|| self.generic.pop_front().map(|job| (job, Origin::General)))
            .or_else(|| self.compiles.pop().map(|job| (job, Origin::Asked)));
        if urgent.is_some() || self.warm_running >= self.warm_limit {
            return urgent;
        }
        let ahead = (self.warm.pop_front().map(|job| (job, Origin::Recorded)))
            .or_else(|| self.scanned.pop_front().map(|job| (job, Origin::Scanned)))?;
        self.warm_running += 1;
        Some(ahead)
    }
}

struct Compiler {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    made: mpsc::Receiver<Made>,
    outstanding: usize,
    asked: QuickSet<PipelineKey>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Compiler {
    fn start(
        device: ash::Device,
        cache: vk::PipelineCache,
        kept: Option<Arc<std::path::Path>>,
        layout: vk::PipelineLayout,
        fragments: [vk::ShaderModule; 2],
        dynamic: Dynamic,
        depth_format: vk::Format,
    ) -> Compiler {
        let waiting = Queue {
            workers: Default::default(),
            translations: VecDeque::new(),
            generic: VecDeque::new(),
            compiles: Vec::new(),
            warm: VecDeque::new(),
            scanned: VecDeque::new(),
            scanned_left: 0,
            warm_running: 0,
            warm_limit: 1,
            warm_left: 0,
            warm_started: None,
            keys: (kept.is_some() && warms_pipelines()).then(Vec::new),
            keys_saved: 0,
            stopped: false,
            trials: None,
            compiled: 0,
            saved: std::time::Instant::now(),
            newest: std::time::Instant::now(),
            save_now: false,
        };
        let queue = Arc::new((Mutex::new(waiting), Condvar::new()));
        let (sent, made) = mpsc::channel();
        let count = thread::available_parallelism().map_or(1, |cores| cores.get().saturating_sub(2).clamp(1, 3));
        queue.0.lock().unwrap_or_else(PoisonError::into_inner).warm_limit = count.saturating_sub(1).max(1);
        let threads = (0..count)
            .map_while(|worker| {
                let (jobs, sent, device, kept) = (queue.clone(), sent.clone(), device.clone(), kept.clone());
                thread::Builder::new()
                    .name("shader compiler".into())
                    .spawn(move || compile(&jobs, &sent, &device, cache, kept.as_deref(), layout, fragments, dynamic, depth_format, worker))
                    .ok()
            })
            .collect();
        Compiler { queue, made, outstanding: 0, asked: QuickSet::default(), threads }
    }

    fn send_generic(&mut self, job: Job) {
        if self.threads.is_empty() {
            return;
        }
        let (queue, ready) = &*self.queue;
        crate::WARM_LEFT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        queue.lock().unwrap_or_else(PoisonError::into_inner).generic.push_back(job);
        ready.notify_one();
        self.outstanding += 1;
    }

    fn keep(&mut self, keys: Vec<PipelineKey>) {
        let mut waiting = self.queue.0.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.keys.is_some() {
            waiting.keys_saved = keys.len();
            waiting.keys = Some(keys);
        }
    }

    fn warm(&mut self, jobs: Vec<Job>) {
        if self.threads.is_empty() || jobs.is_empty() {
            return;
        }
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        log::info!("{} pipelines of earlier runs are made in the background", jobs.len());
        let count = jobs.len();
        crate::WARM_QUEUED[1].store(count, std::sync::atomic::Ordering::Relaxed);
        crate::WARM_LEFT[1].store(count, std::sync::atomic::Ordering::Relaxed);
        waiting.warm_left = count;
        waiting.warm_started = Some(std::time::Instant::now());
        waiting.warm.extend(jobs);
        ready.notify_all();
        self.outstanding += count;
    }

    fn try_scanned(&mut self, trials: Arc<Mutex<ahead::Trials>>) {
        self.queue.0.lock().unwrap_or_else(PoisonError::into_inner).trials = Some(trials);
    }

    fn set_in_background(&self, in_background: bool) {
        let (queue, ready) = &*self.queue;
        let trials = {
            let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.save_now |= in_background;
            waiting.trials.clone()
        };
        if let Some(trials) = trials {
            trials.lock().unwrap_or_else(PoisonError::into_inner).set_in_background(in_background);
        }
        ready.notify_all();
    }

    fn warm_scanned(&mut self, jobs: Vec<Job>) {
        if self.threads.is_empty() || jobs.is_empty() {
            return;
        }
        log::info!("{} pipelines from the game's files are made in the background", jobs.len());
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.outstanding += jobs.len();
        waiting.scanned_left = jobs.len();
        crate::WARM_QUEUED[1].fetch_add(jobs.len(), std::sync::atomic::Ordering::Relaxed);
        crate::WARM_LEFT[1].fetch_add(jobs.len(), std::sync::atomic::Ordering::Relaxed);
        waiting.scanned.extend(jobs);
        ready.notify_all();
    }

    fn record(&self, key: PipelineKey) {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(keys) = waiting.keys.as_mut() {
            if keys.len() < MOST_KEYS && !matches!(key.vertex, VertexStage::Translated(_)) && !keys.contains(&key) {
                keys.push(key);
                waiting.newest = std::time::Instant::now();
                ready.notify_one();
            }
        }
    }

    fn send(&mut self, job: Job) -> Option<Job> {
        if self.threads.is_empty() {
            return Some(job);
        }
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        match job {
            Job::Translate(..) => waiting.translations.push_back(job),
            Job::Compile(..) | Job::Help { .. } => waiting.compiles.push(job),
        }
        ready.notify_one();
        self.outstanding += 1;
        None
    }

    fn wait_if_building(&self, work: PipelineWork) -> bool {
        if self.threads.is_empty() || !crate::perf::compiler_background() {
            return false;
        }
        let (queue, changed) = &*self.queue;
        let mut state = queue.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(index) = state.workers.iter_mut().position(|worker| worker.boost_for(work, crate::threads::CompilerPriority::boost)) else { return false };
        let _time = hitch::time(Part::CompilerWait);
        log::debug!("shader compiler promoted for a waiting draw");
        drop(changed
            .wait_timeout_while(state, std::time::Duration::from_millis(4), |state| state.workers[index].boosted)
            .unwrap_or_else(PoisonError::into_inner));
        true
    }

    fn finish(&mut self) -> Vec<Made> {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.stopped = true;
        waiting.translations.clear();
        waiting.generic.clear();
        waiting.compiles.clear();
        waiting.warm.clear();
        waiting.scanned.clear();
        waiting.scanned_left = 0;
        ready.notify_all();
        drop(waiting);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        for count in crate::WARM_LEFT[1..].iter().chain(&crate::WARM_QUEUED[1..]) {
            count.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        self.made.try_iter().filter(|made| !matches!(made, Made::Translated(..))).collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn compile(
    jobs: &(Mutex<Queue>, Condvar),
    sent: &mpsc::Sender<Made>,
    device: &ash::Device,
    cache: vk::PipelineCache,
    kept: Option<&std::path::Path>,
    layout: vk::PipelineLayout,
    fragments: [vk::ShaderModule; 2],
    dynamic: Dynamic,
    depth_format: vk::Format,
    worker: usize,
) {
    let (queue, ready) = jobs;
    let lock = || queue.lock().unwrap_or_else(PoisonError::into_inner);
    let priority = crate::threads::CompilerPriority::start();
    lock().workers[worker].priority = priority;
    loop {
        let mut waiting = lock();
        let (job, origin) = loop {
            if waiting.stopped {
                return;
            }
            if let Some(next) = waiting.next() {
                break next;
            }
            let asked_now = std::mem::take(&mut waiting.save_now);
            if waiting.compiled == 0 && waiting.keys.as_ref().map_or(0, Vec::len) == waiting.keys_saved {
                waiting = ready.wait(waiting).unwrap_or_else(PoisonError::into_inner);
            } else if let Some(left) = Some(save_due_in(waiting.newest.elapsed(), waiting.saved.elapsed())).filter(|left| !asked_now && !left.is_zero()) {
                waiting = ready.wait_timeout(waiting, left).unwrap_or_else(PoisonError::into_inner).0;
            } else {
                (waiting.compiled, waiting.saved) = (0, std::time::Instant::now());
                let keys = waiting.keys.clone();
                waiting.keys_saved = keys.as_ref().map_or(0, Vec::len);
                drop(waiting);
                if let Some(path) = kept {
                    save_pipeline_cache(device, cache, path);
                    if let Some(keys) = keys {
                        save_keys(&keys_path(path), &keys);
                    }
                }
                waiting = lock();
            }
        };
        waiting.workers[worker].take_up(job.pipeline_work(), crate::playing());
        let waiting_trials = waiting.trials.clone();
        drop(waiting);
        let compiles = !matches!(job, Job::Translate(..));
        let trial = match (&job, origin) {
            (Job::Compile(key, _), Origin::Scanned) => waiting_trials.map(|trials| (trials, *key)),
            _ => None,
        };
        if let Some((trials, key)) = &trial {
            trials.lock().unwrap_or_else(PoisonError::into_inner).begin(key);
        }
        let made = work(job, device, cache, layout, fragments, dynamic, depth_format);
        if let Some((trials, key)) = &trial {
            trials.lock().unwrap_or_else(PoisonError::into_inner).made(key);
        }
        let mut waiting = lock();
        waiting.compiled += compiles as usize;
        if compiles {
            waiting.newest = std::time::Instant::now();
        }
        crate::count_compile_work(crate::COMPILED_PIPELINES, compiles as u64);
        if origin == Origin::Scanned {
            waiting.warm_running -= 1;
            waiting.scanned_left = waiting.scanned_left.saturating_sub(1);
            crate::WARM_LEFT[1].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
        if origin == Origin::Recorded {
            waiting.warm_running -= 1;
            waiting.warm_left -= 1;
            crate::WARM_LEFT[1].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            if waiting.warm_left == 0 {
                if let Some(started) = waiting.warm_started.take() {
                    log::info!("the pipelines of earlier runs are made, in {:.1} s", started.elapsed().as_secs_f64());
                }
            }
        }
        let worker = &mut waiting.workers[worker];
        worker.work = None;
        let sent = sent.send(made);
        let wake_draw = worker.end_boost();
        drop(waiting);
        if wake_draw {
            ready.notify_all();
        }
        if sent.is_err() {
            return;
        }
        if origin == Origin::General && crate::WARM_LEFT[2].fetch_sub(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            log::info!("the fallback pipelines are made");
        }
    }
}

fn work(
    job: Job,
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    fragments: [vk::ShaderModule; 2],
    dynamic: Dynamic,
    depth_format: vk::Format,
) -> Made {
    let started = std::time::Instant::now();
    match job {
        Job::Translate(key, program) => {
            let source = std::panic::catch_unwind(|| glsl::translate(&program, key.1, &key.2))
                .unwrap_or_else(|_| Err("the translation panicked".to_owned()));
            if source.is_err() { qa_shader_failure("translation"); }
            let made = source.and_then(|source| {
                let compiled = glsl::compile(&source);
                if compiled.is_err() { qa_shader_failure("SPIR-V compilation"); }
                Ok((compiled?, source))
            });
            match &made {
                Ok(_) => log::debug!(
                    target: "zakuro_gpu::programs",
                    "translated program {:016X} from {} in {:.1} ms",
                    key.0,
                    key.1,
                    started.elapsed().as_secs_f64() * 1000.0
                ),
                Err(error) => log::debug!(
                    target: "zakuro_gpu::programs",
                    "program {:016X} from {} stays interpreted, {error}",
                    key.0,
                    key.1
                ),
            }
            Made::Translated(key, made)
        }
        Job::Compile(key, module) => {
            let modules = [module, fragment_module(fragments, &key)];
            let made = compile_pipeline(device, cache, layout, modules, &key, vk::PipelineCreateFlags::empty(), dynamic, depth_format);
            if made.is_err() { qa_shader_failure("Vulkan pipeline creation"); }
            log::debug!(
                target: "zakuro_gpu::pipelines",
                "compiled a pipeline while drawing went on, in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            Made::Compiled(key, made)
        }
        Job::Help { helper, pushes } => Made::Helped(helper, helper.make(device, cache, pushes)),
    }
}

fn qa_shader_failure(stage: &str) {
    if option_env!("ZAKURO_QA_TRACE").is_some() {
        static FAILURES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 32 {
            log::info!(target: "zakuro_gpu::qa", "qa shader failure: {stage}");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_pipeline(
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    [vertex, fragment]: [vk::ShaderModule; 2],
    key: &PipelineKey,
    flags: vk::PipelineCreateFlags,
    dynamic: Dynamic,
    depth_format: vk::Format,
) -> Result<vk::Pipeline, String> {
    if !flags.contains(vk::PipelineCreateFlags::FAIL_ON_PIPELINE_COMPILE_REQUIRED) {
        crate::PIPELINES_COMPILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let entries: Vec<vk::SpecializationMapEntry> = (0..FRAGMENT_CONSTANTS as u32)
        .map(|id| vk::SpecializationMapEntry::default().constant_id(id).offset(id * 4).size(4))
        .collect();
    let constants: Vec<u8> = key.fragment.iter().flat_map(|value| value.to_le_bytes()).collect();
    let specialization = vk::SpecializationInfo::default().map_entries(&entries).data(&constants);
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex)
            .name(c"main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment)
            .name(c"main")
            .specialization_info(&specialization),
    ];
    let bindings = [vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(VERTEX_SIZE as u32)
        .input_rate(vk::VertexInputRate::VERTEX)];
    let attributes: Vec<_> = (0..6)
        .map(|location| {
            vk::VertexInputAttributeDescription::default()
                .location(location)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(location * 16)
        })
        .collect();
    let vertex_input = match key.vertex {
        VertexStage::Placed => vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes),
        _ => vk::PipelineVertexInputStateCreateInfo::default(),
    };
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .depth_clamp_enable(key.vertex == VertexStage::Placed)
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::CLOCKWISE)
        .line_width(1.0);
    let multisample =
        vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default();
    let mut attachment = vk::PipelineColorBlendAttachmentState::default()
        .color_write_mask(vk::ColorComponentFlags::from_raw(key.mask));
    if let Some(config) = key.blend {
        let equation = blend_equation(config);
        attachment = attachment
            .blend_enable(true)
            .color_blend_op(equation.color_blend_op)
            .alpha_blend_op(equation.alpha_blend_op)
            .src_color_blend_factor(equation.src_color_blend_factor)
            .dst_color_blend_factor(equation.dst_color_blend_factor)
            .src_alpha_blend_factor(equation.src_alpha_blend_factor)
            .dst_alpha_blend_factor(equation.dst_alpha_blend_factor);
    }
    let attachments = [attachment];
    let mut blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
    if let Some(op) = key.logic_op {
        blend = blend.logic_op_enable(true).logic_op(logic_op(op));
    }
    let mut dynamic_states = vec![
        vk::DynamicState::VIEWPORT,
        vk::DynamicState::SCISSOR,
        vk::DynamicState::DEPTH_TEST_ENABLE,
        vk::DynamicState::DEPTH_WRITE_ENABLE,
        vk::DynamicState::DEPTH_COMPARE_OP,
        vk::DynamicState::STENCIL_TEST_ENABLE,
        vk::DynamicState::STENCIL_OP,
        vk::DynamicState::STENCIL_COMPARE_MASK,
        vk::DynamicState::STENCIL_WRITE_MASK,
        vk::DynamicState::STENCIL_REFERENCE,
        vk::DynamicState::BLEND_CONSTANTS,
        vk::DynamicState::CULL_MODE,
        vk::DynamicState::PRIMITIVE_TOPOLOGY,
    ];
    if dynamic.blend {
        dynamic_states.extend([
            vk::DynamicState::COLOR_BLEND_ENABLE_EXT,
            vk::DynamicState::COLOR_BLEND_EQUATION_EXT,
            vk::DynamicState::COLOR_WRITE_MASK_EXT,
        ]);
    }
    if dynamic.logic_op {
        dynamic_states.extend([vk::DynamicState::LOGIC_OP_ENABLE_EXT, vk::DynamicState::LOGIC_OP_EXT]);
    }
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let color_formats = [COLOR_FORMAT];
    let depth_format = if key.depth { depth_format } else { vk::Format::UNDEFINED };
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&color_formats)
        .depth_attachment_format(depth_format)
        .stencil_attachment_format(depth_format);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .flags(flags)
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .depth_stencil_state(&depth_stencil)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering);
    unsafe { device.create_graphics_pipelines(cache, &[info], None) }
        .map(|pipelines| pipelines[0])
        .map_err(|(_, error)| format!("could not create a pipeline, {error}"))
}

pub struct Hardware {
    _shared: Arc<SharedDevice>,
    point_staging: Option<Arc<Staging>>,
    direct: bool,
    device: ash::Device,
    push: ash::khr::push_descriptor::Device,
    pushes: bool,
    sets: SetPools,
    queue: vk::Queue,
    memory_types: vk::PhysicalDeviceMemoryProperties,
    uniform_alignment: u64,
    storage_alignment: u64,
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    in_flight: VecDeque<Frame>,
    free: Vec<Frame>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    vertex_shader: vk::ShaderModule,
    fragment_shader: vk::ShaderModule,
    depth_fragment_shader: vk::ShaderModule,
    shade_shader: vk::ShaderModule,
    shades: bool,
    translates: bool,
    scratch: Vec<u8>,
    translated: QuickMap<ProgramKey, Translation>,
    last_translation: Option<(ProgramKey, Translation)>,
    modules: HashMap<String, vk::ShaderModule>,
    waits: bool,
    generic: bool,
    compiler: Compiler,
    waited: [u64; 4],
    logic_ops: bool,
    dynamic: Dynamic,
    blend_state: Option<ash::ext::extended_dynamic_state3::Device>,
    logic_op_state: Option<ash::ext::extended_dynamic_state2::Device>,
    programs: QuickMap<u64, u64>,
    uniforms: Block,
    shading: Block,
    pipelines: QuickMap<PipelineKey, vk::Pipeline>,
    last_pipeline: Option<(PipelineKey, vk::Pipeline)>,
    recorded: QuickSet<PipelineKey>,
    helpers: [Option<Compute>; HELPERS],
    samples: Option<Local>,
    samplers: QuickMap<Filtering, vk::Sampler>,
    max_bias: f32,
    pub(super) anisotropy: f32,
    ring: Buffer,
    used: u64,
    heap: Buffer,
    heap_used: u64,
    arrays: QuickMap<u64, Seen>,
    set: Set,
    pushed: [Option<[u64; 3]>; BINDINGS],
    readback: Option<Buffer>,
    surfaces: Vec<Surface>,
    textures: QuickMap<usize, Texture>,
    copies: QuickMap<DrawnTexture, Copied>,
    replaced: HashMap<u64, Replaced>,
    replaced_bytes: u64,
    replaced_budget: u64,
    replaced_most: usize,
    pub(super) upscaled_bytes: u64,
    pub(super) upscaled_budget: u64,
    replacing: (std::time::Duration, u64),
    staged: Vec<(u64, Buffer)>,
    pooled_uploads: bool,
    upload_size_budget: bool,
    threaded_picture_copy: bool,
    kept_arrays: bool,
    picture_heap: std::cell::RefCell<Vec<HeapBlock>>,
    image_reserve: Option<ImageReserve>,
    image_low_memory: bool,
    spare: Vec<Buffer>,
    copying: HashMap<u64, Copying>,
    films: Option<Films>,
    deferred: std::collections::HashSet<u64>,
    outgrown: std::collections::HashSet<u64>,
    waiting: HashMap<u64, (Arc<Material>, u64)>,
    replacing_from: u64,
    max_image_size: u32,
    blank: Image,
    tables: Option<((u64, u64, u64, Read), u64)>,
    light_hashes: (u64, [(u64, u64); lighting::TABLES]),
    copied_tables: Vec<(TablesKey, u64)>,
    recording: bool,
    uploads: bool,
    rendering: Option<(usize, Option<usize>)>,
    pub(crate) pass: Pass,
    twins: bool,
    twin_draws: Vec<Recorded>,
    twin_copies: QuickMap<DrawnTexture, Copied>,
    twinned_inputs: Option<(u64, Staged, Staged, bool)>,
    batch: u64,
    name: String,
    scale2: u32,
    depth_format: vk::Format,
    blits: bool,
    depth_blits: bool,
    timing: Option<Timing>,
    batch_times: Option<BatchTimes>,
    barriers: u64,
    unfenced: bool,
    pub(super) tile_passes: bool,
    pub(super) lean_passes: bool,
    pub(super) half_step: bool,
    clears: Vec<(usize, vk::ClearValue)>,
    row_clears: Vec<(usize, vk::ClearAttachment, vk::Rect2D)>,
    steps: Vec<Step>,
    opening: (Option<vk::ClearValue>, Option<vk::ClearValue>),
    held: Vec<Recorded>,
    tile_work: TileWork,
    draws: u64,
    occlusion: Option<occlusion::Occlusion>,
    pipeline_cache: vk::PipelineCache,
    kept_pipelines: Option<Arc<std::path::Path>>,
    driver_stamp: String,
}

impl Hardware {
    #[cfg(test)]
    pub fn new() -> Result<Hardware, String> {
        Hardware::with_device(Arc::new(own_device()?), false, None)
    }

    pub fn with_device(shared: Arc<SharedDevice>, direct: bool, kept_pipelines: Option<std::path::PathBuf>) -> Result<Hardware, String> {
        let kept_pipelines: Option<Arc<std::path::Path>> = kept_pipelines.map(Into::into);
        let (instance, device, physical, family) = (shared.instance.clone(), shared.device.clone(), shared.physical, shared.family);
        let (logic_ops, statistics, dynamic) = (shared.logic_ops, shared.statistics, shared.dynamic);
        let most_samples = anisotropy().min(shared.anisotropy);
        let properties = unsafe { instance.get_physical_device_properties(physical) };
        let name = properties.device_name_as_c_str().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let push = ash::khr::push_descriptor::Device::new(&instance, &device);
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        unsafe { instance.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut driver)) };
        let chosen = crate::backend::renderer_options()
            .map_or_else(|| std::env::var("ZAKURO_DESCRIPTOR_SETS").ok().map(|v| v != "0"), |options| options.descriptor_sets);
        let mut pushes = !uses_sets(chosen, driver.driver_id);
        let driver_stamp = format!("{name} {} {}", driver.driver_id.as_raw(), properties.driver_version);
        let mut pools = Vec::with_capacity(IN_FLIGHT + 1);
        while !pushes && pools.len() <= IN_FLIGHT {
            match set_pool(&device) {
                Ok(pool) => pools.push(SetPools { pools: vec![pool], ..Default::default() }),
                Err(error) => {
                    log::warn!("descriptors are pushed after all, {error}");
                    pools.drain(..).for_each(|sets: SetPools| sets.destroy(&device));
                    pushes = true;
                }
            }
        }
        let mut pools = pools.into_iter();
        let made_by = [driver.driver_name_as_c_str(), driver.driver_info_as_c_str()].map(|text| text.unwrap_or_default().to_string_lossy());
        log::info!("descriptors: {}, driver {}", if pushes { "pushed" } else { "sets" }, made_by.join(" "));

        unsafe {
            let queue = shared.queue;
            let memory_types = instance.get_physical_device_memory_properties(physical);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                        .queue_family_index(family),
                    None,
                )
                .map_err(vk_error("create a command pool"))?;
            let buffers = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(IN_FLIGHT as u32 + 1),
                )
                .map_err(vk_error("allocate a command buffer"))?;
            let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(vk_error("create a fence"))?;
            let mut spares = Vec::with_capacity(IN_FLIGHT);
            for &commands in &buffers[1..] {
                let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(vk_error("create a fence"))?;
                spares.push((commands, fence));
            }

            let bindings: Vec<_> = (0..8)
                .map(|binding| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding)
                        .descriptor_type(match binding {
                            0..=2 => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                            3 => vk::DescriptorType::UNIFORM_BUFFER,
                            _ => vk::DescriptorType::STORAGE_BUFFER,
                        })
                        .descriptor_count(1)
                        .stage_flags(if binding < 5 { vk::ShaderStageFlags::FRAGMENT } else { vk::ShaderStageFlags::VERTEX })
                })
                .collect();
            let set_layout = device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().flags(set_layout_flags(pushes)).bindings(&bindings),
                    None,
                )
                .map_err(vk_error("create a descriptor set layout"))?;
            let set_layouts = [set_layout];
            let layout = device
                .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts), None)
                .map_err(vk_error("create a pipeline layout"))?;
            let module = |spirv: &[u8]| -> Result<vk::ShaderModule, String> {
                let words = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|e| e.to_string())?;
                device
                    .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                    .map_err(vk_error("create a shader module"))
            };
            let vertex_shader = module(VERTEX_SPIRV)?;
            let fragment_shader = module(FRAGMENT_SPIRV)?;
            let depth_fragment_shader = module(FRAGMENT_DEPTH_SPIRV)?;
            let shade_shader = module(SHADE_SPIRV)?;

            let unmade = || Buffer {
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                size: 0,
                mapped: std::ptr::null_mut(),
                incoherent: false,
            };
            let depth_format = depth_format(&instance, physical).ok_or("the GPU can't draw into a depth and stencil format")?;
            if depth_format == FLOAT_DEPTH_FORMAT {
                log::info!("depth buffers are drawn in 32-bit floats standing for the console's 24 bits");
            }
            let blits_into = |format| {
                let features = instance.get_physical_device_format_properties(physical, format).optimal_tiling_features;
                features.contains(vk::FormatFeatureFlags::BLIT_SRC | vk::FormatFeatureFlags::BLIT_DST)
            };
            let blits = blits_into(COLOR_FORMAT);
            let depth_blits = blits_into(depth_format) && crate::backend::renderer_options().map_or_else(|| std::env::var("ZAKURO_DEPTH_BLITS").map_or(true, |v| v != "0"), |options| options.depth_blits);
            if !depth_blits {
                log::info!("the GPU can't blit depth buffers, they are scaled on the CPU on their way to and from memory");
            }
            let timestamp_bits = instance.get_physical_device_queue_family_properties(physical)[family as usize].timestamp_valid_bits;
            let timestamps = timestamp_bits > 0;
            let saved = kept_pipelines.as_deref().and_then(read_pipeline_cache).unwrap_or_default();
            let pipeline_cache = device
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&saved), None)
                .or_else(|_| device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None))
                .map_err(vk_error("create a pipeline cache"))?;
            let compiler = Compiler::start(device.clone(), pipeline_cache, kept_pipelines.clone(), layout, [fragment_shader, depth_fragment_shader], dynamic, depth_format);
            let blend_state = dynamic.blend.then(|| ash::ext::extended_dynamic_state3::Device::new(&instance, &device));
            let logic_op_state = dynamic.logic_op.then(|| ash::ext::extended_dynamic_state2::Device::new(&instance, &device));
            let image_reserve = crate::perf::image_block_prefetch().then(|| ImageReserve::start(&device)).flatten();
            let mut hardware = Hardware {
                ring: unmade(),
                sets: pools.next().unwrap_or_default(),
                in_flight: VecDeque::with_capacity(IN_FLIGHT),
                free: spares.into_iter().map(|(commands, fence)| Frame { commands, fence, ring: unmade(), sets: pools.next().unwrap_or_default(), pending: None }).collect(),
                blank: Image { image: vk::Image::null(), memory: vk::DeviceMemory::null(), view: vk::ImageView::null(), pooled: None },
                _shared: shared,
                point_staging: None,
                direct,
                device,
                push,
                pushes,
                queue,
                memory_types,
                uniform_alignment: properties.limits.min_uniform_buffer_offset_alignment.max(16),
                storage_alignment: properties.limits.min_storage_buffer_offset_alignment.max(16),
                pool,
                commands: buffers[0],
                fence,
                set_layout,
                layout,
                vertex_shader,
                fragment_shader,
                depth_fragment_shader,
                shade_shader,
                shades: crate::backend::renderer_options().map_or_else(|| match (std::env::var_os("ZAKURO_CPU_SHADERS"), std::env::var_os("ZAKURO_GPU_SHADERS")) {
                    (Some(_), _) => false,
                    (None, Some(_)) => true,
                    (None, None) => properties.device_type != vk::PhysicalDeviceType::INTEGRATED_GPU,
                }, |options| options.gpu_shaders.unwrap_or(properties.device_type != vk::PhysicalDeviceType::INTEGRATED_GPU)),
                translates: crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_INTERPRET_SHADERS").is_none(), |options| options.translate_shaders),
                scratch: Vec::new(),
                translated: QuickMap::default(),
                last_translation: None,
                modules: HashMap::new(),
                waits: cfg!(test) || crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_WAIT_FOR_SHADERS").is_some(), |options| options.wait_for_shaders),
                generic: crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_GENERIC_SHADERS").is_some(), |options| options.generic_shaders),
                compiler,
                waited: [0; 4],
                logic_ops,
                dynamic,
                blend_state,
                logic_op_state,
                programs: QuickMap::default(),
                uniforms: Block::default(),
                shading: Block::default(),
                pipelines: QuickMap::default(),
                last_pipeline: None,
                recorded: QuickSet::default(),
                helpers: [None; HELPERS],
                samples: None,
                samplers: QuickMap::default(),
                max_bias: properties.limits.max_sampler_lod_bias,
                anisotropy: most_samples,
                used: 0,
                heap: unmade(),
                heap_used: 0,
                arrays: QuickMap::default(),
                set: Set::default(),
                pushed: [None; BINDINGS],
                readback: None,
                surfaces: Vec::new(),
                textures: QuickMap::default(),
                copies: QuickMap::default(),
                replaced: HashMap::new(),
                replaced_bytes: 0,
                upscaled_bytes: 0,
                upscaled_budget: UPSCALED_BYTES,
                replaced_budget: {
                    let heaps = &memory_types.memory_heaps[..memory_types.memory_heap_count as usize];
                    let local = heaps.iter().filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL)).map(|heap| heap.size);
                    let local = local.max().unwrap_or(1 << 30);
                    match properties.device_type {
                        vk::PhysicalDeviceType::INTEGRATED_GPU => (local / 4).min(2 << 30),
                        _ => (local / 2).min(4 << 30),
                    }
                },
                replaced_most: (properties.limits.max_memory_allocation_count / 2).min(4096) as usize,
                replacing: (std::time::Duration::ZERO, 0),
                staged: Vec::new(),
                pooled_uploads: crate::backend::renderer_options().map_or(true, |options| options.pooled_uploads),
                upload_size_budget: crate::backend::renderer_options().map_or(true, |options| options.upload_size_budget),
                threaded_picture_copy: crate::backend::renderer_options().map_or(true, |options| options.threaded_picture_copy),
                kept_arrays: crate::backend::renderer_options().map_or(true, |options| options.kept_arrays),
                picture_heap: std::cell::RefCell::new(Vec::new()),
                image_reserve,
                image_low_memory: false,
                spare: Vec::new(),
                copying: HashMap::new(),
                films: None,
                deferred: std::collections::HashSet::new(),
                outgrown: std::collections::HashSet::new(),
                waiting: HashMap::new(),
                replacing_from: 0,
                max_image_size: properties.limits.max_image_dimension2_d,
                tables: None,
                light_hashes: (u64::MAX, [(0, 0); lighting::TABLES]),
                copied_tables: Vec::new(),
                recording: false,
                uploads: false,
                rendering: None,
                pass: Pass::Real,
                twins: false,
                twin_draws: Vec::new(),
                twin_copies: QuickMap::default(),
                twinned_inputs: None,
                batch: 0,
                name,
                scale2: 2,
                depth_format,
                blits,
                depth_blits,
                timing: (std::env::var_os("ZAKURO_GPU_TIMES").is_some() && timestamps).then(|| Timing {
                        period: properties.limits.timestamp_period as f64,
                        pools: HashMap::new(),
                        current: Work::Other,
                        totals: [0.0; WORK_NAMES.len()],
                        batches: 0,
                        barriers: 0,
                        tile_work: TileWork::default(),
                        draws: 0,
                        statistics: statistics.then(HashMap::new),
                        counts: [0; 4],
                        waited: [(0.0, 0); 2],
                    }),
                batch_times: (GPU_TIMING.load(Ordering::Relaxed) && timestamps).then(|| BatchTimes {
                    period: properties.limits.timestamp_period as f64,
                    mask: u64::MAX >> (64 - timestamp_bits.min(64)),
                    pools: HashMap::new(),
                    last_end: None,
                }),
                barriers: 0,
                unfenced: true,
                tile_passes: crate::backend::renderer_options().map_or(true, |options| options.tile_passes),
                lean_passes: crate::perf::lean_passes(),
                half_step: crate::perf::half_step_resolution(),
                clears: Vec::new(),
                row_clears: Vec::new(),
                steps: Vec::new(),
                opening: (None, None),
                held: Vec::new(),
                tile_work: TileWork::default(),
                draws: 0,
                occlusion: occlusion::Occlusion::wanted(&instance, physical, depth_format),
                pipeline_cache,
                kept_pipelines,
                driver_stamp,
            };
            let ring_usage = vk::BufferUsageFlags::VERTEX_BUFFER
                | vk::BufferUsageFlags::INDEX_BUFFER
                | vk::BufferUsageFlags::UNIFORM_BUFFER
                | vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_SRC;
            hardware.ring = hardware.buffer(RING_SIZE, ring_usage, false)?;
            for i in 0..hardware.free.len() {
                hardware.free[i].ring = hardware.buffer(RING_SIZE, ring_usage, false)?;
            }
            hardware.heap = hardware.buffer(HEAP_SIZE, vk::BufferUsageFlags::STORAGE_BUFFER, false)?;
            hardware.begin()?;
            hardware.blank = hardware.image(
                1,
                1,
                COLOR_FORMAT,
                vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                vk::ImageAspectFlags::COLOR,
            )?;
            for total in &crate::DRAW_PIPELINES {
                total.store(0, std::sync::atomic::Ordering::Relaxed);
            }
            if !hardware.waits {
                hardware.start_pipelines();
            }
            if let Some(path) = hardware.kept_pipelines.clone().filter(|_| !hardware.waits) {
                if warms_programs() {
                    let programs = path.parent().and_then(std::path::Path::parent).zip(path.file_stem()).map(|(zakuro, title)| {
                        zakuro.join("programs").join(title).with_extension("bin")
                    });
                    crate::shader::jit::start_title(programs);
                }
            }
            Ok(hardware)
        }
    }

    fn start_pipelines(&mut self) {
        let (dynamic, logic_ops, shades) = (self.dynamic, self.logic_ops, self.shades);
        let kept = self.kept_pipelines.clone().filter(|_| warms_pipelines());
        let recorded = kept.as_ref().map(|path| read_keys(&keys_path(path))).unwrap_or_default();
        self.compiler.keep(recorded.clone());
        let usable = recorded.into_iter().filter(|key| shades || key.vertex == VertexStage::Placed);
        let usable = unique(usable.map(|key| key.for_driver(dynamic, logic_ops)));
        let fallbacks = fallback_keys(shades, &usable);
        log::info!("{} fallback pipelines are made at the start, dynamic blend {} logic op {}", fallbacks.len(), dynamic.blend, dynamic.logic_op);
        crate::WARM_QUEUED[2].store(fallbacks.len(), std::sync::atomic::Ordering::Relaxed);
        for key in fallbacks {
            let job = self.compile_job(key);
            self.compiler.send_generic(job);
        }
        self.recorded = usable.iter().copied().collect();
        self.compiler.warm(usable.iter().filter(|key| !key.is_generic()).map(|&key| self.compile_job(key)).collect());
        if let Some((path, scan)) = kept.zip(crate::ahead_dir()).filter(|_| exact_ahead()) {
            let trials = ahead::Trials::open(&path, format!("{} {}", crate::app_build(), self.driver_stamp));
            let scanned = ahead::keys_to_try(&scan, dynamic).into_iter().map(|key| key.for_driver(dynamic, logic_ops));
            let new = unique(scanned.filter(|key| !self.recorded.contains(key) && !trials.leaves_out(key)));
            self.compiler.try_scanned(Arc::new(Mutex::new(trials)));
            self.compiler.warm_scanned(new.into_iter().take(ahead::MOST_SCANNED).map(|key| self.compile_job(key)).collect());
        }
    }

    pub(crate) fn set_in_background(&self, in_background: bool) {
        self.compiler.set_in_background(in_background);
    }

    fn compile_job(&self, key: PipelineKey) -> Job {
        Job::Compile(key, self.vertex_module(key.vertex))
    }

    fn start_helpers(&mut self) {
        let upright = if self.direct { Helper::UprightImage } else { Helper::Upright };
        let missing = [self.transfer_helper(), Helper::Depth, upright].into_iter().filter(|&helper| self.helpers[helper as usize].is_none());
        for helper in missing.collect::<Vec<_>>() {
            crate::WARM_QUEUED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.compiler.send_generic(Job::Help { helper, pushes: self.pushes });
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn shades(&self) -> bool {
        self.shades
    }

    pub fn scale2(&self) -> u32 {
        self.scale2
    }

    pub fn set_scale(&mut self, scale: u32) -> u32 {
        if self.surfaces.is_empty() && self.blits {
            self.scale2 = scale2_for(scale, self.half_step, self.depth_blits, self.max_image_size);
        }
        if !self.waits {
            self.start_helpers();
        }
        self.scale2
    }

    fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, readback: bool) -> Result<Buffer, String> {
        unsafe {
            let buffer = hitch::measure(Part::Buffer, || self.device.create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                ))
                .map_err(vk_error("create a buffer"))?;
            let requirements = self.device.get_buffer_memory_requirements(buffer);
            let visible = vk::MemoryPropertyFlags::HOST_VISIBLE;
            let allocated = if readback {
                self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_CACHED)
                    .or_else(|_| self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_COHERENT))
            } else {
                self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_COHERENT)
            };
            let (memory, flags) = match allocated {
                Ok(allocated) => allocated,
                Err(error) => {
                    self.device.destroy_buffer(buffer, None);
                    return Err(error);
                }
            };
            let mapped = self.device.bind_buffer_memory(buffer, memory, 0).map_err(vk_error("bind buffer memory")).and_then(|()| {
                hitch::measure(Part::Mapping, || self.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())).map_err(vk_error("map memory"))
            });
            let mapped = match mapped {
                Ok(mapped) => mapped as *mut u8,
                Err(error) => {
                    self.device.destroy_buffer(buffer, None);
                    self.device.free_memory(memory, None);
                    return Err(error);
                }
            };
            let incoherent = !flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            Ok(Buffer { buffer, memory, size, mapped, incoherent })
        }
    }

    fn allocate(
        &self,
        requirements: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<(vk::DeviceMemory, vk::MemoryPropertyFlags), String> {
        self.allocate_for(requirements, flags, None)
    }

    fn allocate_for(
        &self,
        requirements: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
        dedicated: Option<vk::Image>,
    ) -> Result<(vk::DeviceMemory, vk::MemoryPropertyFlags), String> {
        let types = &self.memory_types.memory_types[..self.memory_types.memory_type_count as usize];
        let index = types
            .iter()
            .enumerate()
            .position(|(i, t)| requirements.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(flags))
            .ok_or("no memory type fits")?;
        let start = std::time::Instant::now();
        let mut info = vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index as u32);
        let mut image_info = vk::MemoryDedicatedAllocateInfo::default();
        if let Some(image) = dedicated {
            image_info.image = image;
            info = info.push_next(&mut image_info);
        }
        let memory = hitch::measure(Part::Allocate, || unsafe { self.device.allocate_memory(&info, None) })
        .map_err(vk_error("allocate memory"))?;
        crate::tally(5, 1);
        crate::tally(6, start.elapsed().as_micros() as u64);
        Ok((memory, types[index].property_flags))
    }

    fn image(&self, width: u32, height: u32, format: vk::Format, usage: vk::ImageUsageFlags, aspect: vk::ImageAspectFlags) -> Result<Image, String> {
        self.image_levels(width, height, 1, format, usage, aspect)
    }

    fn image_levels(
        &self,
        width: u32,
        height: u32,
        levels: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Image, String> {
        self.image_in(width, height, levels, format, usage, aspect, false)
    }

    fn image_memory(&self, requirements: vk::MemoryRequirements) -> Result<(vk::DeviceMemory, u64, bool), String> {
        let flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let types = &self.memory_types.memory_types[..self.memory_types.memory_type_count as usize];
        let index = types.iter().enumerate().position(|(i, t)| requirements.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(flags));
        let (Some(index), true) = (index, requirements.size <= POOL_BLOCK) else {
            return self.allocate(requirements, flags).map(|(memory, _)| (memory, 0, false));
        };
        let kind = index as u32;
        let mut heap = self.picture_heap.borrow_mut();
        let mut carved = None;
        for block in heap.iter_mut().filter(|block| block.kind == kind) {
            if let Some(at) = carve(&mut block.free, requirements.size, requirements.alignment) {
                carved = Some((block.memory, at, true));
                break;
            }
        }
        if let Some(carved) = carved {
            if let Some(reserve) = &self.image_reserve {
                let room = heap.iter().filter(|block| block.kind == kind).flat_map(|block| &block.free).any(|&(_, size)| size >= PREFETCH_HEADROOM);
                if !room {
                    reserve.request(kind);
                }
            }
            return Ok(carved);
        }
        let memory = if self.image_low_memory {
            None
        } else if let Some(reserve) = &self.image_reserve {
            let memory = reserve.take(kind).map_err(vk_error("prefetch an image block"))?;
            if memory.is_none() {
                reserve.request(kind);
            }
            memory
        } else {
            match hitch::measure(Part::BlockAllocate, || allocate_block(&self.device, kind)) {
                Ok(memory) => Some(memory),
                Err(vk::Result::ERROR_DEVICE_LOST) => return Err(vk_error("allocate an image block")(vk::Result::ERROR_DEVICE_LOST)),
                Err(_) => None,
            }
        };
        let Some(memory) = memory else {
            return self.allocate(requirements, flags).map(|(memory, _)| (memory, 0, false));
        };
        let mut block = HeapBlock { memory, kind, size: POOL_BLOCK, free: vec![(0, POOL_BLOCK)] };
        let at = carve(&mut block.free, requirements.size, requirements.alignment).expect("an image fits at the start of its block");
        if POOL_BLOCK - requirements.size < PREFETCH_HEADROOM {
            if let Some(reserve) = &self.image_reserve {
                reserve.request(kind);
            }
        }
        heap.push(block);
        Ok((memory, at, true))
    }

    pub(crate) fn release_image_reserve(&mut self) {
        let Some(reserve) = &self.image_reserve else { return };
        reserve.close();
        self.image_low_memory = true;
        self.picture_heap.get_mut().retain(|block| {
            if block.free != [(0, block.size)] {
                return true;
            }
            unsafe { self.device.free_memory(block.memory, None) };
            crate::tally(9, 1);
            false
        });
    }

    fn pool_free(&self, memory: vk::DeviceMemory, at: u64, size: u64) {
        let mut heap = self.picture_heap.borrow_mut();
        let Some(index) = heap.iter().position(|block| block.memory == memory) else { return };
        uncarve(&mut heap[index].free, at, size);
        let empty = heap[index].free == [(0, heap[index].size)];
        if empty && (self.image_reserve.is_some() || self.image_low_memory || surplus(&heap, index)) {
            unsafe { self.device.free_memory(memory, None) };
            crate::tally(9, 1);
            heap.remove(index);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn image_in(
        &self,
        width: u32,
        height: u32,
        levels: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
        pooled: bool,
    ) -> Result<Image, String> {
        debug_assert!(self.rendering.is_none() || self.lean(), "an image made inside a pass");
        unsafe {
            let image = hitch::measure(Part::Image, || self.device.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D { width, height, depth: 1 })
                        .mip_levels(levels)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                ))
                .map_err(vk_error("create an image"))?;
            let mut dedicated = vk::MemoryDedicatedRequirements::default();
            let requirements = hitch::measure(Part::Image, || {
                let info = vk::ImageMemoryRequirementsInfo2::default().image(image);
                let mut requirements = vk::MemoryRequirements2::default().push_next(&mut dedicated);
                self.device.get_image_memory_requirements2(&info, &mut requirements);
                requirements.memory_requirements
            });
            let wants_own = dedicated.requires_dedicated_allocation != 0 || dedicated.prefers_dedicated_allocation != 0;
            let dedicated = (wants_own && self.image_reserve.is_some()).then_some(image);
            let made = if pooled && dedicated.is_none() {
                self.image_memory(requirements)
            } else {
                self.allocate_for(requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL, dedicated).map(|(memory, _)| (memory, 0, false))
            };
            let (memory, at, carved) = match made {
                Ok(made) => made,
                Err(error) => {
                    self.device.destroy_image(image, None);
                    return Err(error);
                }
            };
            let pooled = carved.then_some((at, requirements.size));
            let range = vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(levels).layer_count(1);
            let view = hitch::measure(Part::Image, || self.device.bind_image_memory(image, memory, at).map_err(vk_error("bind image memory")).and_then(|()| {
                if !takes_view(usage) {
                    return Ok(vk::ImageView::null());
                }
                self.device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format)
                            .subresource_range(range),
                        None,
                    )
                    .map_err(vk_error("create an image view"))
            }));
            let view = match view {
                Ok(view) => view,
                Err(error) => {
                    self.device.destroy_image(image, None);
                    match pooled {
                        Some((at, size)) => self.pool_free(memory, at, size),
                        None => self.device.free_memory(memory, None),
                    }
                    return Err(error);
                }
            };
            let barrier = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::NONE)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .image(image)
                .subresource_range(range)];
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().image_memory_barriers(&barrier));
            Ok(Image { image, memory, view, pooled })
        }
    }

    fn destroy_image(&self, image: &Image) {
        let _time = hitch::time(Part::Release);
        crate::tally(1, 1);
        unsafe {
            self.device.destroy_image_view(image.view, None);
            self.device.destroy_image(image.image, None);
            match image.pooled {
                Some((at, size)) => self.pool_free(image.memory, at, size),
                None => self.device.free_memory(image.memory, None),
            }
        }
    }

    fn begin(&mut self) -> Result<(), String> {
        if !self.recording {
            unsafe {
                self.device
                    .begin_command_buffer(
                        self.commands,
                        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(vk_error("begin a command buffer"))?;
            }
            self.recording = true;
            self.set = Set::default();
            self.pushed = [None; BINDINGS];
            self.start_batch_time();
            self.start_timing()?;
            self.unfenced = true;
            if !self.lean() {
                self.barrier();
            }
        }
        Ok(())
    }

    fn lean(&self) -> bool {
        self.lean_passes && self.tile_passes
    }

    fn start_batch_time(&mut self) {
        let Some(times) = &mut self.batch_times else { return };
        let pool = match times.pools.get(&self.commands) {
            Some(&pool) => pool,
            None => {
                let info = vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(2);
                let Ok(pool) = (unsafe { self.device.create_query_pool(&info, None) }) else { return };
                times.pools.insert(self.commands, pool);
                pool
            }
        };
        unsafe {
            self.device.cmd_reset_query_pool(self.commands, pool, 0, 2);
            self.device.cmd_write_timestamp2(self.commands, vk::PipelineStageFlags2::ALL_COMMANDS, pool, 0);
        }
    }

    fn add_batch_time(&mut self, commands: vk::CommandBuffer) {
        let Some(times) = &mut self.batch_times else { return };
        let Some(&pool) = times.pools.get(&commands) else { return };
        let mut stamps = [0u64; 2];
        let read = unsafe {
            self.device
                .get_query_pool_results(pool, 0, &mut stamps, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT)
        };
        if read.is_err() {
            return;
        }
        let ticks = busy_ticks(stamps[0], stamps[1], times.last_end, times.mask);
        times.last_end = Some(stamps[1]);
        GPU_BUSY.0.fetch_add(1, Ordering::Relaxed);
        GPU_BUSY.1.fetch_add((ticks as f64 * times.period) as u64, Ordering::Relaxed);
    }

    fn start_timing(&mut self) -> Result<(), String> {
        let commands = self.commands;
        let Some(timing) = &mut self.timing else { return Ok(()) };
        let pool = match timing.pools.get_mut(&commands) {
            Some((pool, marks)) => {
                marks.clear();
                *pool
            }
            None => {
                let info = vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(TIMESTAMPS);
                let pool = unsafe { self.device.create_query_pool(&info, None) }.map_err(vk_error("create a query pool"))?;
                timing.pools.insert(commands, (pool, Vec::new()));
                pool
            }
        };
        timing.current = Work::Other;
        unsafe {
            self.device.cmd_reset_query_pool(commands, pool, 0, TIMESTAMPS);
            self.device.cmd_write_timestamp2(commands, vk::PipelineStageFlags2::ALL_COMMANDS, pool, 0);
        }
        if let Some(statistics) = &mut timing.statistics {
            let pool = match statistics.get(&commands) {
                Some(&pool) => pool,
                None => {
                    let info = vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::PIPELINE_STATISTICS)
                        .query_count(1)
                        .pipeline_statistics(STATISTICS);
                    let pool = unsafe { self.device.create_query_pool(&info, None) }.map_err(vk_error("create a query pool"))?;
                    statistics.insert(commands, pool);
                    pool
                }
            };
            unsafe {
                self.device.cmd_reset_query_pool(commands, pool, 0, 1);
                self.device.cmd_begin_query(commands, pool, 0, vk::QueryControlFlags::empty());
            }
        }
        Ok(())
    }

    fn mark(&mut self, work: Work, ended: bool) {
        let commands = self.commands;
        let Some(timing) = &mut self.timing else { return };
        if !self.recording || (timing.current == work && !ended) {
            return;
        }
        if let Some((pool, marks)) = timing.pools.get_mut(&commands) {
            if (marks.len() as u32) + 1 < TIMESTAMPS {
                unsafe { self.device.cmd_write_timestamp2(commands, vk::PipelineStageFlags2::ALL_COMMANDS, *pool, marks.len() as u32 + 1) };
                marks.push(timing.current);
            }
        }
        timing.current = work;
    }

    fn add_times(&mut self, commands: vk::CommandBuffer) -> Result<(), String> {
        let barriers = std::mem::take(&mut self.barriers);
        let draws = std::mem::take(&mut self.draws);
        let Some(timing) = &mut self.timing else { return Ok(()) };
        let tile_work = std::mem::take(&mut self.tile_work);
        let Some((pool, marks)) = timing.pools.get_mut(&commands) else { return Ok(()) };
        if !marks.is_empty() {
            let mut stamps = vec![0u64; marks.len() + 1];
            unsafe {
                self.device
                    .get_query_pool_results(*pool, 0, &mut stamps, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT)
                    .map_err(vk_error("read timestamps"))?;
            }
            for (i, &work) in marks.iter().enumerate() {
                timing.totals[work as usize] += stamps[i + 1].wrapping_sub(stamps[i]) as f64 * timing.period / 1e6;
            }
            marks.clear();
        }
        if let Some(&pool) = timing.statistics.as_ref().and_then(|statistics| statistics.get(&commands)) {
            let mut values = [[0u64; 4]];
            unsafe {
                self.device
                    .get_query_pool_results(pool, 0, &mut values, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT)
                    .map_err(vk_error("read pipeline statistics"))?;
            }
            for (count, value) in timing.counts.iter_mut().zip(values[0]) {
                *count += value;
            }
        }
        timing.barriers += barriers;
        timing.tile_work.passes += tile_work.passes;
        timing.tile_work.full_loads += tile_work.full_loads;
        timing.tile_work.full_stores += tile_work.full_stores;
        timing.draws += draws;
        timing.batches += 1;
        if timing.batches == TIMED_BATCHES {
            let total: f64 = timing.totals.iter().sum();
            let parts: Vec<String> = WORK_NAMES
                .iter()
                .zip(timing.totals)
                .filter(|&(_, ms)| ms > 0.0)
                .map(|(name, ms)| format!("{name} {ms:.1}"))
                .collect();
            let shaded = match timing.statistics {
                Some(_) => {
                    let millions = timing.counts.map(|count| count as f64 / 1e6);
                    format!(
                        ", shaded {:.2}M vertices, {:.2}M primitives, {:.2}M fragments, {:.2}M compute",
                        millions[0], millions[1], millions[2], millions[3]
                    )
                }
                None => String::new(),
            };
            let [(room, rooms), (done, dones)] = timing.waited;
            log::info!(
                target: "zakuro_gpu::times",
                "GPU over {TIMED_BATCHES} batches: {total:.1} ms, {}, {} barriers, {} render passes, {} full loads, {} full stores, {} draws{shaded}, \
                 the host waited {room:.1} ms for room {rooms} times and {done:.1} ms for work done {dones} times",
                parts.join(", "),
                timing.barriers,
                timing.tile_work.passes,
                timing.tile_work.full_loads,
                timing.tile_work.full_stores,
                timing.draws
            );
            timing.waited = [(0.0, 0); 2];
            timing.totals = [0.0; WORK_NAMES.len()];
            timing.batches = 0;
            timing.barriers = 0;
            timing.tile_work = TileWork::default();
            timing.draws = 0;
            timing.counts = [0; 4];
        }
        Ok(())
    }

    fn barrier(&mut self) {
        self.barrier_before(match self.lean() {
            true => PASS_STAGES | vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::ALL_TRANSFER,
            false => vk::PipelineStageFlags2::ALL_COMMANDS,
        });
    }

    fn pass_barrier(&mut self) {
        self.barrier_before(match self.tile_passes {
            true => PASS_STAGES,
            false => vk::PipelineStageFlags2::ALL_COMMANDS,
        });
    }

    fn barrier_before(&mut self, stages: vk::PipelineStageFlags2) {
        if !std::mem::take(&mut self.unfenced) {
            return;
        }
        let barrier = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(stages)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        self.barriers += 1;
        let work = self.timing.as_ref().map(|timing| timing.current);
        self.mark(Work::Barrier, false);
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&barrier)) };
        if let Some(work) = work {
            self.mark(work, false);
        }
    }

    fn end_rendering(&mut self) {
        self.end_passes();
        self.clear_waiting(|_| true);
    }

    fn end_rendering_to_use(&mut self, used: &[usize]) {
        self.end_passes();
        let lean = self.lean();
        self.clear_waiting(|index| !lean || used.contains(&index));
    }

    fn forget_clears(&mut self, index: usize) {
        self.clears.retain(|&(waiting, _)| waiting != index);
        self.row_clears.retain(|&(waiting, ..)| waiting != index);
    }

    fn clear_waiting(&mut self, wanted: impl Fn(usize) -> bool) {
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.clears).into_iter().partition(|&(index, _)| wanted(index));
        self.clears = later;
        if !now.is_empty() {
            self.clear_images(now);
        }
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.row_clears).into_iter().partition(|&(index, ..)| wanted(index));
        self.row_clears = later;
        for (index, clear, rect) in now {
            self.barrier();
            self.clear_rows_of(index, self.surface_view(index, false), clear, rect);
            self.uploads = true;
        }
    }

    fn clear_images(&mut self, clears: Vec<(usize, vk::ClearValue)>) {
        self.barrier();
        self.unfenced = true;
        self.uploads = true;
        for (index, value) in clears {
            let surface = &self.surfaces[index];
            let range = |aspect| [vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(1).layer_count(1)];
            unsafe {
                match surface.kind {
                    Kind::Color(_) => self.device.cmd_clear_color_image(
                        self.commands,
                        surface.image.image,
                        vk::ImageLayout::GENERAL,
                        &value.color,
                        &range(vk::ImageAspectFlags::COLOR),
                    ),
                    Kind::Depth(_) => self.device.cmd_clear_depth_stencil_image(
                        self.commands,
                        surface.image.image,
                        vk::ImageLayout::GENERAL,
                        &value.depth_stencil,
                        &range(vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL),
                    ),
                }
            }
        }
    }

    fn record_or_hold(&mut self, recorded: Recorded) {
        let into = (recorded.color, recorded.depth);
        if self.tile_passes && self.rendering.is_some_and(|open| open != into && apart(open, into)) {
            let held = self.held.iter().all(|held| (held.color, held.depth) == into || apart((held.color, held.depth), into));
            if held && self.held.len() < HELD_MOST {
                self.held.push(recorded);
                return;
            }
        }
        if self.rendering != Some(into) {
            self.end_passes();
            self.begin_rendering(recorded.color, recorded.depth);
        }
        self.record_in_pass(&recorded);
    }

    fn record_in_pass(&mut self, recorded: &Recorded) {
        match self.lean() {
            true => self.steps.push(Step::Draw(*recorded)),
            false => self.record(recorded),
        }
    }

    fn drawing_into(&self, index: usize) -> bool {
        self.rendering.is_some_and(|(color, depth)| color == index || depth == Some(index))
    }

    fn end_passes_before_clear(&mut self, index: usize) {
        let held = self.held.iter().any(|held| held.color == index || held.depth == Some(index));
        if !self.lean() || held || !self.twin_draws.is_empty() {
            self.end_passes();
        }
    }

    fn end_passes(&mut self) {
        self.end_pass();
        while let Some(first) = self.held.first() {
            let into = (first.color, first.depth);
            let (now, later) = std::mem::take(&mut self.held).into_iter().partition(|held| (held.color, held.depth) == into);
            self.held = later;
            self.begin_rendering(into.0, into.1);
            let now: Vec<Recorded> = now;
            for recorded in &now {
                self.record_in_pass(recorded);
            }
            self.end_pass();
        }
        if !self.twin_draws.is_empty() {
            self.draw_twins();
        }
    }

    fn end_pass(&mut self) {
        let Some((color, depth)) = self.rendering.take() else { return };
        let work = self.timing.as_ref().map(|timing| timing.current);
        if self.lean() {
            self.mark(Work::Draw, false);
            self.record_steps(color, depth);
        }
        unsafe { self.device.cmd_end_rendering(self.commands) };
        if let Some(work) = work {
            self.mark(work, false);
        }
    }

    fn record_steps(&mut self, color: usize, depth: Option<usize>) {
        let mut steps = std::mem::take(&mut self.steps);
        let clears = std::mem::take(&mut self.opening);
        let whole = self.whole_area(color);
        let area = match clears {
            (None, None) => area_around(steps.iter().map(Step::area), whole.extent),
            _ => whole,
        };
        let stores = (clears.0.is_some() || steps.iter().any(Step::writes_color), clears.1.is_some() || steps.iter().any(Step::writes_depth));
        let views = (self.surfaces[color].image.view, depth.map(|d| self.surfaces[d].image.view));
        self.pass_barrier();
        self.begin_rendering_into(views, clears, whole, area, stores);
        for step in &steps {
            match step {
                Step::Draw(recorded) => self.record(recorded),
                Step::Clear(clear, rect) => {
                    let rect = [vk::ClearRect::default().rect(*rect).layer_count(1)];
                    unsafe { self.device.cmd_clear_attachments(self.commands, &[*clear], &rect) };
                }
            }
        }
        steps.clear();
        self.steps = steps;
    }

    fn whole_area(&self, index: usize) -> vk::Rect2D {
        let surface = &self.surfaces[index];
        let extent = vk::Extent2D { width: scaled(surface.width, self.scale2), height: scaled(surface.height, self.scale2) };
        vk::Rect2D { offset: vk::Offset2D::default(), extent }
    }

    fn draw_twins(&mut self) {
        if self.lean() {
            self.pass_barrier();
        }
        let draws = std::mem::take(&mut self.twin_draws);
        let mut into = None;
        for recorded in &draws {
            let buffers = (recorded.color, recorded.depth);
            if into != Some(buffers) {
                if into.take().is_some() {
                    unsafe { self.device.cmd_end_rendering(self.commands) };
                    self.unfenced = true;
                    self.barrier();
                }
                let twin = |index: usize| self.surfaces[index].twin.as_ref().map(|twin| twin.view);
                let Some(color) = twin(recorded.color) else { continue };
                let depth = match recorded.depth {
                    Some(index) => match twin(index) {
                        Some(view) => Some(view),
                        None => continue,
                    },
                    None => None,
                };
                let whole = self.whole_area(recorded.color);
                self.begin_rendering_into((color, depth), (None, None), whole, whole, (true, true));
                into = Some(buffers);
            }
            self.record(recorded);
        }
        if into.is_some() {
            unsafe { self.device.cmd_end_rendering(self.commands) };
        }
        self.unfenced = true;
        self.twin_draws = draws;
        self.twin_draws.clear();
    }

    fn stage(&mut self, size: u64, align: u64) -> Result<u64, String> {
        let offset = self.used.next_multiple_of(align);
        if offset + size > self.ring.size {
            return Err(format!("a draw needs {size} more bytes than a batch has"));
        }
        self.used = offset + size;
        Ok(offset)
    }

    fn stage_block(&mut self, block: &mut Block, size: u64, align: u64) -> Result<u64, String> {
        debug_assert_eq!(block.words.len() as u64 * 4, size);
        if let Some(at) = block.staged() {
            return Ok(at);
        }
        let offset = self.stage(size, align)?;
        for (out, word) in self.ring(offset, size).as_chunks_mut::<4>().0.iter_mut().zip(&block.words) {
            *out = word.to_le_bytes();
        }
        block.staged_at(offset);
        Ok(offset)
    }

    fn ring(&mut self, offset: u64, size: u64) -> &mut [u8] {
        // SAFETY: stage kept the range inside the ring, and the GPU does not read it while this batch records
        unsafe { std::slice::from_raw_parts_mut(self.ring.mapped.add(offset as usize), size as usize) }
    }

    fn surface<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        size: (u32, u32),
        kind: Kind,
        tiled: bool,
    ) -> Result<usize, String> {
        self.surface_rows(memory, addr, size, kind, tiled, None)
    }

    fn clear_rows(&mut self, index: usize, rows: (u32, u32), pixel: &[u8]) -> Result<(), String> {
        self.begin()?;
        self.mark(Work::Clear, false);
        let (clear, rect) = self.row_clear(index, rows, pixel);
        if self.lean() && !self.surfaces[index].twinned {
            self.end_passes_before_clear(index);
            match self.drawing_into(index) {
                true => self.steps.push(Step::Clear(clear, rect)),
                false => {
                    let ends = |rect: vk::Rect2D| (rect.offset.y as u32, rect.offset.y as u32 + rect.extent.height);
                    self.row_clears.retain(|&(waiting, _, old)| waiting != index || !within(ends(rect), ends(old)));
                    self.row_clears.push((index, clear, rect));
                }
            }
            return Ok(());
        }
        self.end_rendering();
        self.barrier();
        self.clear_rows_of(index, self.surface_view(index, false), clear, rect);
        if self.surfaces[index].twinned {
            self.clear_rows_of(index, self.surface_view(index, true), clear, rect);
        }
        self.uploads = true;
        Ok(())
    }

    fn row_clear(&self, index: usize, rows: (u32, u32), pixel: &[u8]) -> (vk::ClearAttachment, vk::Rect2D) {
        let surface = &self.surfaces[index];
        let (width, height) = (surface.width, surface.height);
        let scale2 = self.scale2;
        let clear = match surface.kind {
            Kind::Color(format) => {
                let rgba = format.decode(pixel).map(|c| c as f32 / 255.0);
                vk::ClearAttachment::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .color_attachment(0)
                    .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: rgba } })
            }
            Kind::Depth(sample) => {
                let (depth, stencil) = match sample {
                    2 => (((u16::from_le_bytes([pixel[0], pixel[1]]) as u64 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32, 0),
                    3 => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), 0),
                    _ => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), pixel[3] as u32),
                };
                let value = vk::ClearDepthStencilValue { depth: float_depth(depth), stencil };
                vk::ClearAttachment::default()
                    .aspect_mask(vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL)
                    .clear_value(vk::ClearValue { depth_stencil: value })
            }
        };
        let rect = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: scaled(height - rows.1, scale2) as i32 },
            extent: vk::Extent2D { width: scaled(width, scale2), height: scaled(height - rows.0, scale2) - scaled(height - rows.1, scale2) },
        };
        (clear, rect)
    }

    fn clear_rows_of(&mut self, index: usize, view: vk::ImageView, clear: vk::ClearAttachment, rect: vk::Rect2D) {
        let lean = self.lean();
        let (area, load) = match lean {
            true => (rect, vk::AttachmentLoadOp::CLEAR),
            false => (self.whole_area(index), vk::AttachmentLoadOp::LOAD),
        };
        self.tile_work.passes += 1;
        self.tile_work.full_loads += !lean as u64;
        self.tile_work.full_stores += !lean as u64;
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::GENERAL)
            .load_op(load)
            .clear_value(clear.clear_value)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let info = vk::RenderingInfo::default().render_area(area).layer_count(1);
        let info = match self.surfaces[index].kind {
            Kind::Color(_) => info.color_attachments(&attachment),
            Kind::Depth(_) => info.depth_attachment(&attachment[0]).stencil_attachment(&attachment[0]),
        };
        unsafe {
            self.unfenced = true;
            self.device.cmd_begin_rendering(self.commands, &info);
            if !lean {
                self.device.cmd_clear_attachments(self.commands, &[clear], &[vk::ClearRect::default().rect(rect).layer_count(1)]);
            }
            self.device.cmd_end_rendering(self.commands);
        }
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
        let index = match self
            .surfaces
            .iter()
            .position(|s| s.addr == addr && s.width == width && s.height == height && s.kind == kind && s.tiled == tiled)
        {
            Some(index) => index,
            None => {
                self.end_passes();
                let (format, usage, aspect) = surface_image(kind, self.depth_format);
                let image = self.image_in(scaled(width, self.scale2), scaled(height, self.scale2), 1, format, usage | self.occlusion_usage(kind), aspect, self.image_reserve.is_some())?;
                let native = match self.scale2 {
                    2 => None,
                    _ if matches!(kind, Kind::Depth(_)) && !self.depth_blits => None,
                    _ => {
                        let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
                        Some(self.image(width, height, format, usage, aspect)?)
                    }
                };
                self.uploads = true;
                self.surfaces.push(Surface {
                    image,
                    addr,
                    width,
                    height,
                    kind,
                    tiled,
                    shadow: Vec::new(),
                    pixel: None,
                    watch: None,
                    checked: false,
                    checked_rows: (0, 0),
                    dirty: None,
                    guarded: None,
                    write_guarded: None,
                    cleared: None,
                    stale: None,
                    capture: None,
                    native,
                    screen: None,
                    upright: None,
                    generation: 0,
                    twin: None,
                    twinned: false,
                    twin_generation: 0,
                    twin_upright: None,
                    read_back: false,
                });
                if self.surfaces.len().is_multiple_of(10) {
                    log::info!("drawing buffers: {} held, about {} MB", self.surfaces.len(), self.surface_bytes() >> 20);
                }
                self.surfaces.len() - 1
            }
        };
        let asked = rows.unwrap_or((0, height));
        let known = self.surfaces[index].checked.then_some(self.surfaces[index].checked_rows);
        if known.is_some_and(|known| within(known, asked)) {
            return Ok(index);
        }
        let size = self.surfaces[index].size();
        let row = self.surfaces[index].row_bytes();
        let (from, to) = rows.map_or((addr, size), |(start, end)| (addr + start * row, (end - start) * row));
        let others: Vec<usize> = (0..self.surfaces.len())
            .filter(|&i| i != index && self.surfaces[i].dirty_overlaps(from, to))
            .collect();
        if !others.is_empty() {
            let t = std::time::Instant::now();
            self.note_read(&others);
            let done = self.write_back(memory, others);
            note_caller(Caller::Rows, t);
            done?;
            self.begin()?;
        }
        let mut bytes = std::mem::take(&mut self.scratch);
        let whole = 0..size as usize;
        let stale = self.surfaces[index].stale.is_some();
        let unchanged = !stale && self.surfaces[index].watch.is_some_and(|watch| memory.unchanged(addr, size, watch));
        let same = unchanged
            || (!stale && memory.slice(addr, size as usize).is_some_and(|now| self.surfaces[index].shadows(whole.clone(), now)));
        if !same {
            bytes.resize(size as usize, 0);
            memory.read(addr, &mut bytes);
        }
        if !same && (stale || !self.surfaces[index].shadows(whole, &bytes)) {
            if self.surfaces[index].dirty.is_some() {
                let t = std::time::Instant::now();
                self.note_read(&[index]);
                let done = self.write_back(memory, vec![index]);
                note_caller(Caller::Rows, t);
                done?;
                self.begin()?;
                memory.read(addr, &mut bytes);
            }
            self.upload(index, &bytes)?;
            self.surfaces[index].keep(&bytes);
        }
        self.scratch = bytes;
        if !unchanged {
            self.surfaces[index].watch = memory.watch(addr, size);
        }
        let known = known.filter(|_| self.surfaces[index].checked);
        self.surfaces[index].checked = true;
        self.surfaces[index].checked_rows = joined(known, asked);
        Ok(index)
    }

    fn surface_bytes(&self) -> u64 {
        let pixels = |s: &Surface, scale2: u32| u64::from(scaled(s.width, scale2)) * u64::from(scaled(s.height, scale2)) * 4;
        self.surfaces
            .iter()
            .map(|s| {
                let big = 1 + s.twin.is_some() as u64 + s.upright.is_some() as u64 + s.twin_upright.is_some() as u64;
                big * pixels(s, self.scale2) + s.native.is_some() as u64 * pixels(s, 2) + s.shadow.capacity() as u64
            })
            .sum()
    }

    fn overdrawn(&mut self, index: usize, (start, end): (u32, u32), pair: Option<usize>) {
        let s = &self.surfaces[index];
        let row = s.row_bytes();
        let (start, end) = (start / 8 * 8, end.div_ceil(8).saturating_mul(8).min(s.height));
        let (addr, len) = (s.addr + start * row, end.saturating_sub(start) * row);
        for i in 0..self.surfaces.len() {
            if i != index && Some(i) != pair && self.surfaces[i].overlaps(addr, len) {
                self.surfaces[i].checked = false;
            }
        }
    }

    pub(crate) fn refresh_done(&mut self) {
        self.replacing = (std::time::Duration::ZERO, 0);
        static REFRESHES: AtomicU32 = AtomicU32::new(0);
        if REFRESHES.fetch_add(1, Ordering::Relaxed) % 1800 == 1799 {
            log::info!("texture work {}", crate::texture_work());
        }
    }

    pub(crate) fn twins(&self) -> bool {
        self.twins
    }

    pub(crate) fn set_twins(&mut self, twins: bool) {
        if !twins {
            if self.recording {
                self.end_rendering();
            }
            self.twin_draws.clear();
            for surface in &mut self.surfaces {
                surface.untwin();
            }
        }
        self.twins = twins;
    }

    fn reads_twin(&self, texture: &DrawnTexture) -> bool {
        self.texture_source(texture).is_some_and(|(index, _)| self.surfaces[index].twinned)
    }

    fn make_twin(&mut self, index: usize) -> Result<(), String> {
        if self.surfaces[index].twinned {
            return Ok(());
        }
        self.begin()?;
        self.end_rendering_to_use(&[index]);
        let (width, height, kind) = {
            let s = &self.surfaces[index];
            (scaled(s.width, self.scale2), scaled(s.height, self.scale2), s.kind)
        };
        if self.surfaces[index].twin.is_none() {
            let (format, usage, aspect) = surface_image(kind, self.depth_format);
            let image = self.image_in(width, height, 1, format, usage | self.occlusion_usage(kind), aspect, self.image_reserve.is_some())?;
            self.surfaces[index].twin = Some(image);
        }
        self.mark(Work::Copy, false);
        self.barrier();
        let s = &self.surfaces[index];
        let Some(twin) = &s.twin else { unreachable!("made above") };
        let aspect = match kind {
            Kind::Color(_) => vk::ImageAspectFlags::COLOR,
            Kind::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let region = [vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .extent(vk::Extent3D { width, height, depth: 1 })];
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_image(self.commands, s.image.image, vk::ImageLayout::GENERAL, twin.image, vk::ImageLayout::GENERAL, &region);
        }
        self.uploads = true;
        let s = &mut self.surfaces[index];
        s.twinned = true;
        s.twin_changed();
        Ok(())
    }

    fn upload(&mut self, index: usize, bytes: &[u8]) -> Result<(), String> {
        let _time = hitch::time(Part::SurfaceUpload);
        self.end_rendering_to_use(&[]);
        self.forget_clears(index);
        self.barrier();
        self.mark(Work::Upload, false);
        let (width, height, kind, tiled) = {
            let s = &self.surfaces[index];
            (s.width, s.height, s.kind, s.tiled)
        };
        let pixels = (width * height) as u64;
        let native = self.surfaces[index].native.as_ref().filter(|_| !between_whole_scales(self.scale2)).map(|native| native.image);
        let (image, scale2) = match native {
            Some(native) => (native, 2),
            None => (self.surfaces[index].image.image, self.scale2),
        };
        let extent = vk::Extent3D { width: scaled(width, scale2), height: scaled(height, scale2), depth: 1 };
        let region = |offset: u64, aspect: vk::ImageAspectFlags| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                .image_extent(extent)
        };
        match kind {
            Kind::Color(format) if scale2 != 2 => {
                let mut picture = vec![0u8; pixels as usize * 4];
                decode_color(format, tiled, (width, height), bytes, &mut picture);
                let picture = scale_up(picture.as_chunks::<4>().0, width, height, scale2);
                let (buffer, offset, staging) = self.scaled_upload_space(picture.as_flattened().len() as u64)?;
                match &staging {
                    Some(staging) => unsafe { std::slice::from_raw_parts_mut(staging.mapped, picture.as_flattened().len()) },
                    None => self.ring(offset, picture.as_flattened().len() as u64),
                }
                .copy_from_slice(picture.as_flattened());
                unsafe {
                    self.unfenced = true;
                    let regions = [region(offset, vk::ImageAspectFlags::COLOR)];
                    self.device.cmd_copy_buffer_to_image(self.commands, buffer, image, vk::ImageLayout::GENERAL, &regions)
                };
                self.staged.extend(staging.map(|staging| (self.batch, staging)));
            }
            Kind::Color(format) => {
                let offset = self.stage(pixels * 4, 16)?;
                decode_color(format, tiled, (width, height), bytes, self.ring(offset, pixels * 4));
                let regions = [region(offset, vk::ImageAspectFlags::COLOR)];
                unsafe {
                    self.unfenced = true;
                    self.device.cmd_copy_buffer_to_image(self.commands, self.ring.buffer, image, vk::ImageLayout::GENERAL, &regions)
                };
            }
            Kind::Depth(sample) => {
                let mut values = vec![0u32; pixels as usize];
                let mut stencil = vec![0u8; pixels as usize];
                for y in 0..height {
                    for x in 0..width {
                        let at = morton_offset(x, y, width, sample) as usize;
                        let i = ((height - 1 - y) * width + x) as usize;
                        match sample {
                            2 => {
                                let d16 = u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u64;
                                values[i] = ((d16 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32;
                            }
                            3 => values[i] = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0]),
                            _ => {
                                let word = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                                values[i] = word & 0xFF_FFFF;
                                stencil[i] = (word >> 24) as u8;
                            }
                        }
                    }
                }
                if scale2 != 2 {
                    values = scale_up(&values, width, height, scale2);
                    stencil = scale_up(&stencil, width, height, scale2);
                }
                let texels = values.len() as u64;
                let (buffer, depths, staging) = match scale2 {
                    2 => (self.ring.buffer, self.stage(texels * 5, 16)?, None),
                    _ => self.scaled_upload_space(texels * 5)?,
                };
                let stencils = depths + texels * 4;
                let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
                let out = match &staging {
                    Some(staging) => {
                        unsafe { std::slice::from_raw_parts_mut(staging.mapped, (texels * 5) as usize) }
                    }
                    None => self.ring(depths, texels * 5),
                };
                let (words, bytes) = out.split_at_mut((texels * 4) as usize);
                for (word, &value) in words.as_chunks_mut::<4>().0.iter_mut().zip(&values) {
                    *word = if floats { float_depth(value).to_bits() } else { value }.to_le_bytes();
                }
                bytes.copy_from_slice(&stencil);
                let regions = [region(depths, vk::ImageAspectFlags::DEPTH), region(stencils, vk::ImageAspectFlags::STENCIL)];
                unsafe {
                    self.unfenced = true;
                    self.device.cmd_copy_buffer_to_image(self.commands, buffer, image, vk::ImageLayout::GENERAL, &regions)
                };
                if let Some(staging) = staging {
                    self.staged.push((self.batch, staging));
                }
            }
        }
        if scale2 != self.scale2 {
            self.barrier();
            self.blit(index, true);
        }
        self.uploads = true;
        self.surfaces[index].replaced();
        self.surfaces[index].untwin();
        Ok(())
    }

    fn scaled_upload_space(&mut self, size: u64) -> Result<(vk::Buffer, u64, Option<Buffer>), String> {
        if size <= RING_PICTURE && self.used + size + 16 <= RING_FLUSH {
            return Ok((self.ring.buffer, self.stage(size, 16)?, None));
        }
        let staging = self.buffer(size, vk::BufferUsageFlags::TRANSFER_SRC, false)?;
        Ok((staging.buffer, 0, Some(staging)))
    }

    fn end_passes_before_upload(&mut self) {
        if !self.lean() {
            self.end_passes();
        }
    }

    fn blit(&mut self, index: usize, up: bool) {
        let s = &self.surfaces[index];
        let Some(native) = &s.native else { return };
        let aspect = match s.kind {
            Kind::Color(_) => vk::ImageAspectFlags::COLOR,
            Kind::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let corners = |(left, right): (u32, u32), (top, bottom): (u32, u32), scale2: u32| {
            let at = |x: u32, y: u32, z: i32| vk::Offset3D { x: scaled(x, scale2) as i32, y: scaled(y, scale2) as i32, z };
            [at(left, top, 0), at(right, bottom, 1)]
        };
        let (from, to, from_scale2, to_scale2) =
            if up { (native.image, s.image.image, 2, self.scale2) } else { (s.image.image, native.image, self.scale2, 2) };
        let columns = evenly_scaled_parts(s.width, self.scale2);
        let regions: Vec<_> = evenly_scaled_parts(s.height, self.scale2)
            .flat_map(|rows| {
                columns.clone().map(move |columns| {
                    vk::ImageBlit::default()
                        .src_subresource(layers)
                        .src_offsets(corners(columns, rows, from_scale2))
                        .dst_subresource(layers)
                        .dst_offsets(corners(columns, rows, to_scale2))
                })
            })
            .collect();
        unsafe {
            self.unfenced = true;
            self.device.cmd_blit_image(
                self.commands,
                from,
                vk::ImageLayout::GENERAL,
                to,
                vk::ImageLayout::GENERAL,
                &regions,
                vk::Filter::NEAREST,
            )
        };
    }

    fn texture(&mut self, bound: &BoundTexture) -> Result<(vk::ImageView, Option<u32>), String> {
        let size = (bound.width, bound.height);
        let replacement = bound.replacement.as_ref().and_then(|material| {
            let _timed = crate::timed(3);
            self.replacement(material, size).or_else(|| self.outgrown(material, size))
        });
        if let Some((view, smallest)) = replacement {
            return Ok((view, Some(smallest)));
        }
        let key = Arc::as_ptr(&bound.texels) as *const u8 as usize;
        if let Some(texture) = self.textures.get_mut(&key) {
            texture.used = self.batch;
            return Ok((texture.image.view, None));
        }
        let _timed = crate::timed(3);
        self.mark(Work::Upload, false);
        self.end_passes_before_upload();
        let image = self.image_in(
            bound.width,
            bound.height,
            bound.levels,
            COLOR_FORMAT,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
            false,
        )?;
        crate::tally(0, 1);
        let size = bound.texels.len() as u64 * 4;
        crate::count(1, 1);
        crate::count(2, size);
        let offset = self.stage(size, 16)?;
        let staging = self.ring(offset, size);
        for (out, texel) in staging.as_chunks_mut::<4>().0.iter_mut().zip(bound.texels.iter()) {
            *out = *texel;
        }
        let regions: Vec<vk::BufferImageCopy> = (0..bound.levels)
            .scan(offset, |start, level| {
                let (width, height) = (bound.width >> level, bound.height >> level);
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(*start)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(level).layer_count(1),
                    )
                    .image_extent(vk::Extent3D { width, height, depth: 1 });
                *start += (width * height) as u64 * 4;
                Some(region)
            })
            .collect();
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, self.ring.buffer, image.image, vk::ImageLayout::GENERAL, &regions)
        };
        self.uploads |= !self.lean();
        let view = image.view;
        self.textures.insert(key, Texture { image, _texels: bound.texels.clone(), used: self.batch });
        Ok((view, None))
    }

    fn replacement(&mut self, material: &Arc<Material>, size: (u32, u32)) -> Option<(vk::ImageView, u32)> {
        let (hash, batch) = (material.hash(), self.batch);
        if let Some(replaced) = self.replaced.get_mut(&hash) {
            replaced.used = batch;
            return Some((replaced.image.view, replaced.smallest(size)));
        }
        if material.upscaled_bytes().is_some_and(|bytes| !self.upscales(material, bytes)) {
            return None;
        }
        if self.crowded() || batch < self.replacing_from {
            return None;
        }
        self.waiting.entry(hash).or_insert_with(|| (material.clone(), batch)).1 = batch;
        let kept = scaled(1024, self.scale2).next_power_of_two().max(4096).min(self.max_image_size);
        let picture = material.picture(kept)?;
        let bytes = picture.texels.len() as u64;
        let (width, height) = (picture.width, picture.height);
        if width > self.max_image_size || height > self.max_image_size || bytes > self.replaced_budget {
            log::warn!("a texture pack picture, {width}x{height}, is more than the GPU takes");
            material.refuse();
            self.waiting.remove(&hash);
            return None;
        }
        let (spent, uploaded) = self.replacing;
        let mut copied = None;
        if let Some(copy) = self.copying.get_mut(&hash) {
            copy.used = batch;
            if !copy.done.load(Ordering::Acquire) {
                return None;
            }
            if spent >= REPLACING_TIME {
                crate::tally(11, 1);
                return None;
            }
            copied = self.copying.remove(&hash);
        }
        let picture = copied.as_ref().map_or(picture, |copy| copy.picture.clone());
        if copied.is_none() {
            let fits = if self.upload_size_budget {
                upload_fits(spent, uploaded, bytes, self.deferred.contains(&hash))
            } else {
                replacement_fits(spent, uploaded, bytes)
            };
            if !fits {
                if self.upload_size_budget && spent < REPLACING_TIME {
                    self.deferred.insert(hash);
                }
                return None;
            }
            if self.replaced_bytes + bytes > self.replaced_budget {
                return None;
            }
            if self.threaded_picture_copy && bytes > RING_PICTURE {
                let start = std::time::Instant::now();
                match self.start_copy(&picture) {
                    Ok((staging, done)) => {
                        self.copying.insert(hash, Copying { staging, done, picture: picture.clone(), used: batch });
                        self.replacing = (spent + start.elapsed(), uploaded + bytes);
                    }
                    Err(error) => {
                        log::warn!("a texture pack picture can't go on the GPU yet, {error}");
                        self.replacing_from = batch + REPLACING_PAUSE;
                    }
                }
                return None;
            }
        }
        self.deferred.remove(&hash);
        let charged = if copied.is_some() { 0 } else { bytes };
        let start = std::time::Instant::now();
        let image = self.upload_picture(&picture, copied.map(|copy| copy.staging));
        self.replacing = (spent + start.elapsed(), uploaded + charged);
        match image {
            Ok(image) => {
                material.release();
                self.waiting.remove(&hash);
                self.replaced_bytes += bytes;
                let upscaled = material.upscaled_bytes().is_some();
                self.upscaled_bytes += if upscaled { bytes } else { 0 };
                for hash in material.outgrows() {
                    self.outgrown.insert(hash);
                }
                let replaced = Replaced { image, bytes, used: batch, width, height, levels: picture.levels.len() as u32, upscaled };
                let found = (replaced.image.view, replaced.smallest(size));
                self.replaced.insert(hash, replaced);
                Some(found)
            }
            Err(error) => {
                log::warn!("a texture pack picture can't go on the GPU yet, {error}");
                self.replacing_from = batch + REPLACING_PAUSE;
                None
            }
        }
    }

    fn outgrown(&mut self, material: &Arc<Material>, size: (u32, u32)) -> Option<(vk::ImageView, u32)> {
        let mut before = material.before().filter(|_| !material.broken());
        while let Some(text) = before {
            if self.replaced.contains_key(&text.hash()) || text.ready() {
                if let Some(found) = self.replacement(&text, size) {
                    return Some(found);
                }
            }
            before = text.before();
        }
        None
    }

    fn upscales(&mut self, material: &Arc<Material>, bytes: u64) -> bool {
        if material.broken() {
            self.waiting.remove(&material.hash());
            return false;
        }
        self.upscaled_bytes + bytes <= self.upscaled_budget.min(self.replaced_budget / 2)
            && (self.waiting.contains_key(&material.hash())
                || self.waiting.values().filter(|(material, _)| material.upscaled_bytes().is_some() && !material.passed()).count() < UPSCALING_MOST)
    }

    fn upload_picture(&mut self, picture: &crate::pack::Picture, copied: Option<Buffer>) -> Result<Image, String> {
        let (width, height) = (picture.width, picture.height);
        self.mark(Work::Upload, false);
        self.end_passes_before_upload();
        let size = picture.texels.len() as u64;
        let (source, start, staging) = if let Some(copied) = copied {
            (copied.buffer, 0, Some(copied))
        } else if size <= RING_PICTURE && self.used + size <= RING_FLUSH {
            let offset = self.stage(size, 16)?;
            self.ring(offset, size).copy_from_slice(&picture.texels);
            (self.ring.buffer, offset, None)
        } else {
            let staging = self.staging(size)?;
            unsafe { std::ptr::copy_nonoverlapping(picture.texels.as_ptr(), staging.mapped, picture.texels.len()) };
            (staging.buffer, 0, Some(staging))
        };
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let levels = picture.levels.len() as u32;
        let image = match self.image_in(width, height, levels, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR, self.pooled_uploads) {
            Ok(image) => image,
            Err(error) => {
                if let Some(staging) = staging {
                    self.keep_staging(staging);
                }
                return Err(error);
            }
        };
        crate::count(3, 1);
        crate::count(4, size);
        let regions: Vec<vk::BufferImageCopy> = picture
            .levels
            .iter()
            .enumerate()
            .map(|(index, level)| {
                vk::BufferImageCopy::default()
                    .buffer_offset(start + level.offset as u64)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(index as u32).layer_count(1),
                    )
                    .image_extent(vk::Extent3D { width: level.width, height: level.height, depth: 1 })
            })
            .collect();
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, source, image.image, vk::ImageLayout::GENERAL, &regions)
        };
        self.uploads |= !self.lean();
        if let Some(staging) = staging {
            self.staged.push((self.batch, staging));
        }
        Ok(image)
    }

    fn staging(&mut self, size: u64) -> Result<Buffer, String> {
        if !self.pooled_uploads {
            return self.buffer(size, vk::BufferUsageFlags::TRANSFER_SRC, false);
        }
        let best = self.spare.iter().enumerate().filter(|(_, spare)| spare.size >= size).min_by_key(|(_, spare)| spare.size).map(|(i, _)| i);
        if let Some(best) = best {
            return Ok(self.spare.swap_remove(best));
        }
        crate::tally(10, 1);
        self.buffer(size.next_power_of_two().max(8 << 20), vk::BufferUsageFlags::TRANSFER_SRC, false)
    }

    fn keep_staging(&mut self, buffer: Buffer) {
        if self.pooled_uploads && buffer.size >= RING_PICTURE && self.spare.len() < 3 {
            self.spare.push(buffer);
        } else {
            self.destroy_buffer(&buffer);
        }
    }

    fn start_copy(&mut self, picture: &Arc<crate::pack::Picture>) -> Result<(Buffer, Arc<std::sync::atomic::AtomicBool>), String> {
        let staging = self.staging(picture.texels.len() as u64)?;
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (picture, flag, to) = (picture.clone(), done.clone(), staging.mapped as usize);
        copy_apart(move || {
            unsafe { std::ptr::copy_nonoverlapping(picture.texels.as_ptr(), to as *mut u8, picture.texels.len()) };
            flag.store(true, Ordering::Release);
        });
        Ok((staging, done))
    }

    fn destroy_buffer(&self, buffer: &Buffer) {
        let _time = hitch::time(Part::Release);
        unsafe {
            self.device.destroy_buffer(buffer.buffer, None);
            self.device.free_memory(buffer.memory, None);
        }
    }

    #[cfg(test)]
    pub(super) fn device_anisotropy(&self) -> f32 {
        self._shared.anisotropy
    }

    fn sampler(&mut self, filtering: Filtering) -> Result<vk::Sampler, String> {
        if let Some(&sampler) = self.samplers.get(&filtering) {
            return Ok(sampler);
        }
        let mode = |wrap: Wrap| match wrap {
            Wrap::Repeat => vk::SamplerAddressMode::REPEAT,
            Wrap::MirroredRepeat => vk::SamplerAddressMode::MIRRORED_REPEAT,
            _ => vk::SamplerAddressMode::CLAMP_TO_EDGE,
        };
        let filter = |linear: bool| if linear { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let between = if filtering.between { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST };
        let info = vk::SamplerCreateInfo::default()
            .anisotropy_enable(filtering.anisotropic)
            .max_anisotropy(if filtering.anisotropic { self.anisotropy } else { 0.0 })
            .mag_filter(filter(filtering.magnify))
            .min_filter(filter(filtering.minify))
            .mipmap_mode(between)
            .mip_lod_bias((filtering.bias as f32 / 256.0).clamp(-self.max_bias, self.max_bias))
            .address_mode_u(mode(filtering.s))
            .address_mode_v(mode(filtering.t))
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .min_lod(filtering.levels.0 as f32)
            .max_lod(filtering.levels.1 as f32);
        let sampler = unsafe { self.device.create_sampler(&info, None) }.map_err(vk_error("create a sampler"))?;
        self.samplers.insert(filtering, sampler);
        Ok(sampler)
    }

    fn tables(&mut self, tables: &Tables, procedural: &proctex::Tables, fog: &fog::Table, read: Read) -> Result<u64, String> {
        let generation = (tables.generation(), procedural.generation(), fog.generation(), read);
        if let Some((staged, offset)) = self.tables {
            if staged == generation {
                return Ok(offset);
            }
        }
        let (id, hashes) = &mut self.light_hashes;
        let other = *id != tables.id();
        *id = tables.id();
        for ((taken, hash), (&changed, table)) in hashes.iter_mut().zip(tables.changed().iter().zip(tables.entries())) {
            if other || *taken != changed {
                *taken = changed;
                *hash = table_hash(table);
            }
        }
        let mut light = [0; lighting::TABLES];
        for (number, (out, &(_, hash))) in light.iter_mut().zip(hashes.iter()).enumerate() {
            if read.light & (1 << number) != 0 {
                *out = hash;
            }
        }
        let key = TablesKey {
            light,
            procedural: if read.procedural { procedural.generation() } else { 0 },
            fog: if read.fog { fog.generation() } else { 0 },
            read,
        };
        if let Some(&(_, offset)) = self.copied_tables.iter().find(|(copied, _)| *copied == key) {
            self.tables = Some((generation, offset));
            return Ok(offset);
        }
        let offset = self.stage(TABLES_SIZE, self.storage_alignment)?;
        let staging = self.ring(offset, TABLES_SIZE);
        let (colors, steps) = procedural.colors();
        let lights = tables.entries().iter().enumerate().map(|(number, table)| (table.as_flattened(), read.light & (1 << number) != 0));
        let parts = [
            (procedural.maps().as_flattened().as_flattened(), read.procedural),
            (colors.as_flattened(), read.procedural),
            (steps.as_flattened(), read.procedural),
            (fog.entries().as_flattened(), read.fog),
        ];
        let mut out = staging.as_chunks_mut::<4>().0;
        for (part, wanted) in lights.chain(parts) {
            let (here, rest) = out.split_at_mut(part.len());
            if wanted {
                for (bytes, value) in here.iter_mut().zip(part) {
                    *bytes = value.to_le_bytes();
                }
            }
            out = rest;
        }
        self.copied_tables.push((key, offset));
        self.tables = Some((generation, offset));
        Ok(offset)
    }

    fn note_waited(&mut self, at: usize, started: std::time::Instant) {
        self.waited[at] += 1;
        self.waited[at + 1] += started.elapsed().as_nanos() as u64;
        for i in [at, at + 1] {
            crate::DRAW_PIPELINES[i].store(self.waited[i], std::sync::atomic::Ordering::Relaxed);
        }
        crate::count_compile_work(crate::ON_DRAW_COMPILES + at, 1);
        crate::count_compile_work(crate::ON_DRAW_COMPILES + at + 1, started.elapsed().as_nanos() as u64);
    }

    fn fallback(&mut self, drawn: PipelineKey) -> Result<vk::Pipeline, String> {
        crate::count_compile_work(crate::GENERAL_DRAWS, 1);
        let key = drawn.general().for_driver(self.dynamic, self.logic_ops);
        if !self.pipelines.contains_key(&key) {
            self.compiler.record(drawn.general());
        }
        self.pipeline(key)
    }

    fn pipeline(&mut self, key: PipelineKey) -> Result<vk::Pipeline, String> {
        if let Some(&pipeline) = self.pipelines.get(&key) {
            return Ok(pipeline);
        }
        if self.compiler.wait_if_building(PipelineWork::Graphics(key)) {
            self.collect();
            if let Some(&pipeline) = self.pipelines.get(&key) {
                return Ok(pipeline);
            }
        }
        let modules = [self.vertex_module(key.vertex), fragment_module(self.fragment_modules(), &key)];
        let started = std::time::Instant::now();
        let _time = hitch::time(if key.is_generic() { Part::General } else { Part::Pipeline });
        let pipeline = compile_pipeline(
            &self.device,
            self.pipeline_cache,
            self.layout,
            modules,
            &key,
            vk::PipelineCreateFlags::empty(),
            self.dynamic,
            self.depth_format,
        );
        self.note_waited(0, started);
        let pipeline = pipeline?;
        log::debug!(
            target: "zakuro_gpu::pipelines",
            "compiled pipeline {} on the draw in {:.1} ms",
            self.pipelines.len() + 1,
            started.elapsed().as_secs_f64() * 1000.0
        );
        self.pipelines.insert(key, pipeline);
        Ok(pipeline)
    }

    fn cached(&mut self, key: PipelineKey) -> Option<vk::Pipeline> {
        let modules = [self.vertex_module(key.vertex), fragment_module(self.fragment_modules(), &key)];
        let started = std::time::Instant::now();
        let _time = hitch::time(Part::Probe);
        let flags = vk::PipelineCreateFlags::FAIL_ON_PIPELINE_COMPILE_REQUIRED;
        let pipeline = compile_pipeline(&self.device, self.pipeline_cache, self.layout, modules, &key, flags, self.dynamic, self.depth_format);
        self.note_waited(2, started);
        let pipeline = pipeline.ok()?;
        log::debug!(
            target: "zakuro_gpu::pipelines",
            "took pipeline {} from the cache in {:.1} ms",
            self.pipelines.len() + 1,
            started.elapsed().as_secs_f64() * 1000.0
        );
        self.pipelines.insert(key, pipeline);
        Some(pipeline)
    }

    fn pipeline_for(&mut self, drawn: PipelineKey, translating: bool) -> Result<vk::Pipeline, String> {
        if self.generic {
            return self.fallback(drawn);
        }
        let key = drawn.for_driver(self.dynamic, self.logic_ops);
        if let Some((last, pipeline)) = self.last_pipeline {
            if last == key {
                return Ok(pipeline);
            }
        }
        if let Some(&pipeline) = self.pipelines.get(&key) {
            self.last_pipeline = Some((key, pipeline));
            return Ok(pipeline);
        }
        if !translating && self.compiler.asked.insert(key) {
            self.compiler.record(drawn);
            if self.recorded.contains(&key) {
                if let Some(pipeline) = self.cached(key) {
                    return Ok(pipeline);
                }
            }
            self.hand(self.compile_job(key));
            if let Some(&pipeline) = self.pipelines.get(&key) {
                return Ok(pipeline);
            }
        }
        if let VertexStage::Translated(_) = key.vertex {
            let interpreted = PipelineKey { vertex: VertexStage::Interpreted, ..key };
            if self.waits || self.pipelines.contains_key(&interpreted) {
                return self.pipeline(interpreted);
            }
        }
        self.fallback(drawn)
    }

    fn fragment_modules(&self) -> [vk::ShaderModule; 2] {
        [self.fragment_shader, self.depth_fragment_shader]
    }

    fn vertex_module(&self, vertex: VertexStage) -> vk::ShaderModule {
        match vertex {
            VertexStage::Placed => self.vertex_shader,
            VertexStage::Interpreted => self.shade_shader,
            VertexStage::Translated(module) => module,
        }
    }

    pub(crate) fn filled(&mut self, addr: u32, bytes: &[u8]) -> Result<(), String> {
        let end = addr as u64 + bytes.len() as u64;
        self.occlude_filled(addr, bytes.len() as u32);
        for index in 0..self.surfaces.len() {
            let surface = &self.surfaces[index];
            let size = surface.size() as usize;
            if let Some(rows) = rows_filled(surface, addr, bytes.len() as u32) {
                let row = surface.row_bytes() as usize;
                let at = (surface.addr as usize + rows.0 as usize * row) - addr as usize;
                let filled = &bytes[at..at + (rows.1 - rows.0) as usize * row];
                let bpp = surface.kind.bytes() as usize;
                if filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]) {
                    let pixel = filled[..bpp].to_vec();
                    self.clear_rows(index, rows, &pixel)?;
                    let surface = &mut self.surfaces[index];
                    surface.keep_rows(rows.0 as usize * row..rows.1 as usize * row, &pixel);
                    let left = surface.dirty.and_then(|dirty| without(dirty, rows));
                    if left != surface.dirty {
                        surface.dirty = left;
                        surface.guarded = None;
                        surface.write_guarded = None;
                    }
                    if left.is_none() {
                        surface.stale = None;
                    }
                    if left.is_some() {
                        surface.cleared = Some(surface.cleared.map_or(rows, |(from, to)| (from.min(rows.0), to.max(rows.1))));
                    }
                    surface.replaced();
                } else {
                    self.surfaces[index].checked = false;
                }
                continue;
            }
            if surface.addr < addr || surface.addr as u64 + size as u64 > end {
                continue;
            }
            let offset = (surface.addr - addr) as usize;
            let filled = &bytes[offset..offset + size];
            let bpp = surface.kind.bytes() as usize;
            if !filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]) {
                let surface = &mut self.surfaces[index];
                surface.untwin();
                surface.shadow.clear();
                surface.pixel = None;
                surface.watch = None;
                surface.dirty = None;
                surface.guarded = None;
                surface.write_guarded = None;
                surface.cleared = None;
                surface.stale = None;
                surface.checked = false;
                continue;
            }
            let pixel = filled[..bpp].to_vec();
            let value = match surface.kind {
                Kind::Color(format) => vk::ClearValue { color: vk::ClearColorValue { float32: format.decode(&pixel).map(|c| c as f32 / 255.0) } },
                Kind::Depth(sample) => {
                    let (depth, stencil) = match sample {
                        2 => {
                            let d16 = u16::from_le_bytes([pixel[0], pixel[1]]) as u64;
                            (((d16 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32, 0)
                        }
                        3 => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), 0),
                        _ => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), pixel[3] as u32),
                    };
                    vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: float_depth(depth), stencil } }
                }
            };
            self.begin()?;
            self.mark(Work::Clear, false);
            self.end_passes_before_clear(index);
            if self.drawing_into(index) {
                let aspect = match self.surfaces[index].kind {
                    Kind::Color(_) => vk::ImageAspectFlags::COLOR,
                    Kind::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
                };
                let clear = vk::ClearAttachment::default().aspect_mask(aspect).clear_value(value);
                self.steps.push(Step::Clear(clear, self.whole_area(index)));
            } else {
                self.forget_clears(index);
                self.clears.push((index, value));
            }
            if !self.tile_passes {
                self.clear_waiting(|_| true);
            }
            let surface = &mut self.surfaces[index];
            surface.untwin();
            surface.keep_pixel(&pixel);
            surface.dirty = None;
            surface.guarded = None;
            surface.write_guarded = None;
            surface.cleared = None;
            surface.stale = None;
            surface.checked = false;
            surface.replaced();
        }
        Ok(())
    }

    pub(crate) fn prepare_read<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        if self.surfaces.iter().any(|s| s.dirty_overlaps(addr, len)) {
            let t = std::time::Instant::now();
            let done = self.sync(memory, addr, len);
            note_caller(Caller::Read, t);
            done?;
        }
        Ok(())
    }

    pub(crate) fn before_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, width: u32) -> Result<(), String> {
        let end = addr as u64 + len as u64;
        let cleared = |s: &Surface| s.kind.bytes().is_multiple_of(width) && rows_filled(s, addr, len).is_some();
        let partial: Vec<usize> = (0..self.surfaces.len())
            .filter(|&i| {
                let s = &self.surfaces[i];
                s.dirty_overlaps(addr, len) && (s.addr < addr || s.addr as u64 + s.size() as u64 > end) && !cleared(s)
            })
            .collect();
        let written: Vec<usize> = partial.into_iter().filter(|&i| !self.surfaces[i].supersede(addr, len)).collect();
        if !written.is_empty() {
            let t = std::time::Instant::now();
            self.note_read(&written);
            let done = self.write_back(memory, written);
            note_caller(Caller::Fill, t);
            done?;
        }
        Ok(())
    }

    fn place(&mut self, vertices: &[Screen], indices: &[u32], (width, height): (f32, f32), depth_map: DepthMap) -> Result<(u64, u64), String> {
        let index_bytes = (indices.len() * 4) as u64;
        let index_offset = self.stage(index_bytes, 4)?;
        let staging = self.ring(index_offset, index_bytes);
        for (out, index) in staging.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
            *out = index.to_le_bytes();
        }
        let vertex_bytes = (vertices.len() * VERTEX_SIZE) as u64;
        let vertex_offset = self.stage(vertex_bytes, 16)?;
        let staging = self.ring(vertex_offset, vertex_bytes);
        for (out, v) in staging.as_chunks_mut::<VERTEX_SIZE>().0.iter_mut().zip(vertices) {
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
                v.texcoord0_w_over_w * w,
            ];
            for (bytes, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                *bytes = value.to_le_bytes();
            }
        }
        Ok((vertex_offset, index_offset))
    }

    #[cfg(test)]
    pub(super) fn set_translates(&mut self, translates: bool, waits: bool) {
        self.translates = translates;
        self.waits = waits;
    }

    #[cfg(test)]
    pub(super) fn heap_used(&self) -> u64 {
        self.heap_used
    }

    #[cfg(test)]
    pub(super) fn renderings(&mut self) -> u64 {
        self.tile_work().passes
    }

    #[cfg(test)]
    pub(super) fn tile_work(&mut self) -> TileWork {
        self.end_passes();
        self.tile_work
    }

    #[cfg(test)]
    pub(super) fn set_generic(&mut self, generic: bool) {
        self.generic = generic;
    }

    #[cfg(test)]
    pub(super) fn logic_ops(&self) -> bool {
        self.logic_ops
    }

    #[cfg(test)]
    pub(super) fn translations(&self) -> usize {
        self.translated.values().filter(|translation| matches!(translation, Translation::Done(_))).count()
    }

    #[cfg(test)]
    pub(super) fn translated_pipelines(&self) -> usize {
        self.pipelines.keys().filter(|key| matches!(key.vertex, VertexStage::Translated(_))).count()
    }

    fn vertex_stage(&mut self, shading: &Shading) -> (VertexStage, bool) {
        if !self.translates {
            return (VertexStage::Interpreted, false);
        }
        let unit = shading.unit;
        let key = (unit.fingerprint(), unit.entry_point, shading.semantics);
        let translation = match self.last_translation {
            Some((last, translation)) if last == key => translation,
            _ => self.translation(unit, key),
        };
        self.last_translation = Some((key, translation));
        match translation {
            Translation::Pending => (VertexStage::Interpreted, true),
            Translation::Failed => (VertexStage::Interpreted, false),
            Translation::Done(module) => (VertexStage::Translated(module), false),
        }
    }

    fn translation(&mut self, unit: &ShaderUnit, key: ProgramKey) -> Translation {
        if let Some(&translation) = self.translated.get(&key) {
            return translation;
        }
        match unit.prepared() {
            Some(program) => {
                self.translated.insert(key, Translation::Pending);
                self.hand(Job::Translate(key, program));
            }
            None => {
                self.translated.insert(key, Translation::Failed);
                log::debug!(
                    target: "zakuro_gpu::programs",
                    "program {:016X} from {} stays interpreted, it was not prepared",
                    key.0,
                    key.1
                );
            }
        }
        self.translated[&key]
    }

    fn hand(&mut self, job: Job) {
        let job = match self.waits {
            true => job,
            false => match self.compiler.send(job) {
                Some(job) => job,
                None => return,
            },
        };
        let started = std::time::Instant::now();
        let made = hitch::measure(Part::Pipeline, || work(job, &self.device, self.pipeline_cache, self.layout, self.fragment_modules(), self.dynamic, self.depth_format));
        self.note_waited(0, started);
        self.take(made);
    }

    fn collect(&mut self) {
        while self.compiler.outstanding > 0 {
            let Ok(made) = self.compiler.made.try_recv() else {
                break;
            };
            self.compiler.outstanding -= 1;
            self.take(made);
        }
    }

    fn take(&mut self, made: Made) {
        self.last_translation = None;
        match made {
            Made::Translated(key, Ok((words, source))) => {
                let module = match self.modules.get(&source) {
                    Some(&module) => module,
                    None => {
                        let info = vk::ShaderModuleCreateInfo::default().code(&words);
                        match hitch::measure(Part::ShaderModule, || unsafe { self.device.create_shader_module(&info, None) }) {
                            Ok(module) => {
                                self.modules.insert(source, module);
                                module
                            }
                            Err(error) => {
                                log::warn!("could not create a translated program's module, {error}, interpreting it");
                                self.translated.insert(key, Translation::Failed);
                                return;
                            }
                        }
                    }
                };
                self.translated.insert(key, Translation::Done(module));
            }
            Made::Translated(key, Err(_)) => {
                self.translated.insert(key, Translation::Failed);
            }
            Made::Compiled(key, Ok(pipeline)) => match self.pipelines.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(pipeline);
                }
                Entry::Occupied(_) => unsafe { self.device.destroy_pipeline(pipeline, None) },
            },
            Made::Compiled(key, Err(error)) => match key.vertex {
                VertexStage::Translated(failed) => {
                    log::warn!("a translated vertex shader could not be used, {error}, interpreting it");
                    for translation in self.translated.values_mut() {
                        if *translation == Translation::Done(failed) {
                            *translation = Translation::Failed;
                        }
                    }
                }
                _ => log::warn!("could not compile a pipeline, {error}, drawing through the generic one"),
            },
            Made::Helped(helper, Ok(compute)) => match &mut self.helpers[helper as usize] {
                Some(_) => unsafe { destroy_compute(&self.device, &compute) },
                missing => *missing = Some(compute),
            },
            Made::Helped(helper, Err(error)) => log::warn!("could not make the {helper:?} pipeline ahead, {error}"),
        }
    }

    fn stage_shading<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        shading: &Shading,
        depth_map: DepthMap,
    ) -> Result<ShadingStaged, String> {
        let unit = shading.unit;
        let fingerprint = unit.fingerprint();
        let program = match self.programs.get(&fingerprint) {
            Some(&offset) => offset,
            None => {
                let offset = self.stage(PROGRAM_BYTES, self.storage_alignment)?;
                let (program, descriptors) = self.ring(offset, PROGRAM_BYTES).as_chunks_mut::<4>().0.split_at_mut(unit.program.len());
                for (out, word) in program.iter_mut().zip(unit.program.iter()) {
                    *out = word.to_le_bytes();
                }
                for (out, word) in descriptors.iter_mut().zip(unit.descriptors.iter()) {
                    *out = word.to_le_bytes();
                }
                self.programs.insert(fingerprint, offset);
                offset
            }
        };

        let read = unit.inputs_read();
        let mut reads = [0usize; INPUT_REGISTERS];
        let mut count = 0;
        for register in (0..INPUT_REGISTERS).filter(|r| read & (1 << r) != 0) {
            reads[count] = register;
            count += 1;
        }
        let registers = &reads[..count];
        let mut attributes = [[0u32; 4]; INPUT_REGISTERS];
        let mut defaults = [crate::shader::ZERO; INPUT_REGISTERS];
        let mut starts = [0u32; 12];
        let mut kept = false;
        let input_bytes = match shading.inputs {
            Inputs::Decoded(decoded) => {
                let stride = registers.len() as u32 * 16;
                for (slot, &register) in registers.iter().enumerate() {
                    attributes[register] = [0, stride, (slot as u32 * 16) | 3 << 8 | 4 << 16, 0];
                }
                ((decoded.len() * registers.len()).max(1) * 16) as u64
            }
            Inputs::Raw(raw) => {
                let bytes = match self.kept(memory, raw) {
                    Some(at) => {
                        (starts, kept) = (at, true);
                        HEAP_SIZE
                    }
                    None => {
                        let mut total = 0;
                        for (start, &(_, len)) in starts.iter_mut().zip(&raw.arrays) {
                            *start = total;
                            total += len.div_ceil(4) * 4;
                        }
                        total as u64 + 4
                    }
                };
                for &register in registers {
                    defaults[register] = raw.defaults[register];
                    if let Some(field) = raw.fields[register] {
                        let format = field.offset | field.ty << 8 | field.count << 16;
                        attributes[register] = [starts[field.array], field.stride, format, 0];
                    }
                }
                bytes
            }
        };
        let mut block = std::mem::take(&mut self.shading);
        let words = &mut block.words;
        words.clear();
        words.extend(unit.float_uniforms.as_flattened().iter().map(|value| value.to_bits()));
        for [count, start, step, _] in unit.int_uniforms {
            words.extend([count as u32, start as u32, step as i8 as u32, 0]);
        }
        words.extend([unit.bool_uniforms as u32, unit.entry_point, 0, 0]);
        words.extend(shading.semantics);
        let (narrow_x, narrow_y) = shading.narrows.unwrap_or_default();
        words.extend([depth_map.scale, depth_map.offset, narrow_x, narrow_y].map(f32::to_bits));
        let (x, y, width, height) = shading.viewport;
        words.extend([x, y, width, height].map(f32::to_bits));
        words.extend_from_slice(attributes.as_flattened());
        words.extend(defaults.as_flattened().iter().map(|value| value.to_bits()));
        let uniforms = self.stage_block(&mut block, SHADING_SIZE, self.storage_alignment);
        self.shading = block;
        let uniforms = uniforms?;

        let count = shading.primitives.count();
        let index_type = match shading.primitives {
            Primitives::Triangles(indices) if indices.iter().fold(0, |all, &index| all | index) > 0xFFFF => {
                Some(vk::IndexType::UINT32)
            }
            Primitives::Raw { order: RawOrder::InARow(_), .. } => None,
            _ => Some(vk::IndexType::UINT16),
        };
        let index_size = match index_type {
            Some(vk::IndexType::UINT32) => 4,
            Some(_) => 2,
            None => 0,
        };
        let index_bytes = (count * index_size) as u64;
        if let Some((batch, inputs, indices, were_kept)) = self.twinned_inputs.filter(|_| self.pass == Pass::Twin) {
            if batch == self.batch && inputs.1 == input_bytes && indices.1 == index_bytes && were_kept == kept {
                let ranges = [(program, PROGRAM_BYTES), (uniforms, SHADING_SIZE), inputs, indices];
                return Ok(ShadingStaged { ranges, index_type, kept });
            }
        }

        let inputs = match kept {
            true => 0,
            false => self.stage(input_bytes, self.storage_alignment)?,
        };
        match shading.inputs {
            _ if kept => {}
            Inputs::Decoded(decoded) => {
                let staging = self.ring(inputs, input_bytes);
                let mut out = staging.as_chunks_mut::<16>().0.iter_mut();
                for input in decoded {
                    for &register in registers {
                        let Some(slot) = out.next() else { break };
                        let [x, y, z, w] = input[register].map(f32::to_le_bytes);
                        *slot = [x[0], x[1], x[2], x[3], y[0], y[1], y[2], y[3], z[0], z[1], z[2], z[3], w[0], w[1], w[2], w[3]];
                    }
                }
            }
            Inputs::Raw(raw) => {
                for (&(addr, len), &start) in raw.arrays.iter().zip(&starts) {
                    let bytes = memory.slice(addr, len as usize).ok_or("a vertex array is not in one piece")?;
                    self.ring(inputs + start as u64, len as u64).copy_from_slice(bytes);
                }
            }
        }

        let indices = self.stage(index_bytes, 4)?;
        let staging = self.ring(indices, index_bytes);
        match shading.primitives {
            Primitives::Triangles(triangles) if index_size == 4 => {
                for (out, index) in staging.as_chunks_mut::<4>().0.iter_mut().zip(triangles) {
                    *out = index.to_le_bytes();
                }
            }
            Primitives::Triangles(triangles) => {
                for (out, &index) in staging.as_chunks_mut::<2>().0.iter_mut().zip(triangles) {
                    *out = (index as u16).to_le_bytes();
                }
            }
            Primitives::Raw { order: RawOrder::Indexed { bytes, short: true, first }, .. } => {
                for (out, index) in staging.as_chunks_mut::<2>().0.iter_mut().zip(bytes.as_chunks::<2>().0) {
                    *out = u16::from_le_bytes(*index).wrapping_sub(first as u16).to_le_bytes();
                }
            }
            Primitives::Raw { order: RawOrder::Indexed { bytes, short: false, first }, .. } => {
                for (out, &index) in staging.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
                    *out = (index as u16).wrapping_sub(first as u16).to_le_bytes();
                }
            }
            Primitives::Raw { order: RawOrder::InARow(_), .. } => {}
        }
        if self.pass == Pass::Twinned {
            self.twinned_inputs = Some((self.batch, (inputs, input_bytes), (indices, index_bytes), kept));
        }
        let ranges = [(program, PROGRAM_BYTES), (uniforms, SHADING_SIZE), (inputs, input_bytes), (indices, index_bytes)];
        Ok(ShadingStaged { ranges, index_type, kept })
    }

    fn kept<M: GpuMemory>(&mut self, memory: &mut M, raw: &RawInputs) -> Option<[u32; 12]> {
        if !self.kept_arrays {
            return None;
        }
        let mut starts = [0u32; 12];
        let mut kept = true;
        for (start, &(addr, len)) in starts.iter_mut().zip(&raw.arrays) {
            let key = (addr as u64) << 32 | len as u64;
            match self.arrays.get_mut(&key) {
                Some(seen) if memory.unchanged(addr, len, seen.watch) => match seen.at {
                    Some(at) => *start = at,
                    None => {
                        let (at, room) = (self.heap_used, (len.div_ceil(4) * 4 + 4) as u64);
                        let bytes = memory.slice(addr, len as usize).filter(|_| at + room <= HEAP_SIZE);
                        let Some(bytes) = bytes else {
                            kept = false;
                            continue;
                        };
                        unsafe { std::slice::from_raw_parts_mut(self.heap.mapped.add(at as usize), len as usize) }.copy_from_slice(bytes);
                        self.heap_used = at + room;
                        seen.at = Some(at as u32);
                        *start = at as u32;
                    }
                },
                _ => {
                    match memory.watch(addr, len) {
                        Some(watch) => {
                            self.arrays.insert(key, Seen { watch, at: None });
                        }
                        None => {
                            self.arrays.remove(&key);
                        }
                    }
                    kept = false;
                }
            }
        }
        kept.then_some(starts)
    }

    pub(super) fn draw<M: GpuMemory>(&mut self, memory: &mut M, draw: &Draw) -> Result<(), String> {
        let pass = self.pass;
        if pass == Pass::Twin && !self.twins {
            return Ok(());
        }
        if pass != Pass::Twin {
            self.twinned_inputs = None;
        }
        let [left, bottom, right, top] = draw.scissor;
        let (left, bottom) = (left.max(0), bottom.max(0));
        let (right, top) = (right.min(draw.width as i32), top.min(draw.height as i32));
        let empty = match draw.geometry {
            Geometry::Placed { indices, .. } => indices.is_empty(),
            Geometry::Shaded(shading) => shading.primitives.triangles() == 0,
        };
        if empty || right <= left || top <= bottom {
            return Ok(());
        }
        if self.used > RING_FLUSH || !self.sets_fit() {
            self.submit()?;
        }
        if self.arrays.len() > MOST_ARRAYS {
            self.arrays.retain(|_, seen| seen.at.is_some());
        }
        if self.heap_used > HEAP_FLUSH || self.arrays.len() > MOST_ARRAYS / 2 {
            self.submit()?;
            self.wait()?;
            self.heap_used = 0;
            self.arrays.clear();
        }
        self.begin()?;

        let rows = ((draw.height as i32 - top) as u32, (draw.height as i32 - bottom) as u32);
        let height = self.taller(draw.target, Kind::Color(draw.format), draw.width, draw.height);
        let height = match draw.depth {
            Some((addr, bytes)) if self.taller(addr, Kind::Depth(bytes), draw.width, draw.height) != height => draw.height,
            _ => height,
        };
        let raise = (height - draw.height) as i32;
        let (color, depth) = loop {
            let size = (draw.width, height);
            let color = self.surface_rows(memory, draw.target, size, Kind::Color(draw.format), true, Some(rows))?;
            let depth = match draw.depth {
                Some((addr, bytes)) => Some(self.surface_rows(memory, addr, size, Kind::Depth(bytes), true, Some(rows))?),
                None => None,
            };
            if self.surfaces[color].checked && depth.is_none_or(|d| self.surfaces[d].checked) {
                break (color, depth);
            }
        };
        let (bottom, top) = (bottom + raise, top + raise);
        self.occlude_before(memory, draw, (height, raise), rows);

        let twinned = self.twins
            && match pass {
                Pass::Real => {
                    self.surfaces[color].twinned
                        || depth.is_some_and(|depth| self.surfaces[depth].twinned)
                        || draw.textures.iter().flatten().filter_map(|bound| bound.drawn).any(|drawn| self.reads_twin(&drawn))
                }
                Pass::Twinned | Pass::Twin => true,
            };
        if twinned {
            let made = self.make_twin(color).and_then(|()| depth.map_or(Ok(()), |depth| self.make_twin(depth)));
            if let Err(error) = made {
                log::error!("the GPU could not draw the pictures in between, {error}");
                self.set_twins(false);
                if pass == Pass::Twin {
                    return Ok(());
                }
            }
        }
        let twinned = twinned && self.twins;
        let real = pass != Pass::Twin;
        let twin = twinned && pass != Pass::Twinned;

        let mut views = [self.blank.view; 3];
        let mut twin_views = [self.blank.view; 3];
        let mut samplers = [vk::Sampler::null(); 3];
        let mut enabled = 0;
        for (unit, bound) in draw.textures.iter().enumerate() {
            match bound {
                Some(bound) => {
                    let filtering = match bound.drawn {
                        Some(drawn) => {
                            if real {
                                views[unit] = self.copy_texture(&drawn, bound, false)?;
                            }
                            if twin {
                                twin_views[unit] = self.copy_texture(&drawn, bound, true)?;
                            }
                            Filtering::of(bound)
                        }
                        None => {
                            let (view, picture) = self.texture(bound)?;
                            (views[unit], twin_views[unit]) = (view, view);
                            let filtering = match picture {
                                Some(smallest) => Filtering::picture(bound, smallest),
                                None => Filtering::of(bound),
                            };
                            let anisotropic = self.anisotropy > 1.0 && filtering.magnify && filtering.minify && !bound.lookup;
                            Filtering { anisotropic, ..filtering }
                        }
                    };
                    samplers[unit] = self.sampler(filtering)?;
                    enabled |= 1 << unit;
                }
                None => samplers[unit] = self.sampler(Filtering::OFF)?,
            }
        }
        let read = Read { light: draw.lighting.map_or(0, Lighting::tables_read), procedural: draw.proctex, fog: draw.fog };
        let tables = match draw.lighting.is_some() || draw.proctex || draw.fog {
            true => self.tables(draw.tables, draw.proctex_tables, draw.fog_table, read)?,
            false => 0,
        };

        let (width, height) = (draw.width as f32, draw.height as f32);
        let depth_map = draw.depth_map;
        self.collect();
        let (vertex_count, (vertex_offset, index_offset), shaded, (vertex, translating)) = match draw.geometry {
            Geometry::Placed { vertices, indices } => {
                let offsets = self.place(vertices, indices, (width, height), depth_map)?;
                (indices.len(), offsets, None, (VertexStage::Placed, false))
            }
            Geometry::Shaded(shading) => {
                let staged = self.stage_shading(memory, shading, depth_map)?;
                (shading.primitives.count(), (0, 0), Some(staged), self.vertex_stage(shading))
            }
        };
        let topology = match draw.geometry {
            Geometry::Shaded(shading) => shading.primitives.topology(),
            Geometry::Placed { .. } => vk::PrimitiveTopology::TRIANGLE_LIST,
        };


        let r = draw.registers;
        let mut block = std::mem::take(&mut self.uniforms);
        let words = &mut block.words;
        words.clear();
        let mut head = [0u32; 68];
        for (out, base) in head.as_chunks_mut::<8>().0.iter_mut().zip(STAGE_REGISTERS) {
            out[..5].copy_from_slice(&r[base..base + 5]);
        }
        let texture_config = (r[REG_TEXTURE_CONFIG] & !7) | enabled;
        head[48..52].copy_from_slice(&[r[REG_UPDATE_BUFFER], r[REG_BUFFER_COLOR], r[REG_ALPHA_TEST], texture_config]);
        for (out, base) in head[52..64].as_chunks_mut::<4>().0.iter_mut().zip(TEXTURE_UNIT_BASES) {
            *out = [r[base + 2], r[base], 0, 0];
        }
        let depth_flags = depth_map.w_buffer as u32 | (shaded.is_some() as u32) << 1;
        let mapped = (depth_map.offset, depth_map.offset - depth_map.scale);
        let (writes_depth, depth_range) = match draw.geometry {
            _ if depth_map.w_buffer => (true, (0.0, 1.0)),
            Geometry::Placed { .. } => (false, (0.0, 1.0)),
            Geometry::Shaded(_) if [mapped.0, mapped.1].iter().all(|d| (0.0..=1.0).contains(d)) => (false, mapped),
            Geometry::Shaded(_) => (true, (0.0, 1.0)),
        };
        head[64..].copy_from_slice(&[depth_flags, draw.lighting.is_some() as u32, depth_map.scale.to_bits(), depth_map.offset.to_bits()]);
        words.extend_from_slice(&head);
        match draw.lighting {
            Some(lighting) => lighting.pack(words),
            None => words.resize(UNIFORM_WORDS - PROCTEX_WORDS - FOG_WORDS, 0),
        }
        let procedural = [
            proctex::REG_CONFIG,
            proctex::REG_CONFIG + 1,
            proctex::REG_CONFIG + 2,
            proctex::REG_CONFIG + 3,
            proctex::REG_CONFIG + 4,
            proctex::REG_CONFIG + 5,
        ];
        words.extend(procedural.map(|register| r[register]));
        words.extend([0, 0]);
        words.extend([r[fog::REG_COLOR], 0, 0, 0]);
        let uniform_offset = self.stage_block(&mut block, UNIFORM_SIZE, self.uniform_alignment);
        self.uniforms = block;
        let uniform_offset = uniform_offset?;

        let mask = r[REG_DEPTH_COLOR_MASK];
        let writable = r[REG_DEPTH_STENCIL_WRITE] != 0;
        let depth_test = mask & 1 != 0;
        let depth_write = writable && mask & (1 << 12) != 0;
        let stencil_test = draw.depth.is_some_and(|(_, bytes)| bytes == 4) && super::Stencil::read(r, writable).is_some();
        let stencil_compare = match r[REG_STENCIL_TEST] & 1 {
            0 => r[REG_STENCIL_TEST] & !0x70 | 0x10,
            _ => r[REG_STENCIL_TEST],
        };
        let inputs = FragmentInputs { textures: enabled, lit: draw.lighting.is_some(), depth_flags, writes_depth };
        let mut key = key_of(r, inputs, depth.is_some(), vertex);
        let blend_constant = r[REG_BLEND_COLOR].to_le_bytes();
        let blend_elided = !crate::perf::force_blending() && key.elide_blend(blend_constant, || {
            draw.textures.iter().flatten().filter_map(|bound| bound.drawn).any(|texture| {
                let bytes = texture.width * texture.height * Kind::Color(texture.format).bytes();
                self.surfaces[color].overlaps(texture.addr, bytes)
            })
        });
        let blend = key.blend;
        let (color_mask, logic_op) = supported_logic(key.mask, key.logic_op, self.logic_ops);
        let pipeline = self.pipeline_for(key, translating)?;

        self.mark(Work::Draw, false);
        if self.uploads {
            self.end_passes();
            self.pass_barrier();
            self.uploads = false;
        }
        if real {
            if color_mask != 0 {
                self.surfaces[color].drew(rows);
                self.surfaces[color].guard_writes(memory);
                self.overdrawn(color, rows, depth);
            }
            if let Some(depth) = depth {
                if depth_write || (stencil_test && writable) {
                    self.surfaces[depth].drew(rows);
                    self.overdrawn(depth, rows, Some(color));
                    self.surfaces[depth].guard(memory);
                    self.surfaces[depth].guard_writes(memory);
                }
            }
        }
        if twin {
            if color_mask != 0 {
                self.surfaces[color].twin_changed();
            }
            if let Some(depth) = depth.filter(|_| depth_write || (stencil_test && writable)) {
                self.surfaces[depth].twin_changed();
            }
        }

        let flip = super::upside_down(draw.registers) && matches!(draw.geometry, Geometry::Shaded(_));
        let (x, y, viewport_width, viewport_height) = match draw.geometry {
            Geometry::Shaded(shading) if flip => {
                let (x, y, width, viewport_height) = shading.viewport;
                (x, height - y, width, -viewport_height)
            }
            Geometry::Shaded(shading) => shading.viewport,
            Geometry::Placed { .. } => (0.0, 0.0, width, height),
        };
        let y = y + raise as f32;
        let cull = match draw.geometry {
            Geometry::Shaded(shading) if shading.cull == 1 && !flip => vk::CullModeFlags::FRONT,
            Geometry::Shaded(shading) if shading.cull != 0 && !flip => vk::CullModeFlags::BACK,
            Geometry::Shaded(shading) if shading.cull == 1 => vk::CullModeFlags::BACK,
            Geometry::Shaded(shading) if shading.cull != 0 => vk::CullModeFlags::FRONT,
            _ => vk::CullModeFlags::NONE,
        };
        let scale = self.scale2 as f32 / 2.0;
        let scale2 = self.scale2;
        let recorded = Recorded {
            color,
            depth,
            pipeline,
            viewport: vk::Viewport {
                x: x * scale,
                y: y * scale,
                width: viewport_width * scale,
                height: viewport_height * scale,
                min_depth: depth_range.0,
                max_depth: depth_range.1,
            },
            scissor: vk::Rect2D {
                offset: vk::Offset2D { x: left * scale2 as i32 / 2, y: bottom * scale2 as i32 / 2 },
                extent: vk::Extent2D { width: span(left as u32, right as u32, scale2), height: span(bottom as u32, top as u32, scale2) },
            },
            cull,
            depth_test: depth.is_some() && (depth_test || depth_write),
            depth_compare: if depth_test { COMPARES[((mask >> 4) & 7) as usize] } else { vk::CompareOp::ALWAYS },
            depth_write: depth.is_some() && depth_write,
            stencil_test,
            stencil: (stencil_compare, r[REG_STENCIL_OP]),
            writable,
            blend_constants: blend_constant.map(|c| c as f32 / 255.0),
            blend,
            blend_elided,
            color_mask,
            logic_op,
            views,
            samplers,
            uniforms: uniform_offset,
            tables,
            shaded,
            placed: (vertex_offset, index_offset),
            count: vertex_count as u32,
            topology,
        };
        let between = twin.then(|| Recorded { views: twin_views, ..recorded });
        if real {
            self.record_or_hold(recorded);
        }
        if let Some(between) = between {
            self.twin_draws.push(between);
        }
        Ok(())
    }

    fn record(&mut self, recorded: &Recorded) {
        let r = recorded;
        let image_infos: [[vk::DescriptorImageInfo; 1]; 3] = std::array::from_fn(|unit| {
            [vk::DescriptorImageInfo::default()
                .sampler(r.samplers[unit])
                .image_view(r.views[unit])
                .image_layout(vk::ImageLayout::GENERAL)]
        });
        let uniform_info = [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(r.uniforms).range(UNIFORM_SIZE)];
        let tables_info = [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(r.tables).range(TABLES_SIZE)];
        let vertex_infos = r.shaded.map(|staged| {
            let mut infos = staged
                .ranges
                .map(|(offset, range)| [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(offset).range(range)]);
            if staged.kept {
                infos[2][0] = infos[2][0].buffer(self.heap.buffer);
            }
            infos
        });
        let mut bound: [Option<[u64; 3]>; BINDINGS] = [None; BINDINGS];
        for (slot, (&view, &sampler)) in bound.iter_mut().zip(r.views.iter().zip(&r.samplers)) {
            *slot = Some([vk::Handle::as_raw(view), vk::Handle::as_raw(sampler), 0]);
        }
        bound[3] = Some([vk::Handle::as_raw(self.ring.buffer), r.uniforms, UNIFORM_SIZE]);
        bound[4] = Some([vk::Handle::as_raw(self.ring.buffer), r.tables, TABLES_SIZE]);
        if let Some(infos) = &vertex_infos {
            for (slot, [info]) in bound[5..].iter_mut().zip(&infos[..3]) {
                *slot = Some([vk::Handle::as_raw(info.buffer), info.offset, info.range]);
            }
        }
        if !self.pushes && bound.iter().zip(&self.pushed).any(|(key, pushed)| key.is_some() && key != pushed) {
            self.pushed = [None; BINDINGS];
        }
        let mut writes = [vk::WriteDescriptorSet::default(); BINDINGS];
        let mut count = 0;
        for (binding, (key, pushed)) in bound.into_iter().zip(self.pushed.iter_mut()).enumerate() {
            if key.is_none() || key == *pushed {
                continue;
            }
            *pushed = key;
            let write = vk::WriteDescriptorSet::default().dst_binding(binding as u32);
            writes[count] = match (binding, &vertex_infos) {
                (0..=2, _) => write.descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&image_infos[binding]),
                (3, _) => write.descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&uniform_info),
                (4, _) => write.descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&tables_info),
                (_, Some(infos)) => write.descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&infos[binding - 5]),
                (_, None) => unreachable!("bound only for a draw the GPU shades"),
            };
            count += 1;
        }
        let writes = &mut writes[..count];
        let commands = self.commands;
        let face = vk::StencilFaceFlags::FRONT_AND_BACK;
        let (test, op) = r.stencil;
        let stencil_op = |raw: u32| vk::StencilOp::from_raw((raw & 7) as i32);
        let v = r.viewport;
        let (offset, extent) = (r.scissor.offset, r.scissor.extent);
        let set = Set {
            pipeline: Some(r.pipeline),
            viewport: Some([v.x, v.y, v.width, v.height, v.min_depth, v.max_depth].map(f32::to_bits)),
            cull: Some(r.cull),
            topology: Some(r.topology),
            scissor: Some([offset.x, offset.y, extent.width as i32, extent.height as i32]),
            depth_test: Some(r.depth_test),
            depth_compare: Some(r.depth_compare),
            depth_write: Some(r.depth_write),
            stencil: Some((r.stencil_test, test, op, r.writable)),
            blend_constants: Some(r.blend_constants.map(f32::to_bits)),
            blend: Some((r.blend, r.color_mask)),
            logic_op: Some(r.logic_op),
        };
        let last = std::mem::replace(&mut self.set, set);
        unsafe {
            let device = &self.device;
            if last.pipeline != set.pipeline {
                device.cmd_bind_pipeline(commands, vk::PipelineBindPoint::GRAPHICS, r.pipeline);
            }
            if last.viewport != set.viewport {
                device.cmd_set_viewport(commands, 0, &[r.viewport]);
            }
            if last.cull != set.cull {
                device.cmd_set_cull_mode(commands, r.cull);
            }
            if last.topology != set.topology {
                device.cmd_set_primitive_topology(commands, r.topology);
            }
            if last.scissor != set.scissor {
                device.cmd_set_scissor(commands, 0, &[r.scissor]);
            }
            if last.depth_test != set.depth_test {
                device.cmd_set_depth_test_enable(commands, r.depth_test);
            }
            if last.depth_compare != set.depth_compare {
                device.cmd_set_depth_compare_op(commands, r.depth_compare);
            }
            if last.depth_write != set.depth_write {
                device.cmd_set_depth_write_enable(commands, r.depth_write);
            }
            if last.stencil != set.stencil {
                device.cmd_set_stencil_test_enable(commands, r.stencil_test);
                device.cmd_set_stencil_op(
                    commands,
                    face,
                    stencil_op(op),
                    stencil_op(op >> 8),
                    stencil_op(op >> 4),
                    COMPARES[((test >> 4) & 7) as usize],
                );
                device.cmd_set_stencil_compare_mask(commands, face, (test >> 24) & 0xFF);
                device.cmd_set_stencil_write_mask(commands, face, if r.writable { (test >> 8) & 0xFF } else { 0 });
                device.cmd_set_stencil_reference(commands, face, (test >> 16) & 0xFF);
            }
            if last.blend_constants != set.blend_constants {
                device.cmd_set_blend_constants(commands, &r.blend_constants);
            }
            if let Some(state) = &self.blend_state {
                if last.blend != set.blend {
                    state.cmd_set_color_blend_enable(commands, 0, &[r.blend.is_some().into()]);
                    state.cmd_set_color_blend_equation(commands, 0, &[blend_equation(r.blend.unwrap_or(0))]);
                    state.cmd_set_color_write_mask(commands, 0, &[vk::ColorComponentFlags::from_raw(r.color_mask)]);
                }
                if let Some(ops) = self.logic_op_state.as_ref().filter(|_| last.logic_op != set.logic_op) {
                    state.cmd_set_logic_op_enable(commands, r.logic_op.is_some());
                    ops.cmd_set_logic_op(commands, r.logic_op.map_or(vk::LogicOp::COPY, self::logic_op));
                }
            }
            if !writes.is_empty() {
                if let Err(error) = self.bind(vk::PipelineBindPoint::GRAPHICS, self.layout, self.set_layout, writes) {
                    self.pushed = [None; BINDINGS];
                    if !std::mem::replace(&mut self.sets.failed, true) {
                        log::error!("a draw is left out, {error}");
                    }
                    return;
                }
            }
            let device = &self.device;
            self.draws += 1;
            if r.blend_elided {
                crate::BLENDS_ELIDED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            match vertex_infos {
                Some(infos) => match r.shaded.and_then(|staged| staged.index_type) {
                    Some(index_type) => {
                        device.cmd_bind_index_buffer(commands, self.ring.buffer, infos[3][0].offset, index_type);
                        device.cmd_draw_indexed(commands, r.count, 1, 0, 0, 0);
                    }
                    None => device.cmd_draw(commands, r.count, 1, 0, 0),
                },
                None => {
                    device.cmd_bind_vertex_buffers(commands, 0, &[self.ring.buffer], &[r.placed.0]);
                    device.cmd_bind_index_buffer(commands, self.ring.buffer, r.placed.1, vk::IndexType::UINT32);
                    device.cmd_draw_indexed(commands, r.count, 1, 0, 0, 0);
                }
            }
        }
    }

    fn begin_rendering(&mut self, color: usize, depth: Option<usize>) {
        let mut take = |index| self.clears.iter().position(|&(waiting, _)| waiting == index).map(|at| self.clears.swap_remove(at).1);
        let clears = (take(color), depth.and_then(take));
        self.rendering = Some((color, depth));
        if self.lean() {
            self.opening = clears;
            let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.row_clears).into_iter().partition(|&(index, ..)| index == color || Some(index) == depth);
            self.row_clears = later;
            self.steps.extend(now.into_iter().map(|(_, clear, rect)| Step::Clear(clear, rect)));
            return;
        }
        let views = (self.surfaces[color].image.view, depth.map(|d| self.surfaces[d].image.view));
        let whole = self.whole_area(color);
        self.pass_barrier();
        self.begin_rendering_into(views, clears, whole, whole, (true, true));
    }

    fn begin_rendering_into(
        &mut self,
        (color_view, depth_view): (vk::ImageView, Option<vk::ImageView>),
        clears: (Option<vk::ClearValue>, Option<vk::ClearValue>),
        whole: vk::Rect2D,
        area: vk::Rect2D,
        stores: (bool, bool),
    ) {
        self.tile_work.passes += 1;
        if area == whole {
            let (depth_loads, depth_stores) = (depth_view.is_some() && clears.1.is_none(), depth_view.is_some() && stores.1);
            self.tile_work.full_loads += clears.0.is_none() as u64 + depth_loads as u64;
            self.tile_work.full_stores += stores.0 as u64 + depth_stores as u64;
        }
        let attachment = |view: vk::ImageView, clear: Option<vk::ClearValue>, stores: bool| {
            vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::GENERAL)
                .load_op(if clear.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD })
                .clear_value(clear.unwrap_or_default())
                .store_op(if stores { vk::AttachmentStoreOp::STORE } else { vk::AttachmentStoreOp::NONE })
        };
        let colors = [attachment(color_view, clears.0, stores.0)];
        let depth_attachment = depth_view.map(|view| attachment(view, clears.1, stores.1));
        let mut info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&colors);
        if let Some(depth_attachment) = &depth_attachment {
            info = info.depth_attachment(depth_attachment).stencil_attachment(depth_attachment);
        }
        self.unfenced = true;
        unsafe { self.device.cmd_begin_rendering(self.commands, &info) };
    }

    pub(crate) fn flush<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        let _timed = crate::timed(5);
        let dirty = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].dirty.is_some()).collect();
        let t = std::time::Instant::now();
        let done = self.write_back(memory, dirty);
        note_caller(Caller::Flush, t);
        done?;
        self.submit()?;
        self.wait()
    }

    pub(crate) fn copy_drawn<M: GpuMemory>(&mut self, memory: &mut M) -> Result<Option<crate::Drawn>, String> {
        let _timed = crate::timed(5);
        let mut dirty: Vec<usize> = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].dirty_overlaps(0, u32::MAX)).collect();
        // must be the order write_back writes them
        dirty.sort_by_key(|&i| self.surfaces[i].captured().is_some());
        let all_there = dirty.iter().all(|&i| {
            let s = &self.surfaces[i];
            let (first, last) = s.dirty.unwrap_or((0, s.height));
            memory.mapped(s.addr + first * s.row_bytes(), (last - first) * s.row_bytes())
        });
        if dirty.is_empty() || !all_there {
            return Ok(None);
        }
        let total: u64 = dirty.iter().map(|&i| self.readback_size(&self.surfaces[i])).sum();
        let mut staging = match self.point_staging.take().map(Arc::try_unwrap) {
            Some(Ok(staging)) if staging.buffer.size >= total => staging,
            _ => {
                let buffer = self.buffer(total.next_power_of_two(), vk::BufferUsageFlags::TRANSFER_DST, true)?;
                let fence = unsafe { self.device.create_fence(&vk::FenceCreateInfo::default(), None) };
                match fence {
                    Ok(fence) => Staging { device: self._shared.clone(), buffer, fence, submitted: false },
                    Err(error) => {
                        self.destroy_buffer(&buffer);
                        return Err(vk_error("create a fence")(error));
                    }
                }
            }
        };
        self.mark(Work::Download, false);
        self.begin()?;
        self.end_rendering_to_use(&dirty);
        let offsets = self.record_readback(&dirty, staging.buffer.buffer);
        self.submit()?;
        if std::mem::take(&mut staging.submitted) {
            unsafe {
                hitch::measure(Part::RasterFence, || self.device.wait_for_fences(&[staging.fence], true, u64::MAX)).map_err(vk_error("wait for the GPU"))?;
                self.device.reset_fences(&[staging.fence]).map_err(vk_error("reset a fence"))?;
            }
        }
        unsafe { self.device.queue_submit(self.queue, &[], staging.fence) }.map_err(vk_error("submit"))?;
        staging.submitted = true;
        let drawn = dirty
            .iter()
            .zip(offsets)
            .map(|(&i, offset)| {
                let s = &self.surfaces[i];
                let (first, last) = s.dirty.unwrap_or((0, s.height));
                let row = s.row_bytes() as usize;
                let rows = first as usize * row..last as usize * row;
                let mut now = vec![0u8; rows.len()];
                memory.read(s.addr + rows.start as u32, &mut now);
                let was = match s.pixel {
                    Some(pixel) => {
                        let mut was = vec![0u8; rows.len()];
                        crate::pattern::fill(&mut was, &pixel[..s.kind.bytes() as usize]);
                        Some(was)
                    }
                    None => (s.shadow.len() == s.size() as usize).then(|| s.shadow[rows.clone()].to_vec()),
                };
                Drawn {
                    addr: s.addr,
                    rows: (first, last),
                    width: s.width,
                    height: s.height,
                    kind: s.kind,
                    tiled: s.tiled,
                    at: offset as usize,
                    len: self.readback_size(s) as usize,
                    scale2: self.readback_scale2(s),
                    now,
                    was,
                    stale: stale_in(s.stale, &rows),
                }
            })
            .collect();
        let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
        let staging = Arc::new(staging);
        self.point_staging = Some(staging.clone());
        Ok(Some(Box::new(move || read_drawn(&staging, floats, drawn))))
    }

    pub(crate) fn forget(&mut self) {
        self.arrays.clear();
        self.heap_used = HEAP_SIZE;
        if let Some(occlusion) = &mut self.occlusion {
            occlusion.forget();
        }
        for surface in &mut self.surfaces {
            surface.untwin();
            surface.shadow.clear();
            surface.pixel = None;
            surface.watch = None;
            surface.dirty = None;
            surface.guarded = None;
            surface.write_guarded = None;
            surface.cleared = None;
            surface.stale = None;
            surface.checked = false;
            surface.replaced();
        }
    }

    #[track_caller]
    pub(crate) fn sync<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        self.sync_where(memory, addr, len, |_| true)
    }

    #[track_caller]
    pub(crate) fn sync_depth<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        self.sync_where(memory, addr, len, |surface| matches!(surface.kind, Kind::Depth(_)))
    }

    #[track_caller]
    fn sync_where<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        len: u32,
        kept: impl Fn(&Surface) -> bool,
    ) -> Result<(), String> {
        let overlapping: Vec<usize> =
            (0..self.surfaces.len()).filter(|&i| kept(&self.surfaces[i]) && self.surfaces[i].overlaps(addr, len)).collect();
        let dirty: Vec<usize> = overlapping.iter().copied().filter(|&i| self.surfaces[i].dirty_overlaps(addr, len)).collect();
        let from = std::panic::Location::caller();
        let traced = option_env!("ZAKURO_QA_TRACE").is_some() && !dirty.is_empty();
        let surfaces: Vec<String> = dirty
            .iter()
            .filter(|_| traced)
            .map(|&i| {
                let s = &self.surfaces[i];
                let kind = if matches!(s.kind, Kind::Depth(_)) { "depth" } else { "color" };
                format!(
                    "{kind} 0x{:08X} {}x{} rows={:?} captured={} native={}",
                    s.addr,
                    s.width,
                    s.height,
                    s.dirty,
                    s.captured().is_some(),
                    s.native.is_some()
                )
            })
            .collect();
        let t = std::time::Instant::now();
        self.note_read(&dirty);
        let done = self.write_back(memory, dirty);
        note_caller(Caller::Sync, t);
        if traced {
            qa_readback(format_args!(
                "from={}:{} addr=0x{addr:08X} len={len} scale={} total_ms={:.2} {surfaces:?}",
                from.file().rsplit(['/', '\\']).next().unwrap_or(""),
                from.line(),
                self.scale2 as f32 / 2.0,
                t.elapsed().as_secs_f32() * 1000.0
            ));
        }
        done?;
        for i in overlapping {
            self.surfaces[i].checked = false;
        }
        Ok(())
    }

    pub(crate) fn display_transfer<M: GpuMemory>(&mut self, memory: &mut M, transfer: &Transfer) -> Result<bool, String> {
        let t = transfer;
        let input_kind = Kind::Color(t.input_format);
        let output_kind = Kind::Color(t.output_format);
        let output_size = (t.output_width, t.output_height);
        let whole = t.output_width.is_multiple_of(8) && t.output_height.is_multiple_of(8);
        let short = t.flip && t.copy.1 < t.output_height;
        if t.copy.0 == 0 || t.copy.1 == 0 || (t.output_tiled && !whole) || short {
            return Ok(false);
        }
        let tiled = !t.input_linear;
        let rows = t.copy.1 * t.scale.1;
        let step = if tiled { 8 } else { 1 };
        let step_bytes = step * t.input_width * input_kind.bytes();
        let row_in = |s: &Surface| {
            let offset = t.input.checked_sub(s.addr).filter(|offset| offset % step_bytes == 0)? / step_bytes * step;
            (offset + rows <= s.height).then_some(offset)
        };
        let Some((addr, input_size, row)) = self
            .surfaces
            .iter()
            .filter(|s| s.kind == input_kind && s.tiled == tiled && s.width == t.input_width)
            .filter_map(|s| Some((s, row_in(s)?)))
            .max_by_key(|&(s, row)| newest(s, (row, row + rows)))
            .map(|(s, row)| (s.addr, (s.width, s.height), row))
        else {
            return Ok(false);
        };
        let row_bytes = (input_size.0 * input_kind.bytes()) as u64;
        let read_start = addr as u64 + row as u64 * row_bytes;
        let read_end = read_start + rows as u64 * row_bytes;
        let output_end = t.output as u64 + (t.output_width * t.output_height * output_kind.bytes()) as u64;
        if read_start < output_end && (t.output as u64) < read_end {
            return Ok(false);
        }
        self.occlude_transferred(t.input);
        self.begin()?;
        let (source, target) = loop {
            let source = self.surface_rows(memory, addr, input_size, input_kind, tiled, Some((row, row + rows)))?;
            let target = self.surface(memory, t.output, output_size, output_kind, t.output_tiled)?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        let scale2 = self.scale2;
        let n = move |size: u32| scaled(size, scale2) as i32;
        let footprint = match scale2 > 2 && t.output_tiled && (t.scale.0 > 1 || t.scale.1 > 1) {
            true if between_whole_scales(scale2) => scale2 as i32,
            true => (scale2 / 2) as i32,
            false => 0,
        };
        let (copied_rows, source_row, source_height) = match between_whole_scales(scale2) {
            true => {
                let copied_rows = span(t.output_height.saturating_sub(t.copy.1), t.output_height, scale2);
                (copied_rows, 0, transfer_source_end(t, input_size.1, row, scale2))
            }
            false => (scaled(t.copy.1, scale2), n(row), n(input_size.1)),
        };
        let constants: [i32; 12] = [
            n(t.copy.0),
            copied_rows as i32,
            n(rows),
            n(t.output_height),
            t.scale.0 as i32,
            t.scale.1 as i32,
            t.flip as i32,
            format_index(t.input_format),
            format_index(t.output_format),
            source_row,
            source_height,
            footprint,
        ];
        let twinned = self.twins && (self.surfaces[source].twinned || self.surfaces[target].twinned);
        let twinned = twinned
            && match self.make_twin(target) {
                Ok(()) => true,
                Err(error) => {
                    log::error!("the GPU could not transfer the picture in between, {error}");
                    self.set_twins(false);
                    false
                }
            };
        let views = (self.surfaces[source].image.view, self.surfaces[target].image.view);
        let size = (scaled(t.copy.0, self.scale2), copied_rows);
        self.dispatch_transfer(views, &[source, target], constants, size)?;
        if twinned {
            self.dispatch_transfer((self.surface_view(source, true), self.surface_view(target, true)), &[source, target], constants, size)?;
            self.surfaces[target].twin_changed();
        }
        self.surfaces[target].changed();
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (0, self.surfaces[target].height), None);
        if !self.lean() || self.surfaces[target].read_back || crate::raster::late_screens() {
            self.capture(target)?;
        }
        self.capture_screen(target)?;
        if twinned && self.direct {
            self.upright_image(target, true)?;
        }
        self.submit()?;
        Ok(true)
    }

    pub(crate) fn texture_copy<M: GpuMemory>(&mut self, memory: &mut M, copy: &TileCopy) -> Result<bool, String> {
        let c = copy;
        let place = |s: &Surface| {
            if !matches!(s.kind, Kind::Color(_)) || !s.tiled || c.input < s.addr || c.size == 0 {
                return None;
            }
            let tile = 64 * s.kind.bytes();
            let tile_row = s.width / 8 * tile;
            let ((line, skip), (out_line, out_skip)) = match (c.input_line, c.output_line) {
                ((0, _), _) | (_, (0, _)) => ((tile_row, 0), (tile_row, 0)),
                lines => lines,
            };
            let offset = c.input - s.addr;
            let whole = line > 0
                && line.is_multiple_of(tile)
                && line + skip == tile_row
                && out_line == line
                && out_skip.is_multiple_of(tile)
                && c.size.is_multiple_of(line)
                && offset.is_multiple_of(tile)
                && offset % tile_row + line <= tile_row;
            if !whole {
                return None;
            }
            let (x, y, rows) = (offset % tile_row / tile * 8, offset / tile_row * 8, c.size / line * 8);
            let out_width = (out_line + out_skip) / tile * 8;
            (y + rows <= s.height && out_width <= 1024).then_some((x, y, line / tile * 8, rows, out_width))
        };
        let Some((found, (x, y, copy_width, rows, out_width))) = (0..self.surfaces.len())
            .filter_map(|i| Some((i, place(&self.surfaces[i])?)))
            .max_by_key(|&(i, (_, y, _, rows, _))| newest(&self.surfaces[i], (y, y + rows)))
        else {
            return Ok(false);
        };
        if !newest(&self.surfaces[found], (y, y + rows)).0 {
            return Ok(false);
        }
        let (addr, width, height, kind) = {
            let s = &self.surfaces[found];
            (s.addr, s.width, s.height, s.kind)
        };
        let row_bytes = (width * kind.bytes()) as u64;
        let (read, read_end) = (addr as u64 + y as u64 * row_bytes, addr as u64 + (y + rows) as u64 * row_bytes);
        let output_end = c.output as u64 + (out_width * rows * kind.bytes()) as u64;
        if read < output_end && (c.output as u64) < read_end {
            return Ok(false);
        }
        self.begin()?;
        let (source, target) = loop {
            let source = self.surface_rows(memory, addr, (width, height), kind, true, Some((y, y + rows)))?;
            let target = self.surface(memory, c.output, (out_width, rows), kind, true)?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        let twinned = self.twins && (self.surfaces[source].twinned || self.surfaces[target].twinned);
        let twinned = twinned
            && match self.make_twin(target) {
                Ok(()) => true,
                Err(error) => {
                    log::error!("the GPU could not copy the picture in between, {error}");
                    self.set_twins(false);
                    false
                }
            };
        self.end_rendering_to_use(&[source, target]);
        self.mark(Work::Copy, false);
        self.barrier();
        let n = { let scale2 = self.scale2; move |v: u32| scaled(v, scale2) };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let region = [vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .src_offset(vk::Offset3D { x: n(x) as i32, y: n(height - y - rows) as i32, z: 0 })
            .extent(vk::Extent3D { width: n(copy_width), height: n(rows), depth: 1 })];
        let image = |s: &Surface, twin: bool| match &s.twin {
            Some(image) if twin && s.twinned => image.image,
            _ => s.image.image,
        };
        let mut copies = vec![(image(&self.surfaces[source], false), image(&self.surfaces[target], false))];
        if twinned {
            copies.push((image(&self.surfaces[source], true), image(&self.surfaces[target], true)));
        }
        for (from, to) in copies {
            unsafe {
                self.unfenced = true;
                self.device.cmd_copy_image(self.commands, from, vk::ImageLayout::GENERAL, to, vk::ImageLayout::GENERAL, &region);
            }
        }
        if twinned {
            self.surfaces[target].twin_changed();
        }
        self.uploads = true;
        self.surfaces[target].drew((0, rows));
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (0, rows), None);
        log::debug!("texture copy of {copy_width}x{rows} at {x},{y} of 0x{addr:08X} on the GPU");
        Ok(true)
    }

    fn dispatch_transfer(&mut self, (source, target): (vk::ImageView, vk::ImageView), used: &[usize], constants: [i32; 12], size: (u32, u32)) -> Result<(), String> {
        self.mark(Work::Transfer, false);
        let Compute { layout, set_layout, pipeline, .. } = self.helper(self.transfer_helper())?;
        self.end_rendering_to_use(used);
        self.barrier();
        let infos = [source, target].map(|view| [vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)]);
        let mut writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&infos[0]),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&infos[1]),
        ];
        let mut bytes = [0u8; 48];
        for (bytes, constant) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(constants) {
            *bytes = constant.to_le_bytes();
        }
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind(vk::PipelineBindPoint::COMPUTE, layout, set_layout, &mut writes)?;
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &bytes);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, size.0.div_ceil(8), size.1.div_ceil(8), 1);
        }
        Ok(())
    }

    fn texture_source(&self, texture: &DrawnTexture) -> Option<(usize, u32)> {
        let depth = match texture.format {
            ColorFormat::Rgba8 => Some(Kind::Depth(4)),
            ColorFormat::Rgb8 => Some(Kind::Depth(3)),
            _ => None,
        };
        let kinds = [Some(Kind::Color(texture.format)), depth];
        let tile_rows = 8 * texture.width * Kind::Color(texture.format).bytes();
        (0..self.surfaces.len())
            .filter_map(|i| {
                let s = &self.surfaces[i];
                if !(kinds.contains(&Some(s.kind)) && s.tiled && s.width == texture.width) {
                    return None;
                }
                let row = texture.addr.checked_sub(s.addr).filter(|offset| offset % tile_rows == 0)? / tile_rows * 8;
                let past = row + texture.height > s.height;
                (row < s.height && (!past || matches!(s.kind, Kind::Color(_)))).then_some((i, row))
            })
            .max_by_key(|&(i, row)| (row + texture.height <= self.surfaces[i].height, newest(&self.surfaces[i], (row, row + texture.height))))
    }

    pub(crate) fn covers(&self, texture: &DrawnTexture) -> bool {
        self.texture_source(texture).is_some_and(|(index, row)| row + texture.height <= self.surfaces[index].height)
    }

    pub(crate) fn holds(&self, texture: &DrawnTexture) -> bool {
        let Some((index, row)) = self.texture_source(texture) else { return false };
        let surface = &self.surfaces[index];
        let changed = surface.cleared.is_some_and(|(from, to)| {
            let (from, to) = (from.max(row), to.min(row + texture.height));
            let at = surface.addr + from * surface.row_bytes();
            from < to
                && (!surface.checked
                    || (0..self.surfaces.len()).any(|i| i != index && self.surfaces[i].dirty_overlaps(at, (to - from) * surface.row_bytes())))
        });
        let row_bytes = surface.row_bytes();
        let stale = surface.stale.is_some_and(|(from, to)| from < (row + texture.height) * row_bytes && row * row_bytes < to);
        surface.dirty.is_some() && !changed && !stale
    }

    pub(crate) fn holds_unchanged<M: GpuMemory>(&self, memory: &mut M, texture: &DrawnTexture) -> bool {
        let Some((index, row)) = self.texture_source(texture) else { return false };
        let surface = &self.surfaces[index];
        if !matches!(surface.kind, Kind::Color(_)) || surface.dirty.is_some() || surface.stale.is_some() {
            return false;
        }
        let row_bytes = surface.row_bytes();
        let rows = (surface.height - row).min(texture.height);
        let (at, len) = (surface.addr + row * row_bytes, rows * row_bytes);
        if (0..self.surfaces.len()).any(|i| i != index && self.surfaces[i].dirty_overlaps(at, len)) {
            return false;
        }
        let range = (row * row_bytes) as usize..((row + rows) * row_bytes) as usize;
        if let Some(now) = memory.slice(at, len as usize) {
            return surface.shadows(range, now);
        }
        let mut now = vec![0u8; len as usize];
        memory.read(at, &mut now);
        surface.shadows(range, &now)
    }

    fn copy_texture(&mut self, texture: &DrawnTexture, bound: &BoundTexture, twin: bool) -> Result<vk::ImageView, String> {
        self.mark(Work::Copy, false);
        let (source, row) = self.texture_source(texture).ok_or("the buffer a texture was drawn into is gone")?;
        let twin = twin && self.surfaces[source].twinned;
        let generation = match twin {
            true => self.surfaces[source].twin_generation,
            false => self.surfaces[source].generation,
        };
        let rows = (self.surfaces[source].height - row).min(texture.height);
        let memory = if rows < texture.height {
            if bound.texels.len() != (texture.width * texture.height) as usize {
                return Err("a texture reaching past the buffer drawn into it came without its texels".to_owned());
            }
            Some(bound.texels.clone())
        } else {
            None
        };
        let batch = self.batch;
        if let Some(copy) = self.copies(twin).get_mut(texture) {
            let same_memory = match (&copy.memory, &memory) {
                (Some(kept), Some(now)) => Arc::ptr_eq(kept, now),
                (kept, now) => kept.is_none() && now.is_none(),
            };
            if copy.surface == source && copy.generation == generation && same_memory {
                copy.used = batch;
                return Ok(copy.image.view);
            }
        }
        if !self.copies(twin).contains_key(texture) {
            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST;
            self.end_rendering();
            let image = self.image(scaled(texture.width, self.scale2), scaled(texture.height, self.scale2), COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            self.copies(twin).insert(*texture, Copied { image, surface: source, generation, memory: None, used: batch });
        }
        let (view, image) = (self.copies(twin)[texture].image.view, self.copies(twin)[texture].image.image);
        if memory.is_some() {
            self.texture(bound)?;
            let key = Arc::as_ptr(&bound.texels) as *const u8 as usize;
            let from = self.textures.get(&key).ok_or("a texture reaching past the buffer drawn into it was not uploaded")?.image.image;
            self.end_rendering();
            self.barrier();
            let n = self.scale2;
            let rect = |n: u32| {
                let (width, top, bottom) = (scaled(texture.width, n) as i32, scaled(rows, n) as i32, scaled(texture.height, n) as i32);
                [vk::Offset3D { x: 0, y: top, z: 0 }, vk::Offset3D { x: width, y: bottom, z: 1 }]
            };
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
            let region = [vk::ImageBlit::default().src_subresource(layers).src_offsets(rect(2)).dst_subresource(layers).dst_offsets(rect(n))];
            unsafe {
                self.unfenced = true;
                self.device.cmd_blit_image(
                    self.commands,
                    from,
                    vk::ImageLayout::GENERAL,
                    image,
                    vk::ImageLayout::GENERAL,
                    &region,
                    vk::Filter::NEAREST,
                )
            };
        }
        if let Kind::Depth(bytes) = self.surfaces[source].kind {
            self.copy_depth(source, row, bytes, view, texture, twin)?;
        } else {
            let format = format_index(texture.format);
            let n = { let scale2 = self.scale2; move |size: u32| scaled(size, scale2) };
            let (width, height) = (n(texture.width) as i32, n(rows) as i32);
            let (row, source_height) = (n(row) as i32, n(self.surfaces[source].height) as i32);
            let constants = [width, height, height, height, 1, 1, 1, format, format, row, source_height, 0];
            let from = self.surface_view(source, twin);
            self.dispatch_transfer((from, view), &[source], constants, (n(texture.width), n(rows)))?;
        }
        self.uploads = true;
        if let Some(copy) = self.copies(twin).get_mut(texture) {
            copy.surface = source;
            copy.generation = generation;
            copy.memory = memory;
            copy.used = batch;
        }
        Ok(view)
    }

    fn copies(&mut self, twin: bool) -> &mut QuickMap<DrawnTexture, Copied> {
        match twin {
            true => &mut self.twin_copies,
            false => &mut self.copies,
        }
    }

    fn surface_view(&self, index: usize, twin: bool) -> vk::ImageView {
        let surface = &self.surfaces[index];
        match &surface.twin {
            Some(image) if twin && surface.twinned => image.view,
            _ => surface.image.view,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_depth(&mut self, source: usize, row: u32, bytes: u32, view: vk::ImageView, texture: &DrawnTexture, twin: bool) -> Result<(), String> {
        let n = { let scale2 = self.scale2; move |size: u32| scaled(size, scale2) };
        let (width, height) = (n(self.surfaces[source].width), n(self.surfaces[source].height));
        let pixels = (width * height) as u64;
        let stencils_at = (pixels * 4).next_multiple_of(self.storage_alignment);
        let samples = self.samples(stencils_at + pixels.next_multiple_of(4))?;
        let Compute { layout, set_layout, pipeline, .. } = self.helper(Helper::Depth)?;
        self.end_rendering_to_use(&[source]);
        self.barrier();
        let extent = vk::Extent3D { width, height, depth: 1 };
        let region = |offset: u64, aspect: vk::ImageAspectFlags| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                .image_extent(extent)
        };
        let regions = [region(0, vk::ImageAspectFlags::DEPTH), region(stencils_at, vk::ImageAspectFlags::STENCIL)];
        let depths = [vk::DescriptorBufferInfo::default().buffer(samples).offset(0).range(pixels * 4)];
        let stencils = [vk::DescriptorBufferInfo::default().buffer(samples).offset(stencils_at).range(pixels.next_multiple_of(4))];
        let target = [vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)];
        let mut writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&depths),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&stencils),
            vk::WriteDescriptorSet::default()
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&target),
        ];
        let (texture_width, texture_height) = (n(texture.width), n(texture.height));
        let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
        let constants = [texture_width as i32, texture_height as i32, width as i32, height as i32, n(row) as i32, (bytes == 4) as i32, floats as i32];
        let constants: Vec<u8> = constants.iter().flat_map(|c| c.to_le_bytes()).collect();
        unsafe {
            let surface = &self.surfaces[source];
            let image = match &surface.twin {
                Some(image) if twin && surface.twinned => image.image,
                _ => surface.image.image,
            };
            self.unfenced = true;
            self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, samples, &regions);
            self.barrier();
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind(vk::PipelineBindPoint::COMPUTE, layout, set_layout, &mut writes)?;
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, texture_width.div_ceil(8), texture_height.div_ceil(8), 1);
        }
        Ok(())
    }

    fn capture(&mut self, index: usize) -> Result<(), String> {
        self.mark(Work::Capture, false);
        let (width, height) = (self.surfaces[index].width, self.surfaces[index].height);
        let size = (width * height * 4) as u64;
        if self.surfaces[index].capture.is_none() {
            let buffer = self.buffer(size, vk::BufferUsageFlags::TRANSFER_DST, true)?;
            self.surfaces[index].capture = Some(Capture { buffer, batch: 0, current: false, watched: false, pictures: VecDeque::new() });
        }
        self.end_rendering_to_use(&[index]);
        self.barrier();
        if self.scale2 != 2 {
            self.blit(index, false);
            self.barrier();
        }
        let batch = self.batch;
        let surface = &mut self.surfaces[index];
        let source = surface.native.as_ref().unwrap_or(&surface.image).image;
        let Some(capture) = surface.capture.as_mut() else { unreachable!("made above") };
        let region = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width, height, depth: 1 })];
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_image_to_buffer(self.commands, source, vk::ImageLayout::GENERAL, capture.buffer.buffer, &region);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        capture.batch = batch;
        capture.current = true;
        Ok(())
    }

    fn capture_screen(&mut self, index: usize) -> Result<(), String> {
        if self.direct {
            return self.upright_image(index, false);
        }
        self.mark(Work::Capture, false);
        let (width, height) = (scaled(self.surfaces[index].height, self.scale2), scaled(self.surfaces[index].width, self.scale2));
        let size = (width * height * 4) as u64;
        if self.surfaces[index].screen.is_none() {
            let buffer = self.buffer(size, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
            self.surfaces[index].screen = Some(Capture { buffer, batch: 0, current: false, watched: false, pictures: VecDeque::new() });
        }
        let Compute { layout, set_layout, pipeline, .. } = self.helper(Helper::Upright)?;
        self.end_rendering_to_use(&[index]);
        self.barrier();
        let batch = self.batch;
        let surface = &self.surfaces[index];
        let Some(screen) = surface.screen.as_ref() else { unreachable!("made above") };
        let source = [vk::DescriptorImageInfo::default().image_view(surface.image.view).image_layout(vk::ImageLayout::GENERAL)];
        let pixels = [vk::DescriptorBufferInfo::default().buffer(screen.buffer.buffer).offset(0).range(size)];
        let mut writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&source),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&pixels),
        ];
        let constants: Vec<u8> = [width as i32, height as i32].iter().flat_map(|c| c.to_le_bytes()).collect();
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind(vk::PipelineBindPoint::COMPUTE, layout, set_layout, &mut writes)?;
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, width.div_ceil(8), height.div_ceil(8), 1);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        let Some(screen) = self.surfaces[index].screen.as_mut() else { unreachable!("made above") };
        screen.batch = batch;
        screen.current = true;
        Ok(())
    }

    fn upright_image(&mut self, index: usize, twin: bool) -> Result<(), String> {
        self.mark(Work::Capture, false);
        let (width, height) = (scaled(self.surfaces[index].height, self.scale2), scaled(self.surfaces[index].width, self.scale2));
        let made = match twin {
            true => self.surfaces[index].twin_upright.is_some(),
            false => self.surfaces[index].upright.is_some(),
        };
        if !made {
            let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
            self.end_rendering_to_use(&[index]);
            let image = self.image(width, height, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            let upright = Some(Upright { image, batch: 0, current: false });
            match twin {
                true => self.surfaces[index].twin_upright = upright,
                false => self.surfaces[index].upright = upright,
            }
        }
        let Compute { layout, set_layout, pipeline, .. } = self.helper(Helper::UprightImage)?;
        self.end_rendering_to_use(&[index]);
        self.barrier();
        let batch = self.batch;
        let from = self.surface_view(index, twin);
        let surface = &mut self.surfaces[index];
        let upright = match twin {
            true => surface.twin_upright.as_mut(),
            false => surface.upright.as_mut(),
        };
        let Some(upright) = upright else { unreachable!("made above") };
        upright.batch = batch;
        upright.current = true;
        let source = [vk::DescriptorImageInfo::default().image_view(from).image_layout(vk::ImageLayout::GENERAL)];
        let target = [vk::DescriptorImageInfo::default().image_view(upright.image.view).image_layout(vk::ImageLayout::GENERAL)];
        let mut writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&source),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&target),
        ];
        let constants: Vec<u8> = [width as i32, height as i32].iter().flat_map(|c| c.to_le_bytes()).collect();
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind(vk::PipelineBindPoint::COMPUTE, layout, set_layout, &mut writes)?;
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, width.div_ceil(8), height.div_ceil(8), 1);
        }
        Ok(())
    }

    pub(crate) fn direct(&self) -> bool {
        self.direct
    }

    pub(crate) fn upright_pixels(&mut self, screen: ScreenRef, twin: bool) -> Result<(Vec<u8>, u32), String> {
        let (row_pixels, rows) = screen.size;
        let index = self.surfaces.iter().position(|s| s.addr == screen.addr && s.width == row_pixels && s.height == rows).ok_or("no surface")?;
        let upright = match twin {
            true => self.surfaces[index].twin_upright.as_ref().filter(|upright| upright.batch == screen.batch),
            false => self.surfaces[index].upright.as_ref(),
        };
        let image = upright.ok_or("nothing upright")?.image.image;
        let (width, height) = (scaled(rows, self.scale2), scaled(row_pixels, self.scale2));
        let buffer = self.buffer(u64::from(width * height * 4), vk::BufferUsageFlags::TRANSFER_DST, true)?;
        self.begin()?;
        self.end_rendering();
        self.unfenced = true;
        self.barrier();
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width, height, depth: 1 });
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        unsafe {
            self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, buffer.buffer, &[region]);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        self.submit()?;
        self.wait()?;
        unsafe {
            if buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                hitch::measure(Part::Mapping, || self.device.invalidate_mapped_memory_ranges(&range)).map_err(vk_error("invalidate memory"))?;
            }
            let pixels = std::slice::from_raw_parts(buffer.mapped, (width * height * 4) as usize).to_vec();
            self.device.destroy_buffer(buffer.buffer, None);
            self.device.free_memory(buffer.memory, None);
            Ok((pixels, width))
        }
    }

    pub(crate) fn screen_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        self.upright_screen(screen, false)
    }

    pub(crate) fn upright_picture(&mut self, screen: ScreenRef, between: bool) -> Option<Picture> {
        let (pixels, _) = self.upright_pixels(screen, between).ok()?;
        Some((crop(Arc::new(pixels), screen, self.scale2), self.scale2))
    }

    pub(crate) fn film(&mut self, at: u64, screens: [Result<crate::GpuScreen, crate::FilmedScreen>; 2]) -> Result<Option<crate::Filmed>, String> {
        let done = self.filmed()?;
        self.begin()?;
        self.end_rendering();
        if self.films.is_none() {
            let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED;
            let small = self.image(FILM_SIZES[0].0, FILM_SIZES[0].1, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            self.films = Some(Films { small, waiting: Vec::new() });
        }
        let Some(mut films) = self.films.take() else { return Ok(done) };
        let recorded = self.record_film(&mut films, at, screens);
        self.films = Some(films);
        recorded.map(|()| done)
    }

    fn record_film(&mut self, films: &mut Films, at: u64, screens: [Result<crate::GpuScreen, crate::FilmedScreen>; 2]) -> Result<(), String> {
        let second = u64::from(FILM_SIZES[0].0 * FILM_SIZES[0].1 * 4);
        let free = match films.waiting.iter().position(|film| film.at.is_none()) {
            Some(free) => free,
            None if films.waiting.len() == FILMS => return Ok(()),
            None => {
                let buffer = self.buffer(second + u64::from(FILM_SIZES[1].0 * FILM_SIZES[1].1 * 4), vk::BufferUsageFlags::TRANSFER_DST, true)?;
                films.waiting.push(Film { buffer, batch: 0, at: None, screens: [Ok((0, 0)), Ok((0, 0))] });
                films.waiting.len() - 1
            }
        };
        let film = &mut films.waiting[free];
        (film.at, film.batch) = (Some(at), self.batch);
        let color = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        for (index, screen) in screens.into_iter().enumerate() {
            film.screens[index] = screen.map(|screen| {
                let (most, [x, y, width, height]) = (FILM_SIZES[index], screen.rect);
                let (mut image, mut from, mut size) = (screen.image, (x as i32, y as i32), (width, height));
                self.unfenced = true;
                self.barrier();
                self.unfenced = true;
                if width > most.0 || height > most.1 {
                    let corner = |x: u32, y: u32, z: i32| vk::Offset3D { x: x as i32, y: y as i32, z };
                    let blit = [vk::ImageBlit::default()
                        .src_subresource(color)
                        .src_offsets([corner(x, y, 0), corner(x + width, y + height, 1)])
                        .dst_subresource(color)
                        .dst_offsets([corner(0, 0, 0), corner(most.0, most.1, 1)])];
                    let general = vk::ImageLayout::GENERAL;
                    unsafe { self.device.cmd_blit_image(self.commands, image, general, films.small.image, general, &blit, vk::Filter::LINEAR) };
                    self.barrier();
                    self.unfenced = true;
                    (image, from, size) = (films.small.image, (0, 0), most);
                }
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(second * index as u64)
                    .image_subresource(color)
                    .image_offset(vk::Offset3D { x: from.0, y: from.1, z: 0 })
                    .image_extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 });
                unsafe { self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, film.buffer.buffer, &[region]) };
                size
            });
        }
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host)) };
        Ok(())
    }

    fn filmed(&mut self) -> Result<Option<crate::Filmed>, String> {
        let oldest = |films: &Films| films.waiting.iter().enumerate().filter_map(|(i, film)| Some((film.at?, i, film.batch))).min();
        let Some((at, index, batch)) = self.films.as_ref().and_then(oldest) else { return Ok(None) };
        if batch == self.batch {
            self.submit()?;
        }
        self.retire_finished()?;
        if self.in_flight.front().is_some_and(|frame| frame.pending.is_some_and(|pending| pending <= batch)) {
            return Ok(None);
        }
        let Some(film) = self.films.as_mut().map(|films| &mut films.waiting[index]) else { return Ok(None) };
        film.at = None;
        if film.buffer.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(film.buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
            unsafe { hitch::measure(Part::Mapping, || self.device.invalidate_mapped_memory_ranges(&range)) }.map_err(vk_error("invalidate memory"))?;
        }
        let mut start = 0;
        let screens = [0, 1].map(|index| {
            let from = start;
            start += (FILM_SIZES[index].0 * FILM_SIZES[index].1 * 4) as usize;
            match std::mem::replace(&mut film.screens[index], Ok((0, 0))) {
                Ok((width, height)) => {
                    let pixels = unsafe { std::slice::from_raw_parts(film.buffer.mapped.add(from), (width * height * 4) as usize) };
                    (Arc::new(pixels.to_vec()), width, height)
                }
                Err(given) => given,
            }
        });
        Ok(Some((at, screens)))
    }

    pub(crate) fn film_end(&mut self) -> Result<(), String> {
        let Some(films) = &self.films else { return Ok(()) };
        if let Some(last) = films.waiting.iter().map(|film| film.batch).max() {
            self.wait_for(last)?;
        }
        self.drop_films();
        Ok(())
    }

    fn drop_films(&mut self) {
        if let Some(films) = self.films.take() {
            self.destroy_image(&films.small);
            for film in &films.waiting {
                self.destroy_buffer(&film.buffer);
            }
        }
    }

    pub(crate) fn between_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        self.upright_screen(screen, true)
    }

    fn upright_screen(&mut self, screen: ScreenRef, twin: bool) -> Result<Option<crate::GpuScreen>, String> {
        if !self.direct {
            return Ok(None);
        }
        let (row_pixels, rows) = screen.size;
        let found = self.surfaces.iter().position(|s| {
            s.addr == screen.addr && s.width == row_pixels && s.height == rows && s.kind == Kind::Color(screen.format) && !s.tiled
        });
        let Some(index) = found else { return Ok(None) };
        let upright = match twin {
            true => self.surfaces[index].twin_upright.as_ref(),
            false => self.surfaces[index].upright.as_ref(),
        };
        let Some(upright) = upright.filter(|upright| upright.batch == screen.batch) else {
            return Ok(None);
        };
        let (view, image) = (upright.image.view, upright.image.image);
        if screen.batch >= self.batch {
            self.submit()?;
        }
        let scale = { let scale2 = self.scale2; move |size: u32| scaled(size, scale2) };
        let (first, count) = screen.rows;
        let (width, height) = (scale(rows) as f32, scale(row_pixels) as f32);
        let (left, right) = (scale(first) as f32, scale(first + count) as f32);
        let (top, bottom) = (scale(row_pixels - screen.columns) as f32, scale(row_pixels) as f32);
        Ok(Some(crate::GpuScreen {
            view,
            image,
            rect: [scale(first), scale(row_pixels - screen.columns), scale(first + count) - scale(first), scale(row_pixels) - scale(row_pixels - screen.columns)],
            batch: screen.batch,
            area: [left / width, top / height, (right - left) / width, (bottom - top) / height],
            bounds: [(left + 0.5) / width, (top + 0.5) / height, (right - 0.5) / width, (bottom - 0.5) / height],
        }))
    }

    pub(crate) fn screen(&mut self, addr: u32, (width, height): (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        let row_bytes = stride * Kind::Color(format).bytes();
        let holding = self.surfaces.iter().enumerate().filter(|(_, s)| {
            s.kind == Kind::Color(format)
                && !s.tiled
                && s.width == stride
                && stride >= width
                && addr >= s.addr
                && (addr - s.addr).is_multiple_of(row_bytes)
                && (addr - s.addr) / row_bytes + height <= s.height
        });
        let found = shown_from(holding, addr, height, guest)?;
        let s = &mut self.surfaces[found];
        let first = (addr - s.addr) / row_bytes;
        let (surface, size) = (s.addr, (s.width, s.height));
        let batch = match &mut s.upright {
            Some(upright) => upright.current.then_some(upright.batch)?,
            None => {
                let screen = s.screen.as_mut().filter(|screen| screen.current)?;
                screen.watched = true;
                screen.batch
            }
        };
        Some(ScreenRef { addr: surface, size, format, batch, rows: (first, height), columns: width })
    }

    pub(crate) fn picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        if self.direct {
            return match crate::raster::late_screens() {
                true => self.native_picture(screen),
                false => Ok(None),
            };
        }
        let (width, height) = screen.size;
        let find = |surfaces: &[Surface]| {
            surfaces.iter().position(|s| {
                s.addr == screen.addr && s.width == width && s.height == height && s.kind == Kind::Color(screen.format) && !s.tiled
            })
        };
        let picture = |surfaces: &[Surface], index: usize| {
            let capture = surfaces[index].screen.as_ref()?;
            capture.pictures.iter().find(|(batch, _)| *batch == screen.batch).map(|(_, image)| image.clone())
        };
        let Some(index) = find(&self.surfaces) else { return Ok(None) };
        let scale2 = self.scale2;
        let crop = |image: Arc<Vec<u8>>| Some((crop(image, screen, scale2), scale2));
        if let Some(image) = picture(&self.surfaces, index) {
            return Ok(crop(image));
        }
        if self.surfaces[index].screen.as_ref().is_none_or(|capture| capture.batch != screen.batch) {
            return Ok(None);
        }
        let t = std::time::Instant::now();
        let done = self.wait_for(screen.batch);
        note_caller(Caller::Picture, t);
        done?;
        if let Some(image) = picture(&self.surfaces, index) {
            return Ok(crop(image));
        }
        self.read_picture(index)?;
        Ok(picture(&self.surfaces, index).and_then(crop))
    }

    fn native_picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        let found = self.surfaces.iter().position(|s| {
            s.addr == screen.addr && (s.width, s.height) == screen.size && s.kind == Kind::Color(screen.format) && !s.tiled
        });
        let current = |s: &Surface| s.captured().is_some_and(|capture| capture.batch == screen.batch);
        let shown = |s: &Surface| s.dirty.is_some() && s.upright.as_ref().is_some_and(|upright| upright.current && upright.batch == screen.batch);
        let mut batch = screen.batch;
        if let Some(index) = found.filter(|&i| self.lean() && self.surfaces[i].captured().is_none() && shown(&self.surfaces[i])) {
            self.begin()?;
            self.capture(index)?;
            batch = self.batch;
        }
        let Some(index) = found.filter(|&i| batch != screen.batch || current(&self.surfaces[i])) else { return Ok(None) };
        let t = std::time::Instant::now();
        let done = self.wait_for(batch);
        note_caller(Caller::Picture, t);
        done?;
        let Some(capture) = self.surfaces[index].captured() else { return Ok(None) };
        let buffer = &capture.buffer;
        if buffer.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
            unsafe { hitch::measure(Part::Mapping, || self.device.invalidate_mapped_memory_ranges(&range)) }.map_err(vk_error("invalidate memory"))?;
        }
        let (row_pixels, rows) = screen.size;
        let data = unsafe { std::slice::from_raw_parts(buffer.mapped, (row_pixels * rows * 4) as usize) };
        Ok(Some((crop(Arc::new(upright_native(data, screen.size)), screen, 2), 2)))
    }

    fn read_picture(&mut self, index: usize) -> Result<(), String> {
        let Some(capture) = self.surfaces[index].screen.as_mut() else { return Ok(()) };
        let buffer = &capture.buffer;
        if buffer.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
            unsafe { hitch::measure(Part::Mapping, || self.device.invalidate_mapped_memory_ranges(&range)) }.map_err(vk_error("invalidate memory"))?;
        }
        let data = unsafe { std::slice::from_raw_parts(buffer.mapped, buffer.size as usize) };
        capture.pictures.push_back((capture.batch, Arc::new(data.to_vec())));
        while capture.pictures.len() > 2 {
            capture.pictures.pop_front();
        }
        Ok(())
    }

    fn transfer_helper(&self) -> Helper {
        if between_whole_scales(self.scale2) { Helper::HalfStepTransfer } else { Helper::Transfer }
    }

    fn helper(&mut self, helper: Helper) -> Result<Compute, String> {
        if self.helpers[helper as usize].is_none() {
            self.collect();
            if self.helpers[helper as usize].is_none() && self.compiler.wait_if_building(PipelineWork::Compute(helper)) {
                self.collect();
            }
        }
        if let Some(made) = self.helpers[helper as usize] {
            return Ok(made);
        }
        let started = std::time::Instant::now();
        let made = hitch::measure(Part::Pipeline, || helper.make(&self.device, self.pipeline_cache, self.pushes));
        self.note_waited(0, started);
        let made = made?;
        self.helpers[helper as usize] = Some(made);
        Ok(made)
    }

    fn sets_fit(&mut self) -> bool {
        let more = self.held.len() + self.steps.len() + self.twin_draws.len() + SPARE_SETS;
        self.pushes || self.sets.room(more, || set_pool(&self.device))
    }

    fn bind(&mut self, point: vk::PipelineBindPoint, layout: vk::PipelineLayout, set_layout: vk::DescriptorSetLayout, writes: &mut [vk::WriteDescriptorSet]) -> Result<(), String> {
        if point == vk::PipelineBindPoint::COMPUTE {
            self.pushed = [None; BINDINGS];
        }
        if self.pushes {
            unsafe { self.push.cmd_push_descriptor_set(self.commands, point, layout, 0, writes) };
            return Ok(());
        }
        let pool = self.sets.next(|| set_pool(&self.device))?;
        let layouts = [set_layout];
        let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts);
        let mut set = vk::DescriptorSet::null();
        // SAFETY: the pool is reset only once the GPU is done with it
        unsafe {
            (self.device.fp_v1_0().allocate_descriptor_sets)(self.device.handle(), &info, &mut set)
                .result()
                .map_err(vk_error("allocate a descriptor set"))?;
            for write in writes.iter_mut() {
                write.dst_set = set;
            }
            self.device.update_descriptor_sets(writes, &[]);
            self.device.cmd_bind_descriptor_sets(self.commands, point, layout, 0, &[set], &[]);
        }
        Ok(())
    }

    fn compute(&self, spirv: &[u8], bindings: &[vk::DescriptorType], push: u32) -> Result<Compute, String> {
        make_compute(&self.device, self.pipeline_cache, self.pushes, spirv, bindings, push)
    }

    fn samples(&mut self, size: u64) -> Result<vk::Buffer, String> {
        if let Some(samples) = self.samples.as_ref().filter(|samples| samples.size >= size) {
            return Ok(samples.buffer);
        }
        self.submit()?;
        self.wait()?;
        self.begin()?;
        if let Some(old) = self.samples.take() {
            unsafe {
                self.device.destroy_buffer(old.buffer, None);
                self.device.free_memory(old.memory, None);
            }
        }
        let size = size.next_power_of_two();
        unsafe {
            let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
            let buffer = hitch::measure(Part::Buffer, || self.device.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE), None))
                .map_err(vk_error("create a buffer"))?;
            let requirements = self.device.get_buffer_memory_requirements(buffer);
            let (memory, _) = self.allocate(requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            self.device.bind_buffer_memory(buffer, memory, 0).map_err(vk_error("bind buffer memory"))?;
            self.samples = Some(Local { buffer, memory, size });
            Ok(buffer)
        }
    }

    fn submit(&mut self) -> Result<(), String> {
        let _timed = crate::timed(4);
        if !self.recording {
            return Ok(());
        }
        self.end_rendering_to_use(&[]);
        self.mark(Work::Other, true);
        if let Some(&pool) = self.timing.as_ref().and_then(|timing| timing.statistics.as_ref()?.get(&self.commands)) {
            unsafe { self.device.cmd_end_query(self.commands, pool, 0) };
        }
        self.retire_finished()?;
        if self.free.is_empty() {
            let t = std::time::Instant::now();
            let done = self.block(Wait::Room);
            note_caller(Caller::Room, t);
            done?;
        }
        unsafe {
            if let Some(&pool) = self.batch_times.as_ref().and_then(|times| times.pools.get(&self.commands)) {
                self.device.cmd_write_timestamp2(self.commands, vk::PipelineStageFlags2::ALL_COMMANDS, pool, 1);
            }
            self.device.end_command_buffer(self.commands).map_err(vk_error("end a command buffer"))?;
            let buffers = [self.commands];
            let submit = [vk::SubmitInfo::default().command_buffers(&buffers)];
            self.device.queue_submit(self.queue, &submit, self.fence).map_err(vk_error("submit"))?;
        }
        self.recording = false;
        let next = self.free.pop().expect("a frame was freed above");
        let submitted = Frame {
            commands: std::mem::replace(&mut self.commands, next.commands),
            fence: std::mem::replace(&mut self.fence, next.fence),
            ring: std::mem::replace(&mut self.ring, next.ring),
            sets: std::mem::replace(&mut self.sets, next.sets),
            pending: Some(self.batch),
        };
        self.in_flight.push_back(submitted);
        for surface in &mut self.surfaces {
            surface.checked = false;
        }
        self.used = 0;
        self.tables = None;
        self.copied_tables.clear();
        self.programs.clear();
        self.uniforms.at = None;
        self.shading.at = None;
        self.batch += 1;
        self.let_go_of_replaced_textures();

        let batch = self.batch;
        let stale: Vec<usize> = self.textures.iter().filter(|(_, t)| batch - t.used > 600).map(|(&k, _)| k).collect();
        let now = going(stale.len(), LET_GO);
        let mut room = LET_GO.saturating_sub(now);
        for key in stale.into_iter().take(now) {
            if let Some(texture) = self.textures.remove(&key) {
                self.destroy_image(&texture.image);
            }
        }
        for twin in [false, true] {
            let stale: Vec<DrawnTexture> = self.copies(twin).iter().filter(|(_, c)| batch - c.used > 600).map(|(&k, _)| k).collect();
            let now = going(stale.len(), room);
            room = room.saturating_sub(now);
            for key in stale.into_iter().take(now) {
                if let Some(copy) = self.copies(twin).remove(&key) {
                    self.destroy_image(&copy.image);
                }
            }
        }
        self.let_go_of_pictures();
        Ok(())
    }

    fn let_go_of_replaced_textures(&mut self) {
        if self.batch % 4 != 0 {
            return;
        }
        let oldest = self.in_flight.front().and_then(|frame| frame.pending).unwrap_or(self.batch);
        let gone = self.textures.iter().filter(|(_, t)| t.used < oldest && Arc::strong_count(&t._texels) == 1);
        let gone: Vec<usize> = gone.map(|(&key, _)| key).take(16).collect();
        for key in gone {
            if let Some(texture) = self.textures.remove(&key) {
                crate::tally(3, 1);
                self.destroy_image(&texture.image);
            }
        }
    }

    fn crowded(&self) -> bool {
        self.replaced_bytes > self.replaced_budget / 8 * 7 || self.replaced.len() > self.replaced_most / 8 * 7
    }

    fn let_go_of_pictures(&mut self) {
        let batch = self.batch;
        self.waiting.retain(|_, (material, asked)| {
            let wanted = batch - *asked <= WAITING_IDLE;
            if !wanted {
                material.release();
            }
            wanted
        });
        let idle: Vec<u64> = self.copying.iter().filter(|(_, copy)| batch - copy.used > WAITING_IDLE && copy.done.load(Ordering::Acquire)).map(|(&hash, _)| hash).collect();
        for hash in idle {
            if let Some(copy) = self.copying.remove(&hash) {
                self.keep_staging(copy.staging);
            }
        }
        let outgrown: Vec<u64> = self.outgrown.iter().copied().filter(|hash| self.replaced.get(hash).is_none_or(|replaced| batch - replaced.used > REPLACED_IDLE)).take(LET_GO).collect();
        for hash in outgrown {
            self.outgrown.remove(&hash);
            self.drop_replaced(hash);
        }
        let upscaled_budget = self.upscaled_budget.min(self.replaced_budget / 2);
        if !self.crowded() && self.upscaled_bytes <= upscaled_budget / 8 * 7 {
            return;
        }
        let mut idle: Vec<(bool, u64, u64)> = self
            .replaced
            .iter()
            .filter(|(_, replaced)| batch - replaced.used > REPLACED_IDLE)
            .map(|(&hash, replaced)| (!replaced.upscaled, replaced.used, hash))
            .collect();
        idle.sort_unstable();
        for (picture, _, hash) in idle.into_iter().take(LET_GO) {
            let roomy = self.replaced_bytes <= self.replaced_budget / 4 * 3 && self.replaced.len() <= self.replaced_most / 4 * 3;
            if roomy && (picture || self.upscaled_bytes <= upscaled_budget / 4 * 3) {
                break;
            }
            self.drop_replaced(hash);
        }
    }

    fn drop_replaced(&mut self, hash: u64) {
        if let Some(replaced) = self.replaced.remove(&hash) {
            self.destroy_image(&replaced.image);
            self.replaced_bytes -= replaced.bytes;
            self.upscaled_bytes -= if replaced.upscaled { replaced.bytes } else { 0 };
        }
    }

    fn wait(&mut self) -> Result<(), String> {
        while !self.in_flight.is_empty() {
            self.block(Wait::Done)?;
        }
        Ok(())
    }

    fn wait_for(&mut self, batch: u64) -> Result<(), String> {
        if batch == self.batch {
            self.submit()?;
        }
        while self.in_flight.front().is_some_and(|frame| frame.pending.is_some_and(|pending| pending <= batch)) {
            self.block(Wait::Done)?;
        }
        Ok(())
    }

    fn block(&mut self, why: Wait) -> Result<(), String> {
        let start = self.timing.is_some().then(std::time::Instant::now);
        self.retire_oldest()?;
        if let (Some(start), Some(timing)) = (start, self.timing.as_mut()) {
            let waited = &mut timing.waited[why as usize];
            waited.0 += start.elapsed().as_secs_f64() * 1e3;
            waited.1 += 1;
        }
        Ok(())
    }

    fn retire_finished(&mut self) -> Result<(), String> {
        while let Some(frame) = self.in_flight.front() {
            let done = unsafe { self.device.get_fence_status(frame.fence) }.map_err(vk_error("ask the GPU"))?;
            if !done {
                break;
            }
            self.retire_oldest()?;
        }
        Ok(())
    }

    fn retire_oldest(&mut self) -> Result<(), String> {
        let Some(mut frame) = self.in_flight.pop_front() else { return Ok(()) };
        unsafe {
            let start = std::time::Instant::now();
            GPU_WAITING.store(true, Ordering::Relaxed);
            let waited = self.device.wait_for_fences(&[frame.fence], true, u64::MAX);
            hitch::record(Part::RasterFence, start.elapsed());
            GPU_WAITING.store(false, Ordering::Relaxed);
            note_wait(&FENCE_WAITS, start);
            waited.map_err(vk_error("wait for the GPU"))?;
            self.device.reset_fences(&[frame.fence]).map_err(vk_error("reset a fence"))?;
            self.device
                .reset_command_buffer(frame.commands, vk::CommandBufferResetFlags::empty())
                .map_err(vk_error("reset a command buffer"))?;
            for &pool in frame.sets.recycle() {
                self.device.reset_descriptor_pool(pool, vk::DescriptorPoolResetFlags::empty()).map_err(vk_error("reset a descriptor pool"))?;
            }
        }
        let batch = frame.pending.take();
        self.add_batch_time(frame.commands);
        self.add_times(frame.commands)?;
        self.free.push(frame);
        if let Some(batch) = batch {
            let (done, waiting) = std::mem::take(&mut self.staged).into_iter().partition(|&(staged, _)| staged <= batch);
            self.staged = waiting;
            for (_, buffer) in done {
                self.keep_staging(buffer);
            }
        }
        for index in 0..self.surfaces.len() {
            let finished = self.surfaces[index].screen.as_ref().is_some_and(|capture| capture.watched && Some(capture.batch) == batch);
            if finished {
                self.read_picture(index)?;
            }
        }
        Ok(())
    }

    fn note_read(&mut self, read: &[usize]) {
        for &index in read {
            self.surfaces[index].read_back = true;
        }
    }

    fn write_back<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        let _frame = crate::timed(7);
        crate::count(6, 1);
        let start = std::time::Instant::now();
        let result = self.write_back_inner(memory, dirty);
        note_wait(&READBACKS, start);
        result
    }

    fn write_back_inner<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        self.mark(Work::Download, false);
        let (captured, others): (Vec<usize>, Vec<usize>) =
            dirty.into_iter().partition(|&i| self.surfaces[i].captured().is_some());
        if !others.is_empty() {
            self.run(memory, others)?;
        }
        for i in captured {
            let Some(capture) = self.surfaces[i].captured() else { continue };
            let batch = capture.batch;
            let age = self.batch.saturating_sub(batch);
            let waiting = qa_clock();
            self.wait_for(batch)?;
            let waited = waiting.map(|since| since.elapsed());
            let storing = qa_clock();
            let Some(capture) = self.surfaces[i].captured() else { continue };
            let buffer = &capture.buffer;
            if buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                unsafe { hitch::measure(Part::Mapping, || self.device.invalidate_mapped_memory_ranges(&range)) }.map_err(vk_error("invalidate memory"))?;
            }
            let data = unsafe { std::slice::from_raw_parts(buffer.mapped, buffer.size as usize) };
            self.store(memory, i, data);
            if let (Some(waited), Some(storing)) = (waited, storing) {
                qa_readback(format_args!(
                    "captured wait_ms={:.2} store_ms={:.2} batches_old={age}",
                    waited.as_secs_f32() * 1000.0,
                    storing.elapsed().as_secs_f32() * 1000.0
                ));
            }
        }
        Ok(())
    }

    fn run<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        self.begin()?;
        self.end_rendering_to_use(&dirty);

        let total: u64 = dirty.iter().map(|&i| self.readback_size(&self.surfaces[i])).sum();
        if total > self.readback.as_ref().map_or(0, |b| b.size) {
            if let Some(old) = self.readback.take() {
                unsafe {
                    self.device.destroy_buffer(old.buffer, None);
                    self.device.free_memory(old.memory, None);
                }
            }
            self.readback = Some(self.buffer(total.next_power_of_two(), vk::BufferUsageFlags::TRANSFER_DST, true)?);
        }

        let readback = self.readback.as_ref().map_or(vk::Buffer::null(), |b| b.buffer);
        let offsets = self.record_readback(&dirty, readback);

        let waiting = qa_clock();
        self.submit()?;
        self.wait()?;
        let waited = waiting.map(|since| since.elapsed());
        let storing = qa_clock();
        let Some(readback) = self.readback.as_ref() else { return Ok(()) };
        if readback.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(readback.memory).offset(0).size(vk::WHOLE_SIZE)];
            unsafe { hitch::measure(Part::Mapping, || self.device.invalidate_mapped_memory_ranges(&range)) }.map_err(vk_error("invalidate memory"))?;
        }
        let mapped = readback.mapped;
        for (&i, &offset) in dirty.iter().zip(&offsets) {
            let data = unsafe { std::slice::from_raw_parts(mapped.add(offset as usize), self.readback_size(&self.surfaces[i]) as usize) };
            match self.readback_scale2(&self.surfaces[i]) {
                2 => self.store(memory, i, data),
                scale2 => {
                    let (width, height) = (self.surfaces[i].width, self.surfaces[i].height);
                    let data = scale_down_depth(data, width, height, scale2);
                    self.store(memory, i, &data);
                }
            }
        }
        if let (Some(waited), Some(storing)) = (waited, storing) {
            qa_readback(format_args!(
                "run wait_ms={:.2} store_ms={:.2} bytes={total}",
                waited.as_secs_f32() * 1000.0,
                storing.elapsed().as_secs_f32() * 1000.0
            ));
        }
        Ok(())
    }

    fn readback_scale2(&self, s: &Surface) -> u32 {
        if s.native.is_none() && matches!(s.kind, Kind::Depth(_)) { self.scale2 } else { 2 }
    }

    fn readback_size(&self, s: &Surface) -> u64 {
        let scale2 = self.readback_scale2(s);
        let pixels = (scaled(s.width, scale2) * scaled(s.height, scale2)) as u64;
        match s.kind {
            Kind::Color(_) => pixels * 4,
            Kind::Depth(_) => pixels * 5,
        }
    }

    fn record_readback(&mut self, dirty: &[usize], readback: vk::Buffer) -> Vec<u64> {
        let mut offsets = Vec::with_capacity(dirty.len());
        self.barrier();
        if self.scale2 != 2 {
            for &i in dirty {
                self.blit(i, false);
            }
            self.barrier();
        }
        let mut offset = 0;
        self.unfenced = true;
        for &i in dirty {
            let s = &self.surfaces[i];
            let scale2 = self.readback_scale2(s);
            let extent = vk::Extent3D { width: scaled(s.width, scale2), height: scaled(s.height, scale2), depth: 1 };
            let region = |at: u64, aspect: vk::ImageAspectFlags| {
                vk::BufferImageCopy::default()
                    .buffer_offset(at)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                    .image_extent(extent)
            };
            let pixels = (extent.width * extent.height) as u64;
            let regions: Vec<_> = match s.kind {
                Kind::Color(_) => vec![region(offset, vk::ImageAspectFlags::COLOR)],
                Kind::Depth(_) => vec![
                    region(offset, vk::ImageAspectFlags::DEPTH),
                    region(offset + pixels * 4, vk::ImageAspectFlags::STENCIL),
                ],
            };
            let image = s.native.as_ref().unwrap_or(&s.image).image;
            unsafe { self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, readback, &regions) };
            offsets.push(offset);
            offset += self.readback_size(s);
        }
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host)) };

        offsets
    }

    fn store<M: GpuMemory>(&mut self, memory: &mut M, index: usize, data: &[u8]) {
        self.surfaces[index].shadow();
        let s = &self.surfaces[index];
        let (width, height, kind, tiled) = (s.width, s.height, s.kind, s.tiled);
        let (first, last) = s.dirty.unwrap_or((0, height));
        let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
        let mut bytes = encode(floats, kind, tiled, width, height, (first, last), data);
        let row = s.row_bytes() as usize;
        let addr = s.addr;
        let rows = first as usize * row..last as usize * row;
        let drawn = bytes[rows.clone()].to_vec();
        let was = (s.shadow.len() == bytes.len()).then(|| &s.shadow[rows.clone()]);
        let stale = stale_in(s.stale, &rows);
        if was.is_some() || stale.is_some() {
            let mut now = vec![0u8; rows.len()];
            memory.read(addr + rows.start as u32, &mut now);
            merge(&mut bytes[rows.clone()], &now, was, stale);
        }
        memory.write(addr + rows.start as u32, &bytes[rows.clone()]);
        let surface = &mut self.surfaces[index];
        if surface.shadow.len() == bytes.len() {
            surface.shadow[rows].copy_from_slice(&drawn);
        } else {
            memory.read(addr, &mut bytes);
            surface.shadow = bytes;
        }
        surface.dirty = None;
        surface.guarded = None;
        surface.write_guarded = None;
        surface.cleared = None;
        if surface.stale.take().is_some() {
            surface.shadow.clear();
            surface.pixel = None;
            surface.watch = None;
            surface.checked = false;
        }
    }
}

fn encode(floats: bool, kind: Kind, tiled: bool, width: u32, height: u32, (first, last): (u32, u32), data: &[u8]) -> Vec<u8> {
    let pixels = (width * height) as usize;
    let mut bytes = vec![0u8; pixels * kind.bytes() as usize];
    match kind {
        Kind::Color(format) => encode_color(format, tiled, (width, height), (first, last), data, &mut bytes),
        Kind::Depth(sample) => {
            let (depths, stencils) = data.split_at(pixels * 4);
            for y in first..last {
                for x in 0..width {
                    let i = ((height - 1 - y) * width + x) as usize;
                    let word = u32::from_le_bytes(depths[i * 4..i * 4 + 4].try_into().unwrap());
                    let d24 = if floats { d24_from_float(f32::from_bits(word)) } else { word & 0xFF_FFFF };
                    let out = morton_offset(x, y, width, sample) as usize;
                    match sample {
                        2 => {
                            let d16 = ((d24 as u64 * 0xFFFF + 0x7F_FFFF) / 0xFF_FFFF) as u16;
                            bytes[out..out + 2].copy_from_slice(&d16.to_le_bytes());
                        }
                        3 => bytes[out..out + 3].copy_from_slice(&d24.to_le_bytes()[..3]),
                        _ => {
                            let word = d24 | (stencils[i] as u32) << 24;
                            bytes[out..out + 4].copy_from_slice(&word.to_le_bytes());
                        }
                    }
                }
            }
        }
    }
    bytes
}

fn encode_color(format: ColorFormat, tiled: bool, size: (u32, u32), rows: (u32, u32), data: &[u8], bytes: &mut [u8]) {
    fn put<const BPP: usize>(tiled: bool, (width, height): (u32, u32), (first, last): (u32, u32), data: &[u8], bytes: &mut [u8], encode: impl Fn([u8; 4], &mut [u8])) {
        const TILE_ROW: [usize; 8] = [0, 1, 4, 5, 16, 17, 20, 21];
        for y in first..last {
            let from = ((height - 1 - y) * width) as usize * 4;
            let line = data[from..from + width as usize * 4].as_chunks::<4>().0;
            let whole = if tiled { line.len() / 8 } else { 0 };
            for (tile, eight) in line.as_chunks::<8>().0.iter().take(whole).enumerate() {
                let start = pixel_offset(true, tile as u32 * 8, y, width, BPP as u32);
                let out = &mut bytes[start..start + 22 * BPP];
                for (&rgba, x) in eight.iter().zip(TILE_ROW) {
                    encode(rgba, &mut out[x * BPP..(x + 1) * BPP]);
                }
            }
            for (x, &rgba) in line.iter().enumerate().skip(whole * 8) {
                let out = pixel_offset(tiled, x as u32, y, width, BPP as u32);
                encode(rgba, &mut bytes[out..out + BPP]);
            }
        }
    }
    match format {
        ColorFormat::Rgba8 => put::<4>(tiled, size, rows, data, bytes, |p, o| ColorFormat::Rgba8.encode(p, o)),
        ColorFormat::Rgb8 => put::<3>(tiled, size, rows, data, bytes, |p, o| ColorFormat::Rgb8.encode(p, o)),
        ColorFormat::Rgb565 => put::<2>(tiled, size, rows, data, bytes, |p, o| ColorFormat::Rgb565.encode(p, o)),
        ColorFormat::Rgb5A1 => put::<2>(tiled, size, rows, data, bytes, |p, o| ColorFormat::Rgb5A1.encode(p, o)),
        ColorFormat::Rgba4 => put::<2>(tiled, size, rows, data, bytes, |p, o| ColorFormat::Rgba4.encode(p, o)),
    }
}

fn stale_in(stale: Option<(u32, u32)>, rows: &std::ops::Range<usize>) -> Option<(usize, usize)> {
    let (from, to) = stale?;
    let (from, to) = ((from as usize).max(rows.start), (to as usize).min(rows.end));
    (from < to).then(|| (from - rows.start, to - rows.start))
}

fn merge(drawn: &mut [u8], now: &[u8], was: Option<&[u8]>, stale: Option<(usize, usize)>) {
    if let Some(was) = was {
        for ((out, &held), &was) in drawn.iter_mut().zip(now).zip(was) {
            if held != was {
                *out = held;
            }
        }
    }
    if let Some((from, to)) = stale {
        drawn[from..to].copy_from_slice(&now[from..to]);
    }
}

fn read_drawn(staging: &Staging, floats: bool, drawn: Vec<Drawn>) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let data = staging.wait()?;
    let mut written: Vec<(u32, Vec<u8>)> = Vec::with_capacity(drawn.len());
    for mut s in drawn {
        let row = (s.width * s.kind.bytes()) as usize;
        let rows = s.rows.0 as usize * row..s.rows.1 as usize * row;
        let start = s.addr + rows.start as u32;
        for (addr, bytes) in &written {
            let from = start.max(*addr);
            let to = (start + s.now.len() as u32).min(addr + bytes.len() as u32);
            if from < to {
                s.now[(from - start) as usize..(to - start) as usize].copy_from_slice(&bytes[(from - addr) as usize..(to - addr) as usize]);
            }
        }
        let data = &data[s.at..s.at + s.len];
        let scaled;
        let data = match s.scale2 {
            2 => data,
            scale2 => {
                scaled = scale_down_depth(data, s.width, s.height, scale2);
                &scaled
            }
        };
        let mut bytes = encode(floats, s.kind, s.tiled, s.width, s.height, s.rows, data);
        bytes.truncate(rows.end);
        bytes.drain(..rows.start);
        merge(&mut bytes, &s.now, s.was.as_deref(), s.stale);
        written.push((start, bytes));
    }
    Ok(written)
}

fn widen(guarded: &mut Option<(u32, u32)>, dirty: Option<(u32, u32)>, addr: u32, row: u32) -> Option<(u32, u32)> {
    let (start, end) = dirty?;
    if guarded.is_some_and(|(from, to)| from <= start && end <= to) {
        return None;
    }
    let (start, end) = guarded.map_or((start, end), |(from, to)| (from.min(start), to.max(end)));
    *guarded = Some((start, end));
    Some((addr + start * row, (end - start) * row))
}

pub(crate) fn format_index(format: ColorFormat) -> i32 {
    match format {
        ColorFormat::Rgba8 => 0,
        ColorFormat::Rgb8 => 1,
        ColorFormat::Rgb565 => 2,
        ColorFormat::Rgb5A1 => 3,
        ColorFormat::Rgba4 => 4,
    }
}

fn make_compute(device: &ash::Device, cache: vk::PipelineCache, pushes: bool, spirv: &[u8], bindings: &[vk::DescriptorType], push: u32) -> Result<Compute, String> {
    debug_assert!(bindings.iter().all(|kind| SET_SIZES.iter().any(|&(of, most)| of == *kind && bindings.iter().filter(|b| *b == kind).count() <= most as usize)));
    unsafe {
        let words = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|e| e.to_string())?;
        let shader = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
            .map_err(vk_error("create a shader module"))?;
        let bindings: Vec<_> = bindings
            .iter()
            .enumerate()
            .map(|(binding, &kind)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(binding as u32)
                    .descriptor_type(kind)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        let set_layout = device
            .create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().flags(set_layout_flags(pushes)).bindings(&bindings),
                None,
            )
            .map_err(vk_error("create a descriptor set layout"))?;
        let set_layouts = [set_layout];
        let ranges = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(push)];
        let layout = device
            .create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts).push_constant_ranges(&ranges),
                None,
            )
            .map_err(vk_error("create a pipeline layout"))?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(shader)
            .name(c"main");
        let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        let pipeline = device
            .create_compute_pipelines(cache, &[info], None)
            .map_err(|(_, error)| format!("could not create a pipeline, {error}"))?[0];
        Ok(Compute { shader, set_layout, layout, pipeline })
    }
}

unsafe fn destroy_compute(device: &ash::Device, compute: &Compute) {
    device.destroy_pipeline(compute.pipeline, None);
    device.destroy_pipeline_layout(compute.layout, None);
    device.destroy_descriptor_set_layout(compute.set_layout, None);
    device.destroy_shader_module(compute.shader, None);
}

impl Drop for Hardware {
    fn drop(&mut self) {
        drop(self.image_reserve.take());
        for made in self.compiler.finish() {
            self.take(made);
        }
        unsafe {
            let _ = self.device.device_wait_idle();
            self.drop_occlusion();
            self.drop_films();
            for copy in self.copying.values() {
                while !copy.done.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                self.destroy_buffer(&copy.staging);
            }
            for buffer in &self.spare {
                self.destroy_buffer(buffer);
            }
            if let Some(path) = &self.kept_pipelines {
                save_pipeline_cache(&self.device, self.pipeline_cache, path);
                if let Some(keys) = self.compiler.queue.0.lock().unwrap_or_else(PoisonError::into_inner).keys.take().filter(|keys| !keys.is_empty()) {
                    save_keys(&keys_path(path), &keys);
                }
            }
            self.device.destroy_pipeline_cache(self.pipeline_cache, None);
            for texture in self.textures.values() {
                self.destroy_image(&texture.image);
            }
            for copy in self.copies.values().chain(self.twin_copies.values()) {
                self.destroy_image(&copy.image);
            }
            for replaced in self.replaced.values() {
                self.destroy_image(&replaced.image);
            }
            for (_, buffer) in &self.staged {
                self.destroy_buffer(buffer);
            }
            for surface in &self.surfaces {
                self.destroy_image(&surface.image);
                let uprights = [&surface.upright, &surface.twin_upright].into_iter().flatten().map(|upright| &upright.image);
                for image in [&surface.native, &surface.twin].into_iter().flatten().chain(uprights) {
                    self.destroy_image(image);
                }
            }
            self.destroy_image(&self.blank);
            for block in self.picture_heap.borrow().iter() {
                self.device.free_memory(block.memory, None);
            }
            let captures = self.surfaces.iter().flat_map(|s| [&s.capture, &s.screen]).filter_map(|c| c.as_ref().map(|c| &c.buffer));
            let rings = self.free.iter().chain(&self.in_flight).map(|frame| &frame.ring);
            let buffers = [Some(&self.ring), Some(&self.heap), self.readback.as_ref()].into_iter().flatten().chain(rings);
            for buffer in buffers.chain(captures) {
                self.device.destroy_buffer(buffer.buffer, None);
                self.device.free_memory(buffer.memory, None);
            }
            for compute in self.helpers.iter().flatten() {
                destroy_compute(&self.device, compute);
            }
            if let Some(samples) = &self.samples {
                self.device.destroy_buffer(samples.buffer, None);
                self.device.free_memory(samples.memory, None);
            }
            for &pipeline in self.pipelines.values() {
                self.device.destroy_pipeline(pipeline, None);
            }
            for &sampler in self.samplers.values() {
                self.device.destroy_sampler(sampler, None);
            }
            self.device.destroy_shader_module(self.vertex_shader, None);
            self.device.destroy_shader_module(self.fragment_shader, None);
            self.device.destroy_shader_module(self.depth_fragment_shader, None);
            self.device.destroy_shader_module(self.shade_shader, None);
            for &module in self.modules.values() {
                self.device.destroy_shader_module(module, None);
            }
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_set_layout(self.set_layout, None);
            self.device.destroy_fence(self.fence, None);
            self.sets.destroy(&self.device);
            for frame in self.free.iter().chain(&self.in_flight) {
                self.device.destroy_fence(frame.fence, None);
                frame.sets.destroy(&self.device);
            }
            for &pool in self.batch_times.iter().flat_map(|times| times.pools.values()) {
                self.device.destroy_query_pool(pool, None);
            }
            self.device.destroy_command_pool(self.pool, None);
        }
    }
}

// SAFETY: the mapped pointers belong to buffers only this value uses, and Vulkan handles may move between threads
unsafe impl Send for Hardware {}

fn upright_native(data: &[u8], (row_pixels, rows): (u32, u32)) -> Vec<u8> {
    let (row_pixels, rows) = (row_pixels as usize, rows as usize);
    let mut out = Vec::with_capacity(row_pixels * rows * 4);
    for y in 0..row_pixels {
        for x in 0..rows {
            let at = ((rows - 1 - x) * row_pixels + (row_pixels - 1 - y)) * 4;
            out.extend_from_slice(&data[at..at + 3]);
            out.push(255);
        }
    }
    out
}

fn crop(image: Arc<Vec<u8>>, screen: ScreenRef, scale2: u32) -> Arc<Vec<u8>> {
    let (row_pixels, rows) = screen.size;
    let (first, count) = screen.rows;
    if first == 0 && count == rows && screen.columns == row_pixels {
        return image;
    }
    let scale = |size: u32| scaled(size, scale2) as usize;
    let width = scale(rows);
    let (left, right) = (scale(first), scale(first + count));
    let (top, bottom) = (scale(row_pixels - screen.columns), scale(row_pixels));
    let mut out = Vec::with_capacity((right - left) * (bottom - top) * 4);
    for y in top..bottom {
        out.extend_from_slice(&image[(y * width + left) * 4..(y * width + right) * 4]);
    }
    Arc::new(out)
}

fn logic_op(op: LogicOp) -> vk::LogicOp {
    match op {
        LogicOp::Clear => vk::LogicOp::CLEAR,
        LogicOp::And => vk::LogicOp::AND,
        LogicOp::AndReverse => vk::LogicOp::AND_REVERSE,
        LogicOp::Copy => vk::LogicOp::COPY,
        LogicOp::Set => vk::LogicOp::SET,
        LogicOp::CopyInverted => vk::LogicOp::COPY_INVERTED,
        LogicOp::Noop => vk::LogicOp::NO_OP,
        LogicOp::Invert => vk::LogicOp::INVERT,
        LogicOp::Nand => vk::LogicOp::NAND,
        LogicOp::Or => vk::LogicOp::OR,
        LogicOp::Nor => vk::LogicOp::NOR,
        LogicOp::Xor => vk::LogicOp::XOR,
        LogicOp::Equivalent => vk::LogicOp::EQUIVALENT,
        LogicOp::AndInverted => vk::LogicOp::AND_INVERTED,
        LogicOp::OrReverse => vk::LogicOp::OR_REVERSE,
        LogicOp::OrInverted => vk::LogicOp::OR_INVERTED,
    }
}

fn scale2_for(scale: u32, half_step: bool, depth_blits: bool, max_image_size: u32) -> u32 {
    let most = (max_image_size / 1024).clamp(1, 8);
    if half_step {
        return (scale.min(8) * 2 + 1).clamp(2, most * 2);
    }
    if scale == 0 && depth_blits {
        return 1;
    }
    if scale == 0 {
        log::warn!("0.5x resolution needs a GPU that blits depth buffers, drawing at 1x");
    }
    scale.clamp(1, most) * 2
}

pub(crate) fn scaled(size: u32, scale2: u32) -> u32 {
    size * scale2 / 2
}

fn between_whole_scales(scale2: u32) -> bool {
    scale2 > 2 && !scale2.is_multiple_of(2)
}

fn span(start: u32, end: u32, scale2: u32) -> u32 {
    match scale2 {
        1 => scaled(end - start, scale2),
        _ => scaled(end, scale2) - scaled(start, scale2),
    }
}

fn evenly_scaled_parts(size: u32, scale2: u32) -> impl Iterator<Item = (u32, u32)> + Clone {
    let split = if between_whole_scales(scale2) { size / 2 * 2 } else { size };
    [(0, split), (split, size)].into_iter().filter(|(start, end)| start < end)
}

fn transfer_source_end(t: &Transfer, source_height: u32, row: u32, scale2: u32) -> i32 {
    let halves = |size: u32| (size * scale2) as i32;
    let step = t.scale.1 as i32;
    let cut_off = halves(t.output_height) - 2 * scaled(t.output_height, scale2) as i32;
    if t.flip {
        let rows = t.copy.1 * t.scale.1;
        let first = (halves(source_height - row - rows) + step * cut_off).div_euclid(2);
        return first + scaled(rows, scale2) as i32;
    }
    (halves(source_height - row) - step * cut_off).div_euclid(2)
}

fn scale_up<T: Copy>(texels: &[T], width: u32, height: u32, scale2: u32) -> Vec<T> {
    let texel_under = |pixel: u32| ((2 * pixel + 1) / scale2) as usize;
    let columns: Vec<usize> = (0..scaled(width, scale2)).map(texel_under).collect();
    let mut out = Vec::with_capacity(columns.len() * scaled(height, scale2) as usize);
    for y in 0..scaled(height, scale2) {
        if y > 0 && texel_under(y) == texel_under(y - 1) {
            out.extend_from_within(out.len() - columns.len()..);
            continue;
        }
        let row = &texels[texel_under(y) * width as usize..][..width as usize];
        out.extend(columns.iter().map(|&x| row[x]));
    }
    out
}

fn scale_down_depth(data: &[u8], width: u32, height: u32, scale2: u32) -> Vec<u8> {
    let middle_pixel = |texel: usize| (2 * texel + 1) * scale2 as usize / 4;
    let row = scaled(width, scale2) as usize;
    let (words, stencil) = data.split_at(row * scaled(height, scale2) as usize * 4);
    let (width, height) = (width as usize, height as usize);
    let mut out = vec![0u8; width * height * 5];
    let (out_words, out_stencil) = out.split_at_mut(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let from = middle_pixel(y) * row + middle_pixel(x);
            let to = y * width + x;
            out_words[to * 4..to * 4 + 4].copy_from_slice(&words[from * 4..from * 4 + 4]);
            out_stencil[to] = stencil[from];
        }
    }
    out
}

fn float_depth(d24: u32) -> f32 {
    d24 as f32 / 16_777_215.0
}

fn d24_from_float(depth: f32) -> u32 {
    (depth as f64 * 16_777_215.0 + 0.5).floor().clamp(0.0, 16_777_215.0) as u32
}

fn renders_on(instance: &ash::Instance, device: vk::PhysicalDevice) -> bool {
    let (properties, features, extensions) = unsafe {
        (
            instance.get_physical_device_properties(device),
            instance.get_physical_device_features(device),
            instance.enumerate_device_extension_properties(device).unwrap_or_default(),
        )
    };
    let push = extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::khr::push_descriptor::NAME));
    properties.api_version >= vk::API_VERSION_1_3
        && features.depth_clamp == vk::TRUE
        && depth_format(instance, device).is_some()
        && push
}

fn depth_format(instance: &ash::Instance, device: vk::PhysicalDevice) -> Option<vk::Format> {
    let draws_into = |format| {
        let features = unsafe { instance.get_physical_device_format_properties(device, format) }.optimal_tiling_features;
        features.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
    };
    let mut formats = [DEPTH_FORMAT, FLOAT_DEPTH_FORMAT];
    if crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_FLOAT_DEPTH").is_some(), |options| options.float_depth) {
        formats.reverse();
    }
    formats.into_iter().find(|&format| draws_into(format))
}

pub(crate) fn can_render(instance: &ash::Instance, device: vk::PhysicalDevice, family: u32) -> bool {
    let families = unsafe { instance.get_physical_device_queue_family_properties(device) };
    let both = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
    families.get(family as usize).is_some_and(|f| f.queue_flags.contains(both)) && renders_on(instance, device)
}

pub(crate) fn render_device(
    entry: &ash::Entry,
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    family: u32,
    extra: &[*const std::ffi::c_char],
) -> Result<SharedDevice, String> {
    let priorities = [1.0];
    let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priorities)];
    let mut extensions = vec![ash::khr::push_descriptor::NAME.as_ptr()];
    extensions.extend_from_slice(extra);
    extensions.extend(crate::instance::portability_subset(instance, physical).map(std::ffi::CStr::as_ptr));
    extensions.extend(crate::instance::display_timing(instance, physical).map(std::ffi::CStr::as_ptr));
    let supported = unsafe { instance.get_physical_device_features(physical) };
    let logic_ops = supported.logic_op == vk::TRUE;
    let dynamic = dynamic_state(instance, physical, logic_ops);
    if dynamic.blend {
        extensions.push(ash::ext::extended_dynamic_state3::NAME.as_ptr());
    }
    if dynamic.logic_op {
        extensions.push(ash::ext::extended_dynamic_state2::NAME.as_ptr());
    }
    let mut blend_state = vk::PhysicalDeviceExtendedDynamicState3FeaturesEXT::default()
        .extended_dynamic_state3_color_blend_enable(true)
        .extended_dynamic_state3_color_blend_equation(true)
        .extended_dynamic_state3_color_write_mask(true)
        .extended_dynamic_state3_logic_op_enable(dynamic.logic_op);
    let mut logic_op_state = vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT::default().extended_dynamic_state2_logic_op(true);
    let anisotropic = (cfg!(test) || anisotropy() > 1.0) && supported.sampler_anisotropy == vk::TRUE;
    let statistics = std::env::var_os("ZAKURO_GPU_TIMES").is_some() && supported.pipeline_statistics_query == vk::TRUE;
    let frame_generation = crate::backend::renderer_options().is_some_and(|options| options.frame_generation);
    let features = vk::PhysicalDeviceFeatures::default()
        .depth_clamp(true)
        .logic_op(logic_ops)
        .sampler_anisotropy(anisotropic)
        .pipeline_statistics_query(statistics)
        .shader_storage_image_extended_formats(frame_generation && supported.shader_storage_image_extended_formats == vk::TRUE)
        .shader_storage_image_write_without_format(frame_generation && supported.shader_storage_image_write_without_format == vk::TRUE);
    let mut features12 = vk::PhysicalDeviceVulkan12Features::default().vulkan_memory_model(true);
    let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
        .dynamic_rendering(true)
        .synchronization2(true)
        .pipeline_creation_cache_control(true);
    let mut info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&extensions)
        .enabled_features(&features)
        .push_next(&mut features13);
    if dynamic.blend {
        info = info.push_next(&mut blend_state);
    }
    if frame_generation {
        info = info.push_next(&mut features12);
    }
    if dynamic.logic_op {
        info = info.push_next(&mut logic_op_state);
    }
    let device = unsafe { instance.create_device(physical, &info, None) }.map_err(vk_error("create a device"))?;
    let queue = unsafe { device.get_device_queue(family, 0) };
    let (_entry, instance) = (entry.clone(), instance.clone());
    let limits = unsafe { instance.get_physical_device_properties(physical) }.limits;
    let anisotropy = if anisotropic { limits.max_sampler_anisotropy } else { 1.0 };
    Ok(SharedDevice { _entry, instance, physical, family, device, queue, logic_ops, statistics, anisotropy, dynamic })
}

fn anisotropy() -> f32 {
    crate::backend::renderer_options().map_or(1, |options| options.anisotropy) as f32
}

fn dynamic_state(instance: &ash::Instance, physical: vk::PhysicalDevice, logic_ops: bool) -> Dynamic {
    if crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_STATIC_BLEND").is_some(), |options| options.static_blend) {
        return Dynamic::default();
    }
    let available = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    let has = |name: &std::ffi::CStr| available.iter().any(|e| e.extension_name_as_c_str() == Ok(name));
    let (three, two) = (has(ash::ext::extended_dynamic_state3::NAME), has(ash::ext::extended_dynamic_state2::NAME));
    let mut supported3 = vk::PhysicalDeviceExtendedDynamicState3FeaturesEXT::default();
    let mut supported2 = vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT::default();
    {
        let mut features = vk::PhysicalDeviceFeatures2::default();
        if three {
            features = features.push_next(&mut supported3);
        }
        if two {
            features = features.push_next(&mut supported2);
        }
        unsafe { instance.get_physical_device_features2(physical, &mut features) };
    }
    let blend = three
        && supported3.extended_dynamic_state3_color_blend_enable == vk::TRUE
        && supported3.extended_dynamic_state3_color_blend_equation == vk::TRUE
        && supported3.extended_dynamic_state3_color_write_mask == vk::TRUE;
    let logic_op = blend
        && logic_ops
        && two
        && supported2.extended_dynamic_state2_logic_op == vk::TRUE
        && supported3.extended_dynamic_state3_logic_op_enable == vk::TRUE;
    Dynamic { blend, logic_op }
}

pub(crate) fn own_device() -> Result<SharedDevice, String> {
    let entry = crate::instance::entry().map_err(|e| format!("no Vulkan loader, {e}"))?;
    let app = vk::ApplicationInfo::default().application_name(c"zakuro").api_version(vk::API_VERSION_1_3);
    let instance = crate::instance::new(&entry, &app, &[]).map_err(vk_error("create an instance"))?;
    let made = pick(&instance).and_then(|(physical, family)| render_device(&entry, &instance, physical, family, &[]));
    if made.is_err() {
        unsafe { instance.destroy_instance(None) };
    }
    made
}

fn pick(instance: &ash::Instance) -> Result<(vk::PhysicalDevice, u32), String> {
    let devices = unsafe { instance.enumerate_physical_devices() }.map_err(vk_error("list the GPUs"))?;
    let mut best: Option<(u32, vk::PhysicalDevice, u32)> = None;
    for device in devices {
        let (properties, families) =
            unsafe { (instance.get_physical_device_properties(device), instance.get_physical_device_queue_family_properties(device)) };
        let Some(family) = families.iter().position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS)) else { continue };
        if !renders_on(instance, device) {
            continue;
        }
        let rank = match properties.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => 0,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
            _ => 2,
        };
        if best.is_none_or(|(best, ..)| rank < best) {
            best = Some((rank, device, family as u32));
        }
    }
    best.map(|(_, device, family)| (device, family))
        .ok_or_else(|| "no GPU with Vulkan 1.3, push descriptors and a D24S8 depth format".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_that_are_only_copied_get_no_view() {
        use vk::ImageUsageFlags as Usage;
        assert!(!takes_view(Usage::TRANSFER_SRC | Usage::TRANSFER_DST));
        assert!(takes_view(Usage::SAMPLED | Usage::TRANSFER_DST));
        for kind in [Kind::Color(ColorFormat::Rgba8), Kind::Depth(0)] {
            assert!(takes_view(surface_image(kind, vk::Format::D24_UNORM_S8_UINT).1));
        }
    }

    #[test]
    fn descriptors_go_into_sets_on_qualcomms_driver_or_as_chosen() {
        let drivers = [vk::DriverId::QUALCOMM_PROPRIETARY, vk::DriverId::MESA_TURNIP, vk::DriverId::NVIDIA_PROPRIETARY];
        assert_eq!(drivers.map(|driver| uses_sets(None, driver)), [true, false, false]);
        assert_eq!(drivers.map(|driver| uses_sets(Some(true), driver)), [true; 3]);
        assert_eq!(drivers.map(|driver| uses_sets(Some(false), driver)), [false; 3]);
    }

    #[test]
    fn set_pools_fill_in_turn_and_start_over() {
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Ok(vk::Handle::from_raw(made.get()))
        };
        let no_more = || Err("no memory".to_owned());
        let mut sets = SetPools::default();
        assert!(sets.recycle().is_empty());
        for _ in 0..3 {
            for n in 0..2 * POOL_SETS + 1 {
                let pool = sets.next(make).unwrap();
                assert_eq!(vk::Handle::as_raw(pool), (n / POOL_SETS) as u64 + 1);
            }
            assert_eq!(sets.recycle().len(), 3);
            assert_eq!(made.get(), 3);
        }
        sets.next(no_more).unwrap();
        assert_eq!(sets.recycle().len(), 1);

        assert!(sets.room(3 * POOL_SETS, no_more));
        assert!(!sets.room(3 * POOL_SETS + 1, no_more));
        assert!(sets.room(3 * POOL_SETS + 1, make));
        assert_eq!(made.get(), 4);
        assert!(!sets.room(MOST_POOLS * POOL_SETS + 1, make));
        assert_eq!(made.get(), MOST_POOLS as u64);

        for _ in 0..MOST_POOLS * POOL_SETS - SPARE_SETS {
            sets.next(no_more).unwrap();
        }
        assert!(sets.room(SPARE_SETS, no_more) && !sets.room(SPARE_SETS + 1, make));
        for _ in 0..SPARE_SETS {
            sets.next(no_more).unwrap();
        }
        assert!(sets.next(no_more).is_err());
        assert!(sets.next(make).is_ok());
        sets.failed = true;
        assert_eq!(sets.recycle().len(), MOST_POOLS + 1);
        assert!(sets.room(SPARE_SETS, no_more) && !sets.failed);
    }

    #[test]
    #[ignore]
    fn store_speed() {
        fn noise(len: usize) -> Vec<u8> {
            (0..len as u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
        }

        const COLORS: [ColorFormat; 5] = [ColorFormat::Rgba8, ColorFormat::Rgb8, ColorFormat::Rgb565, ColorFormat::Rgb5A1, ColorFormat::Rgba4];

        fn microseconds(mut work: impl FnMut()) -> f64 {
            let start = std::time::Instant::now();
            for _ in 0..200 {
                work();
            }
            start.elapsed().as_secs_f64() * 1e6 / 200.0
        }

        let (width, height) = (240u32, 400u32);
        let data = noise((width * height * 4) as usize);
        for format in COLORS {
            for tiled in [false, true] {
                let bpp = format.bytes_per_pixel();
                let plain = |format: ColorFormat, rows: (u32, u32)| {
                    let mut bytes = vec![0u8; (width * height) as usize * bpp];
                    for y in rows.0..rows.1 {
                        for x in 0..width {
                            let at = (((height - 1 - y) * width + x) * 4) as usize;
                            let out = pixel_offset(tiled, x, y, width, bpp as u32);
                            format.encode([data[at], data[at + 1], data[at + 2], data[at + 3]], &mut bytes[out..out + bpp]);
                        }
                    }
                    bytes
                };
                let new = |rows| encode(false, Kind::Color(std::hint::black_box(format)), tiled, width, height, rows, &data);
                assert_eq!(plain(format, (3, 77)), new((3, 77)), "{format:?} tiled {tiled}");
                assert_eq!(plain(format, (0, height)), new((0, height)), "{format:?} tiled {tiled}");
                let before = microseconds(|| drop(std::hint::black_box(plain(std::hint::black_box(format), (0, height)))));
                let after = microseconds(|| drop(std::hint::black_box(new((0, height)))));
                println!("store {format:?} tiled {tiled}: before {before:.1} us, after {after:.1} us");
            }
        }
    }

    #[test]
    fn scaled_sizes_match_whole_scales_and_halve_at_half() {
        for scale in 1..=5u32 {
            for size in [0, 1, 7, 8, 120, 239, 240, 320, 400, 1024, 4096] {
                assert_eq!(scaled(size, scale * 2), size * scale, "{size} at {scale}x");
            }
            assert_eq!(399.5 * (scale * 2) as f32 / 2.0, 399.5 * scale as f32);
            assert_eq!(37 * (scale * 2) as i32 / 2, 37 * scale as i32);
        }
        assert_eq!((scaled(400, 1), scaled(240, 1)), (200, 120));
        assert_eq!((scaled(320, 1), scaled(240, 1)), (160, 120));
        assert_eq!([1, 3, 5, 239].map(|size| scaled(size, 1)), [0, 1, 2, 119]);
        let (first, count) = (3, 5);
        assert_eq!(scaled(first + count, 1) - scaled(first, 1), 3);
        assert_eq!(scaled(first, 1) + (scaled(first + count, 1) - scaled(first, 1)) + (scaled(240, 1) - scaled(first + count, 1)), 120);
        assert_eq!(scaled(1024, 1).next_power_of_two().max(4096), 4096);
    }

    #[test]
    fn half_needs_depth_blits_and_whole_scales_are_unchanged() {
        assert_eq!(scale2_for(0, false, true, 16384), 1);
        assert_eq!(scale2_for(0, false, false, 16384), 2);
        for scale in 1..=10u32 {
            assert_eq!(scale2_for(scale, false, true, 16384), scale.clamp(1, 8).min(16) * 2);
            assert_eq!(scale2_for(scale, false, false, 4096), scale.clamp(1, 8).min(4) * 2);
        }
    }

    #[test]
    fn crop_at_half_takes_the_halved_rect() {
        let screen = ScreenRef { addr: 0, size: (8, 4), format: crate::format::ColorFormat::Rgba8, batch: 0, rows: (2, 2), columns: 6 };
        let image: Vec<u8> = (0..(2 * 4 * 4) as u8).collect();
        let cropped = crop(Arc::new(image.clone()), screen, 1);
        let pixel = |x: usize, y: usize| image[(y * 2 + x) * 4..(y * 2 + x) * 4 + 4].to_vec();
        let expected: Vec<u8> = (1..4).flat_map(|y| pixel(1, y)).collect();
        assert_eq!(*cropped, expected);
    }

    #[test]
    fn one_empty_block_is_kept_spare() {
        let block = |kind, free| HeapBlock { memory: vk::DeviceMemory::null(), kind, size: POOL_BLOCK, free };
        let (empty, used) = (vec![(0, POOL_BLOCK)], vec![(16, POOL_BLOCK - 16)]);
        let mut heap = vec![block(0, used.clone()), block(0, empty.clone()), block(1, empty.clone())];
        assert!(!surplus(&heap, 0), "in use");
        assert!(!surplus(&heap, 1), "the only empty one of its kind");
        heap[0].free = empty;
        assert!(surplus(&heap, 0) && surplus(&heap, 1) && !surplus(&heap, 2));
    }

    #[test]
    fn pooled_ranges_are_carved_and_joined() {
        let mut free = vec![(0, 100)];
        assert_eq!(carve(&mut free, 10, 16), Some(0));
        assert_eq!(carve(&mut free, 10, 16), Some(16));
        assert_eq!(free, [(10, 6), (26, 74)]);
        assert_eq!(carve(&mut free, 80, 1), None);
        uncarve(&mut free, 16, 10);
        assert_eq!(free, [(10, 90)]);
        uncarve(&mut free, 0, 10);
        assert_eq!(free, [(0, 100)]);
    }

    #[test]
    fn stale_textures_go_a_few_a_batch() {
        assert_eq!((going(3, LET_GO), going(100, LET_GO), going(6400, LET_GO), going(5, 0)), (3, LET_GO, 100, 0));
        let Ok(mut hardware) = Hardware::new() else { return };
        for key in 0..20 {
            hardware.begin().unwrap();
            let image = hardware.image(8, 8, COLOR_FORMAT, vk::ImageUsageFlags::SAMPLED, vk::ImageAspectFlags::COLOR).unwrap();
            hardware.textures.insert(key, Texture { image, _texels: Arc::from([[0u8; 4]; 64]), used: hardware.batch });
        }
        let _held: Vec<_> = hardware.textures.values().map(|texture| texture._texels.clone()).collect();
        hardware.submit().unwrap();
        hardware.wait().unwrap();
        assert_eq!(hardware.textures.len(), 20);
        hardware.batch += 600;
        for left in [20 - LET_GO, 20 - 2 * LET_GO, 0] {
            hardware.begin().unwrap();
            hardware.submit().unwrap();
            assert_eq!(hardware.textures.len(), left);
        }
    }

    #[test]
    fn replaced_textures_go_once_the_gpu_is_done() {
        let Ok(mut hardware) = Hardware::new() else { return };
        let held: Arc<[[u8; 4]]> = Arc::from([[0u8; 4]; 64]);
        hardware.begin().unwrap();
        for (key, texels) in [(1, held.clone()), (2, Arc::from([[1u8; 4]; 64]))] {
            let image = hardware.image(8, 8, COLOR_FORMAT, vk::ImageUsageFlags::SAMPLED, vk::ImageAspectFlags::COLOR).unwrap();
            hardware.textures.insert(key, Texture { image, _texels: texels, used: hardware.batch });
        }
        hardware.batch = hardware.batch.next_multiple_of(4) + 3;
        hardware.textures.values_mut().for_each(|texture| texture.used = hardware.batch);
        hardware.submit().unwrap();
        assert!(hardware.batch % 4 == 0 && hardware.textures.len() == 2, "a batch in flight reads it");
        for _ in 0..4 {
            hardware.wait().unwrap();
            hardware.begin().unwrap();
            hardware.submit().unwrap();
        }
        assert!(hardware.textures.contains_key(&1) && !hardware.textures.contains_key(&2));
    }

    #[test]
    fn only_a_worker_already_building_the_needed_pipeline_can_be_boosted() {
        let needed = PipelineWork::Graphics(sample_keys()[0]);
        let mut worker = CompilerWorker::default();
        assert!(!worker.boost_for(needed, |_| panic!("idle worker")));
        worker.work = Some(PipelineWork::Compute(Helper::Depth));
        assert!(!worker.boost_for(needed, |_| panic!("unrelated shader")));
        worker.work = Some(needed);
        assert!(!worker.boost_for(needed, |_| false));
        assert!(worker.boost_for(needed, |_| true));
        assert!(worker.end_boost());
        assert!(!worker.end_boost());
    }

    fn sample_keys() -> Vec<PipelineKey> {
        let mut fragment = GENERIC;
        fragment[3] = 0xDEAD_BEEF;
        vec![
            PipelineKey { blend: Some(0x1234_5678), logic_op: None, mask: 0xA, depth: true, vertex: VertexStage::Interpreted, fragment },
            PipelineKey { blend: None, logic_op: Some(LogicOp::OrInverted), mask: 0xF, depth: false, vertex: VertexStage::Placed, fragment: GENERIC },
        ]
    }

    fn version_one_file(keys: &[PipelineKey], driver_bits: u32) -> Vec<u8> {
        let mut bytes = encode_keys(keys);
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&(FRAGMENT_CONSTANTS as u32 | driver_bits << 8).to_le_bytes());
        bytes
    }

    #[test]
    fn pipeline_keys_round_trip_and_bad_files_are_ignored() {
        let keys = sample_keys();
        let bytes = encode_keys(&keys);
        assert_eq!(decode_keys(&bytes), keys);
        for driver_bits in 0..4 {
            let old = version_one_file(&keys, driver_bits);
            assert_eq!(decode_keys(&old), keys, "version 1, driver bits {driver_bits}");
            for whole in [&bytes, &old] {
                for cut in [0, 3, 11, 12 + KEY_BYTES / 2, whole.len() - 1] {
                    assert!(decode_keys(&whole[..cut]).is_empty(), "cut at {cut}");
                }
            }
        }
        for (at, value, what) in [(0, b'X', "magic"), (4, 3, "a later version"), (8, 31, "more constants"), (9, 1, "driver bits in version 2"), (13, 200, "unknown logic op")] {
            let mut bad = bytes.clone();
            bad[at] = value;
            assert!(decode_keys(&bad).is_empty(), "{what}");
        }
        let path = std::env::temp_dir().join(format!("zakuro-keys-{}.keys", std::process::id()));
        save_keys(&path, &keys);
        assert_eq!(read_keys(&path), keys);
        std::fs::write(&path, b"junk").unwrap();
        assert!(read_keys(&path).is_empty());
        let _ = std::fs::remove_file(&path);
        assert!(read_keys(&path).is_empty(), "missing");
    }

    const FIXED: Dynamic = Dynamic { blend: false, logic_op: false };
    const FREE: Dynamic = Dynamic { blend: true, logic_op: true };

    #[test]
    fn blend_elision_checks_each_factor_and_equation_for_color_and_alpha() {
        let copy = 0x0101_0000;
        for rgb in [[0; 3], [255; 3], [127; 3], [0, 255, 0], [255, 0, 255]] {
            for alpha in [0, 127, 255] {
                let [r, g, b] = rgb;
                let constant = [r, g, b, alpha];
                for (is_alpha, shift) in [(false, 0), (true, 8)] {
                    let (zero, full) = if is_alpha {
                        (alpha == 0, alpha == 255)
                    } else {
                        (rgb == [0; 3], rgb == [255; 3])
                    };
                    let mut ones = vec![1, 15];
                    let mut zeros = vec![0];
                    for (factor, is_zero, is_one) in [
                        (10, zero, full), (11, full, zero),
                        (12, alpha == 0, alpha == 255), (13, alpha == 255, alpha == 0),
                        (14, false, is_alpha),
                    ] {
                        if is_zero { zeros.push(factor); }
                        if is_one { ones.push(factor); }
                    }
                    for op in 0..8 {
                        for src in 0..16 {
                            for dst in 0..16 {
                                let bits = (op | src << 16 | dst << 20) << shift;
                                let config = (copy & !(0x00FF_0007 << shift)) | bits;
                                let expected = [0, 5, 6, 7].contains(&op) && ones.contains(&src) && zeros.contains(&dst);
                                assert_eq!(blend_copies_source(blend_equation(config), constant), expected, "{config:#010x}, {constant:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn elided_blend_uses_the_unblended_key_and_preserves_old_keys() {
        let blended = PipelineKey { blend: Some(0x0101_0000), mask: 0xF, ..sample_keys()[0] };
        let mut key = blended;
        assert!(key.elide_blend([0; 4], || false));
        assert_eq!(key.for_driver(FIXED, true).blend, None);
        assert_eq!(blended.for_driver(FIXED, true).blend, blended.blend);
        assert_eq!(key.for_driver(FREE, true), blended.for_driver(FREE, true));
        assert_eq!(decode_keys(&encode_keys(&[blended, key])), [blended, key]);
        assert_eq!(decode_keys(&version_one_file(&[blended], 3)), [blended]);
        for mask in 0..0xF {
            assert!(!PipelineKey { mask, ..blended }.elide_blend([0; 4], || false));
        }
        for op in LOGIC_OPS {
            assert!(!PipelineKey { logic_op: Some(op), ..blended }.elide_blend([0; 4], || false));
        }
        let mut reading_target = blended;
        assert!(!reading_target.elide_blend([0; 4], || true));
        assert_eq!(reading_target, blended);
    }

    #[test]
    fn a_change_of_driver_and_back_keeps_every_recorded_key() {
        let mut keys = sample_keys();
        keys.push(PipelineKey { blend: Some(0x0101_0000), ..keys[0] });
        keys.push(PipelineKey { logic_op: Some(LogicOp::Noop), ..keys[1] });
        let path = std::env::temp_dir().join(format!("zakuro-drivers-{}.keys", std::process::id()));
        for dynamic in [FIXED, FREE, FIXED] {
            save_keys(&path, &keys);
            let read = read_keys(&path);
            assert_eq!(read, keys);
            let made = unique(read.iter().map(|key| key.for_driver(dynamic, true)));
            assert_eq!(made.len(), if dynamic.blend { 2 } else { 4 });
            assert_eq!(dynamic == FIXED, made == keys);
            keys = read;
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_driver_without_logic_ops_draws_nothing_for_the_one_that_keeps_the_picture() {
        let key = PipelineKey { logic_op: Some(LogicOp::Noop), ..sample_keys()[1] };
        assert_eq!(key.for_driver(FIXED, true), key);
        assert_eq!(key.for_driver(FIXED, false), PipelineKey { logic_op: None, mask: 0, ..key });
        let inverted = PipelineKey { logic_op: Some(LogicOp::Invert), ..key };
        assert_eq!(inverted.for_driver(FIXED, false), PipelineKey { logic_op: None, ..key });
    }

    #[test]
    fn every_general_shader_is_queued_whatever_the_driver_can_change() {
        for dynamic in [FIXED, FREE] {
            let recorded: Vec<PipelineKey> = sample_keys().into_iter().map(|key| key.for_driver(dynamic, true)).collect();
            for (shades, count) in [(false, 16), (true, 32)] {
                assert_eq!(generic_keys(shades).len(), count);
                let queued = fallback_keys(shades, &recorded);
                assert_eq!(queued[..count], generic_keys(shades));
                assert!(queued.iter().all(PipelineKey::is_generic) && unique(queued.iter().copied()) == queued);
                assert!(recorded.iter().all(|key| queued.contains(&key.general())), "a recorded state would wait for its general pipeline");
                assert_eq!(queued.len() - count, if dynamic.blend { !shades as usize } else { 2 });
            }
        }
    }

    fn idle_queue() -> Queue {
        Queue {
            workers: Default::default(),
            translations: VecDeque::new(),
            generic: VecDeque::new(),
            compiles: Vec::new(),
            warm: VecDeque::new(),
            scanned: VecDeque::new(),
            scanned_left: 0,
            warm_running: 0,
            warm_limit: 2,
            warm_left: 0,
            warm_started: None,
            keys: None,
            keys_saved: 0,
            stopped: false,
            trials: None,
            compiled: 0,
            saved: std::time::Instant::now(),
            newest: std::time::Instant::now(),
            save_now: false,
        }
    }

    #[test]
    fn what_a_draw_asks_for_goes_first_and_the_scan_goes_last() {
        let job = || Job::Compile(sample_keys()[0], vk::ShaderModule::null());
        let mut queue = idle_queue();
        queue.scanned.extend([job(), job()]);
        queue.warm.push_back(job());
        queue.compiles.push(job());
        queue.generic.extend([job(), Job::Help { helper: Helper::Depth, pushes: false }]);
        let order: Vec<Origin> = std::iter::from_fn(|| queue.next().map(|(_, origin)| origin)).collect();
        assert_eq!(order, [Origin::General, Origin::General, Origin::Asked, Origin::Recorded, Origin::Scanned]);
        assert_eq!((queue.warm_running, queue.scanned.len()), (2, 1), "the workers left for draws stay free");
        queue.compiles.push(job());
        assert_eq!(queue.next().map(|(_, origin)| origin), Some(Origin::Asked));
        queue.warm_running -= 1;
        assert_eq!(queue.next().map(|(_, origin)| origin), Some(Origin::Scanned));
    }

    #[test]
    fn the_pipeline_list_is_saved_in_a_quiet_moment_but_not_too_often() {
        let seconds = std::time::Duration::from_secs;
        assert_eq!(save_due_in(seconds(0), seconds(20)), SAVE_AFTER_QUIET, "not while pipelines are still being made");
        assert_eq!(save_due_in(SAVE_AFTER_QUIET, seconds(20)), seconds(0));
        assert_eq!(save_due_in(seconds(30), seconds(5)), seconds(10), "at most once per 15 s");
        assert_eq!(save_due_in(seconds(0), SAVE_AT_LEAST_EVERY), seconds(0), "a busy stretch cannot put it off for ever");
    }

    #[test]
    fn size_budget_defers_a_big_picture_once() {
        let spent = std::time::Duration::ZERO;
        assert!(upload_fits(spent, 0, UPLOAD_BYTES, false));
        assert!(!upload_fits(spent, 1, UPLOAD_BYTES, true), "not after another upload");
        assert!(!upload_fits(spent, 0, UPLOAD_BYTES + 1, false), "put off the first time");
        assert!(upload_fits(spent, 0, UPLOAD_BYTES + 1, true), "alone on the next");
        assert!(!upload_fits(REPLACING_TIME, 0, 1, true));
    }

    #[test]
    fn copied_pictures_keep_to_the_refreshs_time() {
        let Ok(mut hardware) = Hardware::new() else { return };
        let (width, height) = (1024, 1025);
        let levels = vec![crate::pack::Level { offset: 0, width, height }];
        let picture = crate::pack::Picture { width, height, texels: vec![7; (width * height * 4) as usize], levels };
        let material = crate::pack::read_material(5, picture);
        hardware.begin().unwrap();
        assert!(hardware.replacement(&material, (64, 64)).is_none());
        assert!(hardware.replacing.0 > std::time::Duration::ZERO, "starting a copy is timed");
        while !hardware.copying[&5].done.load(Ordering::Acquire) {
            thread::yield_now();
        }
        hardware.replacing.0 = REPLACING_TIME;
        assert!(hardware.replacement(&material, (64, 64)).is_none() && hardware.copying.contains_key(&5));
        hardware.refresh_done();
        assert!(hardware.replacement(&material, (64, 64)).is_some() && hardware.copying.is_empty());
    }

    #[test]
    fn a_finished_batch_is_timed_when_asked_for() {
        let Ok(off) = Hardware::new() else { return };
        assert!(off.batch_times.is_none());
        drop(off);
        GPU_TIMING.store(true, Ordering::Relaxed);
        let made = Hardware::new();
        GPU_TIMING.store(false, Ordering::Relaxed);
        let Ok(mut hardware) = made else { return };
        for _ in 0..3 {
            hardware.begin().unwrap();
            hardware.submit().unwrap();
        }
        while !hardware.in_flight.is_empty() {
            hardware.retire_oldest().unwrap();
        }
        assert!(hardware.batch_times.as_ref().is_none_or(|times| times.last_end.is_some()));
    }

    #[test]
    fn replacement_upload_respects_remaining_bytes() {
        let spent = std::time::Duration::ZERO;
        assert!(replacement_fits(spent, REPLACING_BYTES - 16, 16));
        assert!(!replacement_fits(spent, REPLACING_BYTES - 16, 17));
        assert!(!replacement_fits(spent, REPLACING_BYTES, 1));
        assert!(!replacement_fits(REPLACING_TIME, 0, 1));
    }

    #[test]
    fn oversized_replacement_can_upload_only_to_an_empty_budget() {
        let spent = std::time::Duration::ZERO;
        let oversized = REPLACING_BYTES + 1;
        assert!(!replacement_fits(spent, 1, oversized));
        assert!(replacement_fits(spent, 0, oversized), "a fresh budget must allow progress");
        assert!(!replacement_fits(spent, oversized, 1));
        assert!(!replacement_fits(spent, oversized, oversized));
    }

    #[test]
    fn tables_apart_in_an_entry_hash_apart() {
        let table: [[f32; 2]; 256] = std::array::from_fn(|i| [i as f32 / 4095.0, -(i as f32) / 2047.0]);
        let hash = table_hash(&table);
        assert_eq!(table_hash(&table.clone()), hash);
        let mut seen = std::collections::HashSet::from([hash]);
        for entry in 0..256 {
            for half in 0..2 {
                for bit in [0, 1, 11, 22, 23, 31] {
                    let mut other = table;
                    other[entry][half] = f32::from_bits(other[entry][half].to_bits() ^ 1 << bit);
                    assert!(seen.insert(table_hash(&other)), "entry {entry}, half {half}, bit {bit}");
                }
            }
        }
    }

    #[test]
    fn a_block_is_staged_again_only_when_its_words_change() {
        let mut block = Block::default();
        let gather = |block: &mut Block, words: &[u32]| {
            block.words.clear();
            block.words.extend_from_slice(words);
        };
        gather(&mut block, &[1, 2, 3]);
        assert_eq!(block.staged(), None, "nothing staged yet");
        block.staged_at(64);
        gather(&mut block, &[1, 2, 3]);
        assert_eq!(block.staged(), Some(64));
        gather(&mut block, &[1, 2, 4]);
        assert_eq!(block.staged(), None, "a word changed");
        block.staged_at(128);
        gather(&mut block, &[1, 2, 4]);
        assert_eq!(block.staged(), Some(128));
        gather(&mut block, &[1, 2, 3]);
        assert_eq!(block.staged(), None, "only the last block is kept");
        gather(&mut block, &[1, 2, 4]);
        block.at = None;
        assert_eq!(block.staged(), None, "the batch was handed over");
    }

    #[test]
    fn a_pixel_standing_in_for_the_shadow_keeps_what_the_bytes_would() {
        let mut seed = 3u32;
        let mut random = move |range: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % range
        };
        let kinds = [Kind::Color(ColorFormat::Rgba8), Kind::Color(ColorFormat::Rgb8), Kind::Color(ColorFormat::Rgb565), Kind::Depth(2), Kind::Depth(3), Kind::Depth(4)];
        for kind in kinds {
            let (width, height) = (16, 24);
            let nothing = Image { image: vk::Image::null(), memory: vk::DeviceMemory::null(), view: vk::ImageView::null(), pooled: None };
            let mut surface = Surface {
                image: nothing,
                addr: 0,
                width,
                height,
                kind,
                tiled: true,
                shadow: Vec::new(),
                pixel: None,
                watch: None,
                checked: false,
                checked_rows: (0, 0),
                dirty: None,
                guarded: None,
                write_guarded: None,
                cleared: None,
                stale: None,
                capture: None,
                native: None,
                screen: None,
                upright: None,
                generation: 0,
                twin: None,
                twinned: false,
                twin_generation: 0,
                twin_upright: None,
                read_back: false,
            };
            let (size, bpp, row) = (surface.size() as usize, kind.bytes() as usize, surface.row_bytes() as usize);
            let mut bytes: Option<Vec<u8>> = None;
            let mut pixel: Vec<u8> = vec![0; bpp];
            for step in 0..300 {
                if random(2) == 0 {
                    pixel = (0..bpp).map(|_| random(256) as u8).collect();
                }
                match random(5) {
                    0 | 1 => {
                        let mut uploaded = pixel.repeat(size / bpp);
                        if random(2) == 0 {
                            uploaded[random(size)] ^= 1 + random(255) as u8;
                        }
                        surface.keep(&uploaded);
                        bytes = Some(uploaded);
                    }
                    2 => {
                        surface.keep_pixel(&pixel);
                        bytes = Some(pixel.repeat(size / bpp));
                    }
                    3 => {
                        let from = random(height as usize / 8) * 8;
                        let to = from + 8 * (1 + random((height as usize - from) / 8));
                        surface.keep_rows(from * row..to * row, &pixel);
                        if let Some(bytes) = &mut bytes {
                            bytes[from * row..to * row].copy_from_slice(&pixel.repeat((to - from) * row / bpp));
                        }
                    }
                    _ => {
                        assert_eq!(*surface.shadow(), bytes.clone().unwrap_or_default(), "{kind:?} at step {step}");
                        if let Some(bytes) = &mut bytes {
                            let at = random(height as usize) * row;
                            let drawn: Vec<u8> = (0..row).map(|_| random(256) as u8).collect();
                            surface.shadow()[at..at + row].copy_from_slice(&drawn);
                            bytes[at..at + row].copy_from_slice(&drawn);
                        }
                    }
                }
                match &bytes {
                    Some(bytes) => {
                        assert!(surface.shadows(0..size, bytes), "{kind:?} at step {step}");
                        let mut changed = bytes.clone();
                        changed[random(size)] ^= 0x10;
                        assert!(!surface.shadows(0..size, &changed), "{kind:?} at step {step}");
                        let (first, rows) = (random(height as usize), random(4) + 1);
                        let rows = first * row..((first + rows) * row).min(size);
                        assert!(surface.shadows(rows.clone(), &bytes[rows.clone()]), "{kind:?} at step {step}");
                        let past = [&bytes[rows.start..], &bytes[..row]].concat();
                        assert!(!surface.shadows(rows.start..size + row, &past), "{kind:?} past the end");
                    }
                    None => assert!(!surface.shadows(0..size, &vec![0; size]), "{kind:?} before an upload"),
                }
            }
        }
    }

    #[test]
    fn rows_nobody_checked_do_not_count_as_checked() {
        assert!(within((0, 16), (8, 16)));
        assert!(!within((8, 16), (0, 8)));
        assert!(!within((8, 16), (0, 16)));
        assert_eq!(joined(None, (8, 16)), (8, 16));
        assert_eq!(joined(Some((8, 16)), (0, 8)), (0, 16));
        assert_eq!(joined(Some((0, 8)), (4, 24)), (0, 24));
        assert_eq!(joined(Some((0, 8)), (16, 24)), (16, 24));
    }

    #[test]
    fn the_generic_pipelines_made_at_the_start_are_all_a_draw_needs() {
        let made: QuickSet<PipelineKey> = generic_keys(true).into_iter().collect();
        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed
        };
        for _ in 0..1000 {
            let mut fragment: [u32; FRAGMENT_CONSTANTS] = std::array::from_fn(|_| random());
            fragment[26] &= 1;
            for vertex in [VertexStage::Placed, VertexStage::Interpreted] {
                let key = PipelineKey { blend: None, logic_op: None, mask: 0xF, depth: random() & 1 != 0, vertex, fragment };
                assert!(made.contains(&PipelineKey { fragment: generic(&key.fragment), ..key }));
            }
        }
    }

    #[test]
    fn a_new_draw_neither_compiles_nor_looks_once_the_fallbacks_are_made() {
        let Ok(mut shared) = own_device() else { return };
        shared.dynamic = Dynamic::default();
        let shared = Arc::new(shared);
        let dir = std::env::temp_dir().join(format!("zakuro-fallbacks-{}", std::process::id()));
        let started = || {
            let mut hardware = Hardware::with_device(shared.clone(), false, Some(dir.join("pipelines/game.bin"))).unwrap();
            hardware.waits = false;
            hardware.start_pipelines();
            hardware.set_scale(1);
            let since = std::time::Instant::now();
            while hardware.compiler.outstanding > 0 {
                assert!(since.elapsed().as_secs() < 120, "the pipelines are never made");
                hardware.collect();
                thread::sleep(std::time::Duration::from_millis(1));
            }
            hardware
        };
        let plain = PipelineKey { blend: None, logic_op: None, mask: 0xF, depth: true, vertex: VertexStage::Placed, fragment: [0; FRAGMENT_CONSTANTS] };
        let blended = PipelineKey { blend: Some(0x7676_0000), ..plain };
        let waits = |hardware: &Hardware| (hardware.waited[0], hardware.waited[2]);

        let mut first = started();
        assert_eq!(first.helpers.iter().flatten().count(), 3);
        first.helper(first.transfer_helper()).unwrap();
        let general = first.pipelines[&plain.general()];
        assert_eq!(first.pipeline_for(plain, false).unwrap(), general);
        assert_eq!(waits(&first), (0, 0), "a state never seen draws at once with a pipeline made at the start");
        first.pipeline_for(blended, false).unwrap();
        assert_eq!(waits(&first), (1, 0), "its blending is new to a driver that fixes it, the cache isn't asked");
        drop(first);

        let mut second = started();
        assert!(second.recorded.contains(&plain) && second.recorded.contains(&blended));
        assert!(second.pipelines.contains_key(&plain) && second.pipelines.contains_key(&blended.general()));
        let exact = second.pipelines.remove(&blended).unwrap();
        unsafe { second.device.destroy_pipeline(exact, None) };
        second.pipeline_for(blended, false).unwrap();
        assert_eq!(waits(&second), (0, 1), "a recorded state is looked for");
        drop(second);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn depth_scaled_up_and_down_comes_back_the_same() {
        let (width, height) = (5u32, 3u32);
        let words: Vec<u32> = (0..width * height).map(|i| 0x0100_0000 * (i % 3) + i * 0x1111).collect();
        let stencil: Vec<u8> = (0..width * height).map(|i| (i * 7) as u8).collect();
        for n in 1..=8 {
            let (up_words, up_stencil) = (scale_up(&words, width, height, n * 2), scale_up(&stencil, width, height, n * 2));
            assert_eq!(up_words.len(), (width * height * n * n) as usize);
            let scaled = (width * n) as usize;
            for (i, &word) in up_words.iter().enumerate() {
                let (x, y) = ((i % scaled) / n as usize, (i / scaled) / n as usize);
                assert_eq!(word, words[y * width as usize + x], "n {n}, texel {i}");
            }
            let mut data: Vec<u8> = up_words.iter().flat_map(|w| w.to_le_bytes()).collect();
            data.extend_from_slice(&up_stencil);
            let mut expected: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            expected.extend_from_slice(&stencil);
            assert_eq!(scale_down_depth(&data, width, height, n * 2), expected, "n {n}");
        }
        let n = 4;
        let mut data = vec![0u8; (width * height * n * n * 5) as usize];
        let scaled = width * n;
        let at = (2 * n + n / 2) * scaled + 3 * n + n / 2;
        data[(at * 4) as usize..(at * 4 + 4) as usize].copy_from_slice(&0xABCDEFu32.to_le_bytes());
        data[(width * height * n * n * 4 + at) as usize] = 0x5A;
        let down = scale_down_depth(&data, width, height, n * 2);
        let to = (2 * width + 3) as usize;
        assert_eq!(&down[to * 4..to * 4 + 4], &0xABCDEFu32.to_le_bytes());
        assert_eq!(down[(width * height) as usize * 4 + to], 0x5A);
    }

    #[test]
    fn a_depth_held_as_a_float_comes_back_the_same() {
        let mut last = -1.0;
        for d24 in 0..=0xFF_FFFF {
            let float = float_depth(d24);
            assert!(float > last, "{d24:06X}");
            assert_eq!(d24_from_float(float), d24, "{d24:06X}");
            last = float;
        }
        assert_eq!(float_depth(0xFF_FFFF), 1.0);
    }

    #[test]
    fn the_depth_shader_rounds_floats_as_the_cpu_does() {
        let shader = |depth: f32| -> u32 {
            if depth.is_nan() || depth <= 0.0 {
                return 0;
            }
            if depth >= 1.0 {
                return 0xFF_FFFF;
            }
            let scaled = depth * 16_777_216.0;
            let whole = scaled.floor();
            if depth >= 0.5 {
                return whole as u32 - (depth > 0.5) as u32;
            }
            whole as u32 + (scaled - whole > 0.5) as u32
        };
        let (half, one) = (0.5f32.to_bits(), 1.0f32.to_bits());
        let past = [-1.0, -0.0, f32::MIN_POSITIVE / 2.0, 1.0 + f32::EPSILON, 2.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        for bits in (0..half).step_by(13).chain(half..=one).chain(past.map(f32::to_bits)) {
            let depth = f32::from_bits(bits);
            assert_eq!(shader(depth), d24_from_float(depth), "{depth:e}");
        }
    }

    #[test]
    #[ignore]
    fn upload_speed() {
        fn noise(len: usize) -> Vec<u8> {
            (0..len as u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
        }

        const COLORS: [ColorFormat; 5] = [ColorFormat::Rgba8, ColorFormat::Rgb8, ColorFormat::Rgb565, ColorFormat::Rgb5A1, ColorFormat::Rgba4];

        fn microseconds(mut work: impl FnMut()) -> f64 {
            let start = std::time::Instant::now();
            for _ in 0..200 {
                work();
            }
            start.elapsed().as_secs_f64() * 1e6 / 200.0
        }

        let (width, height) = (240u32, 400u32);
        for format in COLORS {
            for tiled in [false, true] {
                let bpp = format.bytes_per_pixel();
                let bytes = noise((width * height) as usize * bpp);
                let mut old = vec![0u8; (width * height * 4) as usize];
                let mut new = old.clone();
                let plain = |format: ColorFormat, staging: &mut [u8]| {
                    for y in 0..height {
                        for x in 0..width {
                            let at = pixel_offset(tiled, x, y, width, bpp as u32);
                            let rgba = format.decode(&bytes[at..at + bpp]);
                            let out = (((height - 1 - y) * width + x) * 4) as usize;
                            staging[out..out + 4].copy_from_slice(&rgba);
                        }
                    }
                };
                plain(format, &mut old);
                decode_color(format, tiled, (width, height), &bytes, &mut new);
                assert_eq!(old, new, "{format:?} tiled {tiled}");
                let before = microseconds(|| plain(std::hint::black_box(format), std::hint::black_box(&mut old)));
                let after = microseconds(|| decode_color(std::hint::black_box(format), tiled, (width, height), &bytes, std::hint::black_box(&mut new)));
                println!("upload {format:?} tiled {tiled}: before {before:.1} us, after {after:.1} us");
            }
        }
    }

    struct FlatMemory {
        bytes: Vec<u8>,
        watched: zakuro_common::hash::IntMap<u32, u64>,
        watches: u64,
    }

    impl FlatMemory {
        const START: u32 = 0x1800_0000;

        fn pages(addr: u32, len: u32) -> std::ops::RangeInclusive<u32> {
            addr >> 12..=(addr + len - 1) >> 12
        }
    }

    impl GpuMemory for FlatMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            out.copy_from_slice(self.slice(addr, out.len()).unwrap());
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            for page in FlatMemory::pages(addr, data.len() as u32) {
                self.watched.remove(&page);
            }
            let at = (addr - FlatMemory::START) as usize;
            self.bytes[at..at + data.len()].copy_from_slice(data);
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            let at = addr.checked_sub(FlatMemory::START)? as usize;
            self.bytes.get(at..at + len)
        }

        fn watch(&mut self, addr: u32, len: u32) -> Option<u64> {
            self.watches += 1;
            for page in FlatMemory::pages(addr, len) {
                self.watched.entry(page).or_insert(self.watches);
            }
            Some(self.watches)
        }

        fn unchanged(&mut self, addr: u32, len: u32, watch: u64) -> bool {
            FlatMemory::pages(addr, len).all(|page| self.watched.get(&page).is_some_and(|&since| since <= watch))
        }
    }

    #[test]
    #[ignore = "a measurement"]
    fn draw_state_speed() {
        use super::super::tests::target_registers;
        const DRAWS: usize = 300;
        const MATERIALS: usize = 40;
        const ARRAYS: u32 = FlatMemory::START + 0x40_0000;
        const FULL: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let Ok(mut hardware) = Hardware::new() else { return };
        hardware.set_translates(true, true);
        let mut memory = FlatMemory { bytes: vec![0; 0x80_0000], watched: Default::default(), watches: 0 };

        let mut seed = 9u32;
        let mut random = move |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        let units: Vec<ShaderUnit> = (0..6)
            .map(|number| {
                let op = |opcode: u32, to: u32, wide: u32, narrow: u32, descriptor: u32| opcode << 26 | to << 21 | wide << 12 | narrow << 7 | descriptor;
                let mut unit = ShaderUnit::new();
                for (row, mask) in [8, 4, 2, 1, 15].into_iter().enumerate() {
                    unit.descriptors[row] = mask | FULL;
                }
                let mut program: Vec<u32> = (0..4).map(|row| op(0x02, 0, 0x20 + row, 0, row)).collect();
                program.extend([op(0x08, 1, 0x24 + number, 1, 4), op(0x08, 2, 0x24, 2, 4), 0x22 << 26]);
                unit.program[..program.len()].copy_from_slice(&program);
                for (i, uniform) in unit.float_uniforms.iter_mut().enumerate() {
                    *uniform = if i < 4 { std::array::from_fn(|k| (k == i) as u32 as f32) } else { [1.0; 4] };
                }
                unit.prepare();
                unit
            })
            .collect();
        struct Material {
            registers: Vec<u32>,
            lighting: Option<Lighting>,
            textures: [Option<BoundTexture>; 3],
            raw: RawInputs,
            indices: Vec<u8>,
        }
        let materials: Vec<Material> = (0..MATERIALS as u32)
            .map(|material| {
                let mut registers = target_registers();
                registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 6 << 4 | 1 << 12;
                registers[0x0C0] = 0x0003_0003 + random(3);
                registers[0x0C2] = random(3);
                registers[0x0C4] = 0;
                registers[REG_TEXTURE_CONFIG] = 1 | (material & 1) << 1;
                registers[REG_ALPHA_TEST] = random(2) | 6 << 4 | random(255) << 8;
                if material % 4 == 0 {
                    registers[REG_COLOR_OPERATION] = 0x100;
                    registers[REG_BLEND_FUNC] = 0x7676_0000;
                }
                registers[crate::lighting::REG_ENABLE] = (material % 2 == 0) as u32;
                for light in 0..2 {
                    let at = 0x140 + light * 0x10;
                    registers[at + 2] = random(1 << 28);
                    registers[at + 3] = random(1 << 28);
                    registers[at + 4] = 0x3C00_3800;
                    registers[at + 5] = 0x3C00;
                }
                registers[0x1C2] = 1;
                registers[0x1D9] = 0x10;
                let lighting = Lighting::read(&registers);
                let texture = |bytes: u8| BoundTexture {
                    texels: vec![[bytes; 4]; 64 * 64].into(),
                    drawn: None,
                    linear: true,
                    wrap_s: Wrap::Repeat,
                    wrap_t: Wrap::Repeat,
                    width: 64,
                    height: 64,
                    border: [0.0; 4],
                    replacement: None,
                    levels: 1,
                    lod: Default::default(),
                    lookup: false,
                };
                let textures = [Some(texture(material as u8)), (material & 1 != 0).then(|| texture(200)), None];
                let vertices = 60 + random(400);
                let field = |array, stride, offset, count| Some(RawField { array, stride, offset, ty: 3, count });
                let mut raw = RawInputs { arrays: vec![(ARRAYS + material * 0x1_0000, vertices * 36)], ..Default::default() };
                raw.fields[0] = field(0, 36, 0, 3);
                raw.fields[1] = field(0, 36, 12, 4);
                raw.fields[2] = field(0, 36, 28, 2);
                raw.defaults = [[0.0, 0.0, 0.0, 1.0]; INPUT_REGISTERS];
                let indices = (0..vertices).flat_map(|index| (index as u16).to_le_bytes()).collect();
                Material { registers, lighting, textures, raw, indices }
            })
            .collect();
        let mut order = Vec::new();
        while order.len() < DRAWS {
            let material = random(MATERIALS as u32) as usize;
            order.extend(std::iter::repeat_n(material, 1 + random(4) as usize));
        }
        order.truncate(DRAWS);

        let (tables, proctex_tables, fog_table) = (Tables::default(), proctex::Tables::default(), fog::Table::default());
        let semantics = std::array::from_fn(|semantic| match semantic {
            0..4 => semantic as u32,
            8..12 => semantic as u32 - 4,
            12..14 => semantic as u32 - 4,
            _ => MISSING,
        });
        let mut units = units;
        let mut fastest = [u128::MAX; DRAWS];
        for frame in 0..600u32 {
            for (number, &at) in order.iter().enumerate() {
                let material = &materials[at];
                let unit = &mut units[at % 6];
                unit.float_uniforms[0][3] = (number as u32 * 7 + frame) as f32 * 1e-4;
                unit.float_uniforms[1][3] = number as f32 * 1e-4;
                let shading = Shading {
                    unit,
                    inputs: Inputs::Raw(&material.raw),
                    primitives: Primitives::Raw { strip: false, order: RawOrder::Indexed { bytes: &material.indices, short: true, first: 0 } },
                    semantics,
                    viewport: (0.0, 0.0, 240.0, 400.0),
                    narrows: None,
                    cull: 1,
                };
                let draw = Draw {
                    registers: &material.registers,
                    target: FlatMemory::START,
                    format: ColorFormat::Rgba8,
                    width: 240,
                    height: 400,
                    scissor: [0, 0, 240, 400],
                    depth: Some((FlatMemory::START + 0x10_0000, 4)),
                    depth_map: DepthMap { scale: -1.0, offset: 0.0, w_buffer: false },
                    geometry: Geometry::Shaded(&shading),
                    textures: &material.textures,
                    lighting: material.lighting.as_ref(),
                    tables: &tables,
                    proctex: false,
                    proctex_tables: &proctex_tables,
                    fog: false,
                    fog_table: &fog_table,
                };
                let began = std::time::Instant::now();
                hardware.draw(&mut memory, &draw).unwrap();
                fastest[number] = fastest[number].min(began.elapsed().as_nanos());
            }
            hardware.submit().unwrap();
        }
        eprintln!("{}: {} ns a draw", hardware.name(), fastest.iter().sum::<u128>() / DRAWS as u128);
    }
}
