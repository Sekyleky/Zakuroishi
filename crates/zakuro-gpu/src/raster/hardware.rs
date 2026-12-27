//! filling triangles on the host's GPU through Vulkan. the GPU runs the
//! title's vertex shader, clips and culls, then does what costs, the
//! pixels, texturing, lighting, the combiners, the tests and blending. a
//! draw with a geometry shader has the CPU work out its triangles the way
//! the software path does instead.
//!
//! guest memory stays where images live between command lists. a buffer a
//! list draws into goes up to the GPU the first time the list needs it,
//! unless it is still as the GPU left it, and comes back down only when
//! something else is about to read it, a texture, a fill or the CPU.
//!
//! a display transfer out of such a buffer runs on the GPU as well, then its
//! batch goes to the GPU without waiting for it, along with a copy of the
//! output for the host to read later. recording goes on in a second command
//! buffer meanwhile, so the CPU rarely waits for the GPU.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::thread;

use ash::vk;

use super::{BoundTexture, DepthMap, DrawnTexture, Pass, Screen, Wrap, TEXTURE_UNIT_BASES};
use crate::blend::LogicOp;
use crate::fog;
use crate::pack::Material;
use crate::proctex;
use crate::{Picture, ScreenRef};

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// process-wide time the emulation thread spent blocked on the GPU, as
// (count, nanoseconds). readbacks include the fence waits inside them
static FENCE_WAITS: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));
static READBACKS: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));
/// set while the host sits in the wait for a batch, for the freeze log.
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

// per caller, count and nanoseconds. read is prepare_read, which is also
// counted under sync when it has to write back
static CALLERS: [(AtomicU32, AtomicU64); 7] = [const { (AtomicU32::new(0), AtomicU64::new(0)) }; 7];

/// a time to measure from in QA builds, none and no clock read otherwise.
fn qa_clock() -> Option<std::time::Instant> {
    option_env!("ZAKURO_QA_TRACE").is_some().then(std::time::Instant::now)
}

/// QA builds only: which readbacks cost what, at most 8 lines a second and
/// 2000 a run. ponytail: a global limiter, per kind if one crowds out another.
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

/// returns and resets (count, time) per caller: sync, fill, rows, read,
/// flush, picture, room.
pub fn take_caller_stats() -> [(u32, std::time::Duration); 7] {
    std::array::from_fn(|i| (CALLERS[i].0.swap(0, Ordering::Relaxed), std::time::Duration::from_nanos(CALLERS[i].1.swap(0, Ordering::Relaxed))))
}

fn note_wait(bucket: &(AtomicU32, AtomicU64), start: std::time::Instant) {
    bucket.0.fetch_add(1, Ordering::Relaxed);
    bucket.1.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// returns and resets (fence waits, their time, readbacks, their time).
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

mod hasher;
pub(super) mod occlusion;

const SHADE_SPIRV: &[u8] = include_bytes!("../../shaders/shade.vert.spv");
const VERTEX_SPIRV: &[u8] = include_bytes!("../../shaders/raster.vert.spv");
const FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/raster.frag.spv");
/// raster.frag built with WRITES_DEPTH, for the draws whose depth the
/// rasterizer can't work out.
const FRAGMENT_DEPTH_SPIRV: &[u8] = include_bytes!("../../shaders/raster_depth.frag.spv");
const TRANSFER_SPIRV: &[u8] = include_bytes!("../../shaders/transfer.comp.spv");
const DEPTH_SPIRV: &[u8] = include_bytes!("../../shaders/depth.comp.spv");
const UPRIGHT_SPIRV: &[u8] = include_bytes!("../../shaders/upright.comp.spv");
/// upright.comp built with TO_IMAGE, for a presenter sharing the device.
const UPRIGHT_IMAGE_SPIRV: &[u8] = include_bytes!("../../shaders/upright_image.comp.spv");

const COLOR_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const DEPTH_FORMAT: vk::Format = vk::Format::D24_UNORM_S8_UINT;
/// the depth format on GPUs that can't draw into DEPTH_FORMAT, AMD's and
/// Apple's, its floats standing for the console's 24 bits, see float_depth.
const FLOAT_DEPTH_FORMAT: vk::Format = vk::Format::D32_SFLOAT_S8_UINT;

/// where a batch keeps its vertices, uniforms and uploads.
const RING_SIZE: u64 = 64 << 20;
/// batches the GPU may be running while the next one is recorded, so the
/// emulation goes on meanwhile.
const IN_FLIGHT: usize = 3;
/// a batch past this much is run before the next draw, so a draw always
/// finds room.
const RING_FLUSH: u64 = RING_SIZE / 2;
/// the descriptor sets a pool holds, where they are not pushed.
const POOL_SETS: usize = 1024;
/// the pools a batch fills at most, it is run before the next draw then.
const MOST_POOLS: usize = 8;
/// the sets a draw finds free past those the draws held back will take, for
/// its own, its twin's and the dispatches it brings along.
const SPARE_SETS: usize = 64;
/// the most descriptors of each kind a set takes, a draw's or a dispatch's.
const SET_SIZES: [(vk::DescriptorType, u32); 5] = [
    (vk::DescriptorType::COMBINED_IMAGE_SAMPLER, 3),
    (vk::DescriptorType::UNIFORM_BUFFER, 1),
    (vk::DescriptorType::STORAGE_BUFFER, 4),
    (vk::DescriptorType::STORAGE_IMAGE, 2),
    (vk::DescriptorType::SAMPLED_IMAGE, 1),
];
/// where vertex arrays that stay the same go once and stay, rather than
/// into each batch's ring again, see Hardware::kept.
const HEAP_SIZE: u64 = 32 << 20;
/// the heap starts over before a draw once this much is in it, each draw
/// finding room for the 4 MiB of arrays raw_inputs hands over at most.
const HEAP_FLUSH: u64 = HEAP_SIZE - (8 << 20);
/// how many arrays are looked out for, past which those seen once go,
/// titles putting what they write each frame somewhere else each time,
/// and past half of which in the heap it starts over.
const MOST_ARRAYS: usize = 1 << 14;

/// a vertex is six vectors, position, color, texture coordinates 0 and 1,
/// coordinate 2 with the mapped depth, the quaternion and the view vector.
const VERTEX_SIZE: usize = 24 * 4;
/// the words of a draw's uniform block, the combiners, the texture units
/// and the flags, then the lighting.
/// the procedural texture's registers, at the end of the uniforms.
const PROCTEX_WORDS: usize = 8;
/// the fog's color, and room.
const FOG_WORDS: usize = 4;
const UNIFORM_WORDS: usize = 12 * 4 + 4 + 3 * 4 + 4 + 328 + PROCTEX_WORDS + FOG_WORDS;
const UNIFORM_SIZE: u64 = (UNIFORM_WORDS * 4) as u64;
/// 24 lighting tables of 256 entries, each a value and a step.
/// the lighting tables, then the procedural texture's, its noise, color
/// map and alpha map as values and steps and its colors and their steps as
/// two pairs each, then the fog's, a value and a step an entry.
const TABLES_SIZE: u64 = (24 * 256 + 3 * proctex::MAP_ENTRIES + 4 * proctex::COLOR_ENTRIES + fog::ENTRIES) as u64 * 8;
/// a set of tables as the batch copied it, the hashes of the lighting
/// tables and the generations of the procedural texture's and the fog's,
/// which titles seldom change.
#[derive(Clone, Copy, PartialEq, Eq)]
struct TablesKey {
    light: [u64; lighting::TABLES],
    procedural: u64,
    fog: u64,
    read: Read,
}

/// the tables a draw reads, the lighting ones a bit each, and whether the
/// procedural texture's and the fog's.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Read {
    light: u32,
    procedural: bool,
    fog: bool,
}

/// a hash of a lighting table's entries. every step is one to one, so two
/// tables apart in a single entry never share it. eight lanes, so that
/// the multiplies overlap.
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

/// a shader program and its operand descriptors.
const PROGRAM_BYTES: u64 = ((PROGRAM_SIZE + DESCRIPTOR_SIZE) * 4) as u64;
/// the words of what a vertex shader reads besides its program, the float
/// uniforms, the integer ones, the bools and the entry point, the
/// semantics, the depth map, the viewport, and where each input register
/// finds its attribute and what it reads without one.
const SHADING_WORDS: usize = 96 * 4 + 4 * 4 + 4 + 24 + 4 + 4 + 16 * 4 + 16 * 4;
const SHADING_SIZE: u64 = (SHADING_WORDS * 4) as u64;
/// a semantic no output register carries, which takes its default.
pub(super) const MISSING: u32 = u32::MAX;
/// a semantic in an output attribute past the enabled registers, zero.
pub(super) const ZERO: u32 = u32::MAX - 1;

/// where each combiner stage's registers start.
const STAGE_REGISTERS: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
const REG_UPDATE_BUFFER: usize = 0x0E0;
const REG_BUFFER_COLOR: usize = 0x0FD;
const REG_BLEND_COLOR: usize = 0x103;

/// the PICA's comparisons in its own order.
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

/// what a draw needs from the rasterizer.
pub(super) struct Draw<'a> {
    pub(super) registers: &'a [u32],
    pub(super) target: u32,
    pub(super) format: ColorFormat,
    pub(super) width: u32,
    pub(super) height: u32,
    /// the pixels the draw may touch, left, bottom, right and top in window
    /// coordinates, y up.
    pub(super) scissor: [i32; 4],
    /// the depth and stencil buffer and its bytes per sample, when the draw
    /// uses one.
    pub(super) depth: Option<(u32, u32)>,
    pub(super) depth_map: DepthMap,
    pub(super) geometry: Geometry<'a>,
    pub(super) textures: &'a [Option<BoundTexture>; 3],
    pub(super) lighting: Option<&'a Lighting>,
    pub(super) tables: &'a Tables,
    /// whether the procedural texture is on, and its tables.
    pub(super) proctex: bool,
    pub(super) proctex_tables: &'a proctex::Tables,
    /// whether the fog is on, and its table.
    pub(super) fog: bool,
    pub(super) fog_table: &'a fog::Table,
}

/// where something is staged in the ring, and its bytes.
type Staged = (u64, u64);

/// where stage_shading put what the vertex shader reads.
#[derive(Clone, Copy)]
struct ShadingStaged {
    /// the program, its uniforms, the inputs and the indices.
    ranges: [Staged; 4],
    /// how wide the indices are, none for vertices in a row.
    index_type: Option<vk::IndexType>,
    /// whether the inputs are the heap's rather than the ring's.
    kept: bool,
}

/// what the command buffer was last set to draw with, which draws in a row
/// mostly share, each draw setting only what it changes, a call into the
/// driver for each costing more than the comparing. a command buffer
/// starts with nothing set.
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
    /// whether the test is on, its register, the op register and whether
    /// the draw may write.
    stencil: Option<(bool, u32, u32, bool)>,
    blend_constants: Option<[u32; 4]>,
    /// the blend's configuration and the color mask.
    blend: Option<(Option<u32>, u32)>,
    logic_op: Option<Option<LogicOp>>,
}

/// the bindings of the draws' descriptor set, three textures, the
/// uniforms, the tables, then the program, its uniforms and the inputs of
/// a draw the GPU shades.
const BINDINGS: usize = 8;

/// a vertex array a draw read, what memory gave to tell whether something
/// wrote over it since, and where the heap has it once it was seen the
/// same twice.
struct Seen {
    watch: u64,
    at: Option<u32>,
}

/// the most draws held back for another pass, see record_or_hold.
const HELD_MOST: usize = 256;

/// whether two passes' color and depth surfaces share none.
fn apart(a: (usize, Option<usize>), b: (usize, Option<usize>)) -> bool {
    a.0 != b.0 && (a.1.is_none() || a.1 != b.1) && a.1 != Some(b.0) && b.1 != Some(a.0)
}

/// a draw as recorded, once what it reads is staged, so the same draw can
/// go into the twins of its buffers later.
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
    /// the stencil test register and the stencil op one.
    stencil: (u32, u32),
    writable: bool,
    blend_constants: [f32; 4],
    blend: Option<u32>,
    color_mask: u32,
    logic_op: Option<LogicOp>,
    views: [vk::ImageView; 3],
    samplers: [vk::Sampler; 3],
    uniforms: u64,
    tables: u64,
    /// what the vertex shader reads, for a draw the GPU shades.
    shaded: Option<ShadingStaged>,
    /// where the vertices and the indices are, for one the CPU placed.
    placed: (u64, u64),
    count: u32,
    topology: vk::PrimitiveTopology,
}

/// the triangles of a draw.
#[derive(Clone, Copy)]
pub(super) enum Geometry<'a> {
    /// shaded, clipped and culled on the CPU, placed vertices and the
    /// triangles, three indices each, that share them.
    Placed { vertices: &'a [Screen], indices: &'a [u32] },
    /// for the GPU to shade.
    Shaded(&'a Shading<'a>),
}

/// vertices the GPU runs the vertex shader over.
pub(super) struct Shading<'a> {
    pub(super) unit: &'a ShaderUnit,
    pub(super) inputs: Inputs<'a>,
    /// how the inputs go together into triangles.
    pub(super) primitives: Primitives<'a>,
    /// where each varying is in the output registers.
    pub(super) semantics: [u32; 24],
    /// left, bottom, width and height.
    pub(super) viewport: (f32, f32, f32, f32),
    /// what clip x and y in perspective are multiplied by, for widescreen
    /// and the field of view.
    pub(super) narrows: Option<(f32, f32)>,
    /// the face culling register.
    pub(super) cull: u32,
}

/// the inputs of each triangle of a draw, as the GPU puts them together.
#[derive(Clone, Copy)]
pub(super) enum Primitives<'a> {
    /// three inputs a triangle.
    Triangles(&'a [u32]),
    /// a list or a strip of the inputs, in a row or in the order the
    /// guest's own index buffer has them, which goes to the GPU nearly as it
    /// is rather than three indices a triangle.
    Raw { strip: bool, order: RawOrder<'a> },
}

/// which input each vertex of a draw from raw arrays is.
#[derive(Clone, Copy)]
pub(super) enum RawOrder<'a> {
    /// that many, the first input on.
    InARow(usize),
    /// the guest's index buffer, a byte an index or a halfword when short,
    /// less the first index, which the arrays start at.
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
    /// the vertices the GPU takes, a list's last triangle whole.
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

/// a draw's input registers, as the vertex shader gets them.
#[derive(Clone, Copy)]
pub(super) enum Inputs<'a> {
    /// each vertex's registers, worked out on the CPU.
    Decoded(&'a [[Vec4; INPUT_REGISTERS]]),
    /// the vertex arrays as guest memory holds them, the shader working
    /// out each vertex's registers itself.
    Raw(&'a RawInputs),
}

/// a draw's vertex arrays for the GPU to decode.
#[derive(Default)]
pub(super) struct RawInputs {
    /// each array's bytes from the first vertex the draw uses to the last,
    /// as an address and a length in one piece of host memory.
    pub(super) arrays: Vec<(u32, u32)>,
    /// for each input register, the attribute an array gives it.
    pub(super) fields: [Option<RawField>; INPUT_REGISTERS],
    /// what each register reads where no attribute gives a component.
    pub(super) defaults: [Vec4; INPUT_REGISTERS],
}

/// where an attribute is in its array, and what it is.
#[derive(Clone, Copy)]
pub(super) struct RawField {
    pub(super) array: usize,
    /// from one vertex to the next, and from a vertex's start, in bytes.
    pub(super) stride: u32,
    pub(super) offset: u32,
    /// signed byte, byte, signed short or float, and how many components.
    pub(super) ty: u32,
    pub(super) count: u32,
}

/// a block of words a draw stages, the uniforms or what else the vertex
/// shader reads, and the last one of its kind the batch holds.
#[derive(Default)]
struct Block {
    /// the words being gathered.
    words: Vec<u32>,
    /// the words staged last, and where, until the batch is handed over.
    last: Vec<u32>,
    at: Option<u64>,
}

impl Block {
    /// where the batch holds the words gathered, when they are the words
    /// the last block of the kind staged.
    fn staged(&self) -> Option<u64> {
        self.at.filter(|_| self.words == self.last)
    }

    /// the words gathered went into the batch at offset.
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
    /// the host's view needs invalidating before it reads what the GPU wrote.
    incoherent: bool,
}

struct Image {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    /// where in a pooled block of memory it lies, and how far that reaches,
    /// none when the memory is its own.
    pooled: Option<(u64, u64)>,
}

/// device memory pictures are carved from, rather than one allocation each.
const POOL_BLOCK: u64 = 64 << 20;

struct HeapBlock {
    memory: vk::DeviceMemory,
    kind: u32,
    size: u64,
    /// the free (offset, length) ranges, by offset, none touching.
    free: Vec<(u64, u64)>,
}

/// takes size bytes at align from the first free range with room.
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

/// gives a range back, joining the ranges it touches.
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

/// whether a block may go: nothing is carved from it, nor from another of
/// its kind, which stays for the next picture, as making one holds up a frame.
fn surplus(heap: &[HeapBlock], index: usize) -> bool {
    let empty = |block: &HeapBlock| block.kind == heap[index].kind && block.free == [(0, block.size)];
    empty(&heap[index]) && heap.iter().filter(|block| empty(block)).count() > 1
}

/// a picture whose texels are being copied to staging memory on another
/// thread, to be uploaded from there once done.
struct Copying {
    staging: Buffer,
    done: Arc<std::sync::atomic::AtomicBool>,
    picture: Arc<crate::pack::Picture>,
    used: u64,
}

/// screens on their way to the host for a video, see film.
struct Films {
    /// screens drawn larger than the video are made smaller in it.
    small: Image,
    waiting: Vec<Film>,
}

struct Film {
    /// room for both screens, one after the other.
    buffer: Buffer,
    /// the batch that fills it.
    batch: u64,
    /// when it was asked for, none when it is free.
    at: Option<u64>,
    screens: [Result<(u32, u32), crate::FilmedScreen>; 2],
}

/// the most a video shows of each screen.
const FILM_SIZES: [(u32, u32); 2] = [(800, 480), (640, 480)];
/// a copy waits for the next batch to go, and for the GPU.
const FILMS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Color(ColorFormat),
    /// bytes per sample, 2 for D16, 3 for D24 and 4 for D24S8.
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

/// a color or depth buffer of the guest's, kept on the GPU with its rows
/// bottom first, the other way from memory, see draw.
struct Surface {
    image: Image,
    addr: u32,
    width: u32,
    height: u32,
    kind: Kind,
    /// tiled the way the PICA draws, or in plain rows, as a display
    /// transfer can leave its output.
    tiled: bool,
    /// the guest's bytes the last time the image matched them.
    shadow: Vec<u8>,
    /// the pixel all of those are, when a fill left them so or memory held
    /// nothing else, standing in for them. a frame's fills would copy
    /// megabytes into shadows, and memory compares faster with a pixel.
    pixel: Option<[u8; 4]>,
    /// what memory gave to watch the buffer's bytes when they last held
    /// what the shadow does. while nothing wrote over them since, a lookup
    /// takes them as unchanged rather than comparing them again.
    watch: Option<u64>,
    /// the image is known to match guest memory in this batch.
    checked: bool,
    /// the rows of memory it matches, while it is checked.
    checked_rows: (u32, u32),
    /// the rows drawn into since guest memory last got the image, rows of
    /// memory from the buffer's start, whole rows of tiles.
    dirty: Option<(u32, u32)>,
    /// the rows of those whose reads the CPU was told to ask for first.
    guarded: Option<(u32, u32)>,
    /// and those its writes have to wait for, see guard_writes.
    write_guarded: Option<(u32, u32)>,
    /// rows a fill cleared while others it drew had not come down, which
    /// another surface over the same memory may have drawn over since.
    cleared: Option<(u32, u32)>,
    /// bytes a fill wrote after the GPU drew there, from the buffer's start,
    /// memory's from then on and none of the image's, what it drew past
    /// them still has to come down, around them.
    stale: Option<(u32, u32)>,
    capture: Option<Capture>,
    /// when drawing scaled, an image at the console's resolution the
    /// surface goes through on its way to and from guest memory, and a
    /// copy of the scaled image for showing it.
    native: Option<Image>,
    screen: Option<Capture>,
    /// the picture screen would copy out, kept on the GPU instead when the
    /// presenter shares the device.
    upright: Option<Upright>,
    /// counts the changes to the image, for the textures copied from it.
    generation: u64,
    /// the buffer as frame interpolation's picture in between has it, kept
    /// made for the next time once it no longer differs.
    twin: Option<Image>,
    /// the twin holds the buffer in between, which differs from the image.
    twinned: bool,
    /// counts the changes to the twin, as generation does the image's.
    twin_generation: u64,
    /// the twin turned upright, as upright has the image.
    twin_upright: Option<Upright>,
}

impl Surface {
    fn size(&self) -> u32 {
        self.width * self.height * self.kind.bytes()
    }

    fn overlaps(&self, addr: u32, len: u32) -> bool {
        addr < self.addr + self.size() && self.addr < addr + len
    }

    /// the bytes a row of the buffer takes.
    fn row_bytes(&self) -> u32 {
        self.width * self.kind.bytes()
    }

    /// whether the shadow holds bytes over a range of the buffer's memory,
    /// one starting at a pixel. the shadow holds all of the buffer or none.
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

    /// has the shadow hold the buffer's bytes as memory does, through the
    /// pixel they all are when they are, as memory under a buffer the GPU
    /// draws often is.
    fn keep(&mut self, bytes: &[u8]) {
        self.watch = None;
        let bpp = self.kind.bytes() as usize;
        let size = self.size() as usize;
        match bytes.get(..bpp).filter(|pixel| bytes.len() == size && crate::pattern::holds(bytes, pixel)) {
            Some(pixel) => self.keep_pixel(pixel),
            None => {
                // copied, so each shadow keeps a size of its own
                self.pixel = None;
                self.shadow.clear();
                self.shadow.extend_from_slice(bytes);
            }
        }
    }

    /// has the shadow hold the pixel all over the buffer.
    fn keep_pixel(&mut self, pixel: &[u8]) {
        self.watch = None;
        let mut kept = [0; 4];
        kept[..pixel.len()].copy_from_slice(pixel);
        self.pixel = Some(kept);
    }

    /// has the shadow hold the pixel over a range of the buffer's memory,
    /// one starting at a pixel, when it holds the buffer at all.
    fn keep_rows(&mut self, range: std::ops::Range<usize>, pixel: &[u8]) {
        // a shadow all of the same pixel holds them already
        if self.pixel.is_none_or(|kept| kept[..pixel.len()] != *pixel) {
            if let Some(shadow) = self.shadow().get_mut(range) {
                crate::pattern::fill(shadow, pixel);
            }
        }
    }

    /// the shadow's bytes, written out where a pixel stood in for them.
    fn shadow(&mut self) -> &mut Vec<u8> {
        // whatever is done with it, memory is to be compared with it again
        self.watch = None;
        if let Some(pixel) = self.pixel.take() {
            self.shadow.resize(self.size() as usize, 0);
            crate::pattern::fill(&mut self.shadow, &pixel[..self.kind.bytes() as usize]);
        }
        &mut self.shadow
    }

    /// whether guest memory over a range is behind the image, where the GPU
    /// drew. titles pack buffers tightly, one's unused rows can be
    /// another's, and only rows really drawn matter.
    fn dirty_overlaps(&self, addr: u32, len: u32) -> bool {
        self.dirty.is_some_and(|(start, end)| {
            let (from, to) = (self.addr + start * self.row_bytes(), self.addr + end * self.row_bytes());
            let overlaps = |from: u32, to: u32| from < to && addr < to && from < addr + len;
            match self.stale {
                // what a fill wrote over since is memory's
                Some((stale_from, stale_to)) => {
                    overlaps(from, to.min(self.addr + stale_from)) || overlaps(from.max(self.addr + stale_to), to)
                }
                None => overlaps(from, to),
            }
        })
    }

    /// a fill wrote over some of the bytes it drew, which are memory's now,
    /// the rest of what it drew stays on the GPU until something needs it.
    /// false when they do not join the bytes stale already, one span holds
    /// them all.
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
            // memory is newer than the image there, a draw looks again
            self.checked = false;
        }
        joined.is_some()
    }

    /// the GPU changed rows of the image, rows of memory from the start.
    fn drew(&mut self, (start, end): (u32, u32)) {
        let rows = ((start / 8 * 8).min(self.height), end.div_ceil(8).saturating_mul(8).min(self.height));
        self.dirty = Some(match self.dirty {
            Some((from, to)) => (from.min(rows.0), to.max(rows.1)),
            None => rows,
        });
        self.replaced();
    }

    /// the GPU changed the whole image.
    fn changed(&mut self) {
        self.drew((0, self.height));
    }

    /// has the CPU's reads of the rows drawn ask for them first, until
    /// guest memory gets them. draw does it for depth buffers alone.
    fn guard<M: GpuMemory>(&mut self, memory: &mut M) {
        let row = self.row_bytes();
        if let Some((addr, len)) = widen(&mut self.guarded, self.dirty, self.addr, row) {
            memory.guard(addr, len);
        }
    }

    /// has the rows drawn reach guest memory before the CPU writes over
    /// them, as on the console, where the GPU put its pixels there at once.
    /// a title can put something else where a buffer it is done with was,
    /// which the drawing written back later would break.
    fn guard_writes<M: GpuMemory>(&mut self, memory: &mut M) {
        let row = self.row_bytes();
        if let Some((addr, len)) = widen(&mut self.write_guarded, self.dirty, self.addr, row) {
            memory.guard_writes(addr, len);
        }
    }

    /// the image holds something new, the copies of it are old.
    fn replaced(&mut self) {
        self.generation += 1;
        for capture in [&mut self.capture, &mut self.screen].into_iter().flatten() {
            capture.current = false;
        }
        if let Some(upright) = &mut self.upright {
            upright.current = false;
        }
    }

    /// what a capture holds, when it still has the image.
    fn captured(&self) -> Option<&Capture> {
        self.capture.as_ref().filter(|capture| self.dirty.is_some() && capture.current)
    }

    /// the buffer is the same in between as it is, all of it was cleared
    /// or memory gave it.
    fn untwin(&mut self) {
        self.twinned = false;
    }

    /// something was drawn into the twin.
    fn twin_changed(&mut self) {
        self.twin_generation += 1;
    }
}

/// the format, the uses and the aspects of the image a surface of a kind
/// draws into, depth buffers in the depth format given.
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

/// how big a game's pipelines get before they are thrown away and compiled
/// again, a session of Ocarina of Time 3D makes 1.3 MB of them.
const MOST_PIPELINE_BYTES: u64 = 64 << 20;

/// where the pipelines compiled for a game are kept, the system's place for
/// caches. each game keeps its own, all of them in one file only grew, the
/// pipelines of every game played and of every version of Zakuro, to
/// hundreds of megabytes read into memory at every start. the tests keep
/// none, theirs are no use to anyone playing.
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
    // the one file every game shared before
    let old = dir.join("pipelines.bin");
    if old.exists() {
        match std::fs::remove_file(&old) {
            Ok(()) => log::info!("removed {}, each game keeps its own pipelines now", old.display()),
            Err(error) => log::warn!("could not remove {}, {error}", old.display()),
        }
    }
    Some(dir.join("pipelines").join(format!("{title:016X}.bin")))
}

/// the pipelines kept for a game, none when there are none or they grew past
/// MOST_PIPELINE_BYTES, which then go.
fn read_pipeline_cache(path: &std::path::Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MOST_PIPELINE_BYTES {
        log::info!("the {} MB of pipelines in {} are compiled again", size >> 20, path.display());
        let _ = std::fs::remove_file(path);
        return None;
    }
    std::fs::read(path).ok()
}

/// keeps the pipelines compiled so far for the next run, by way of a file
/// of its own, so a run killed halfway leaves the last one whole.
fn save_pipeline_cache(device: &ash::Device, cache: vk::PipelineCache, path: &std::path::Path) {
    // SAFETY: the cache is the device's, and taking its data needs no one
    // else to keep off it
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

/// how long the compiler thread waits between keeping what it compiled, a
/// run that does not end well losing no more than that.
const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// whether the pipelines of earlier runs are made again at the start.
fn warms_pipelines() -> bool {
    crate::backend::renderer_options().map_or(true, |options| options.warm_pipelines)
}

/// whether the vertex programs of earlier runs are compiled again at the start.
fn warms_programs() -> bool {
    crate::backend::renderer_options().map_or(true, |options| options.warm_vertex_programs)
}

/// the most pipeline keys kept for a game, and the biggest file read for them.
const MOST_KEYS: usize = 4096;
const MOST_KEY_BYTES: u64 = 16 << 20;
const KEYS_MAGIC: &[u8; 4] = b"ZKPK";
const KEYS_VERSION: u32 = 1;
/// bytes of one key in the file.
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

/// what a keys file made for another shape of key or blend state is told by.
fn keys_header(dynamic: Dynamic) -> u32 {
    FRAGMENT_CONSTANTS as u32 | (dynamic.blend as u32) << 8 | (dynamic.logic_op as u32) << 9
}

/// the file of keys that goes with a pipeline cache's.
fn keys_path(cache: &std::path::Path) -> std::path::PathBuf {
    cache.with_extension("keys")
}

/// the keys as a file holds them. translated vertex stages hold a module of
/// this run and can't be rebuilt, those keys are left out.
fn encode_keys(keys: &[PipelineKey], dynamic: Dynamic) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(12 + keys.len() * KEY_BYTES);
    bytes.extend_from_slice(KEYS_MAGIC);
    bytes.extend_from_slice(&KEYS_VERSION.to_le_bytes());
    bytes.extend_from_slice(&keys_header(dynamic).to_le_bytes());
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

/// the keys a file holds, none when it is not one made for this shape of
/// key and blend state, or is cut short or corrupt.
fn decode_keys(bytes: &[u8], dynamic: Dynamic) -> Vec<PipelineKey> {
    let word = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if bytes.get(..4) != Some(KEYS_MAGIC) || word(4) != Some(KEYS_VERSION) || word(8) != Some(keys_header(dynamic)) {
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

/// the keys kept for a game, none when there are none or the file is no use.
fn read_keys(path: &std::path::Path, dynamic: Dynamic) -> Vec<PipelineKey> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() <= MOST_KEY_BYTES => std::fs::read(path).map(|bytes| decode_keys(&bytes, dynamic)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// keeps the keys for the next run, by way of a file of its own.
fn save_keys(path: &std::path::Path, keys: &[PipelineKey], dynamic: Dynamic) {
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&partial, encode_keys(keys, dynamic)))
        .and_then(|()| std::fs::rename(&partial, path));
    if let Err(error) = written {
        log::warn!("could not save the pipeline keys to {}, {error}", path.display());
        let _ = std::fs::remove_file(&partial);
    }
}

/// how much a surface holds the latest of some of its rows of memory, of
/// those over the same rows, what the GPU drew there and guest memory lacks
/// first, then the taller, which titles draw a shorter buffer into the start
/// of. drawn in other rows, it may have older ones there.
fn newest(surface: &Surface, (start, end): (u32, u32)) -> (bool, u32) {
    (surface.dirty.is_some_and(|(from, to)| from < end && start < to), surface.height)
}

/// the surface a screen of some rows at an address is shown from, of those
/// with room for it. a title can change a transfer's height and keep its
/// address, the older buffer is still there then, so one the GPU drew these
/// rows of goes first, else one that holds what guest memory does.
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

/// the rows of memory of a tiled surface a fill covers, when it covers some
/// of its rows of tiles whole but not all of them.
fn rows_filled(surface: &Surface, addr: u32, len: u32) -> Option<(u32, u32)> {
    let row = surface.row_bytes() as u64;
    let start = (addr as u64).max(surface.addr as u64) - surface.addr as u64;
    let end = (addr as u64 + len as u64).min(surface.addr as u64 + surface.size() as u64);
    let end = end.checked_sub(surface.addr as u64)?;
    let whole = |offset: u64| offset.is_multiple_of(row * 8);
    let partial = start > 0 || end < surface.size() as u64;
    (surface.tiled && end > start && partial && whole(start) && whole(end)).then(|| ((start / row) as u32, (end / row) as u32))
}

/// whether rows lie inside others.
fn within((from, to): (u32, u32), (start, end): (u32, u32)) -> bool {
    from <= start && end <= to
}

/// the rows checked once more of them were, one span, which leaves out the
/// earlier ones rather than take in rows between the two nobody checked.
fn joined(known: Option<(u32, u32)>, (start, end): (u32, u32)) -> (u32, u32) {
    match known {
        Some((from, to)) if from <= end && start <= to => (from.min(start), to.max(end)),
        _ => (start, end),
    }
}

/// the rows of a span left once other rows are taken out of it, which can
/// only shorten it at either end, rows in its middle leave all of it.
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

/// a color buffer of guest memory as the RGBA rows its image takes, bottom
/// row first, a loop for each format so the match leaves the pixels.
fn decode_color(format: ColorFormat, tiled: bool, size: (u32, u32), bytes: &[u8], out: &mut [u8]) {
    fn take<const BPP: usize>(tiled: bool, (width, height): (u32, u32), bytes: &[u8], out: &mut [u8], decode: impl Fn(&[u8]) -> [u8; 4]) {
        // where the eight pixels of a tile's row are from its first, the
        // same in every row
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

/// where a pixel's bytes are in a buffer of guest memory, from its start.
fn pixel_offset(tiled: bool, x: u32, y: u32, width: u32, bpp: u32) -> usize {
    if tiled {
        morton_offset(x, y, width, bpp) as usize
    } else {
        ((y * width + x) * bpp) as usize
    }
}

/// a screen's newest picture turned upright into an image that a presenter
/// sharing the device draws straight from, and the batch that drew it. one
/// is enough, every batch starts with a barrier that waits for the presents
/// submitted before it, so no picture is drawn over while one shows it.
struct Upright {
    image: Image,
    batch: u64,
    /// nothing changed the surface since.
    current: bool,
}

/// a copy of a surface on its way to the host, recorded along with what
/// changed the surface so reading it back needs no batch of its own.
struct Capture {
    buffer: Buffer,
    /// the batch that fills it.
    batch: u64,
    /// nothing changed the surface since.
    current: bool,
    /// a screen shows the surface, so each picture is read out of the
    /// buffer as its batch finishes, before a later one fills it again.
    watched: bool,
    /// the last pictures read out, and the batches that drew them.
    pictures: VecDeque<(u64, Arc<Vec<u8>>)>,
}

/// a buffer of its own for a copy of what the GPU drew that is read on
/// another thread, with the fence to wait on. it holds the device, so the
/// wait can outlive the renderer.
struct Staging {
    device: Arc<SharedDevice>,
    buffer: Buffer,
    fence: vk::Fence,
    /// whether the fence was handed to the queue, and so gets signaled.
    submitted: bool,
}

// SAFETY: the buffer's pointer is to memory that stays mapped while this
// lives, and only the fence's one holder reads it
unsafe impl Send for Staging {}
unsafe impl Sync for Staging {}

impl Staging {
    /// waits for the copies and gives the buffer's bytes.
    fn wait(&self) -> Result<&[u8], String> {
        let device = &self.device.device;
        // SAFETY: a fence and mapped memory of this buffer's own
        unsafe {
            device.wait_for_fences(&[self.fence], true, u64::MAX).map_err(vk_error("wait for the GPU"))?;
            if self.buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(self.buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                device.invalidate_mapped_memory_ranges(&range).map_err(vk_error("invalidate memory"))?;
            }
            Ok(std::slice::from_raw_parts(self.buffer.mapped, self.buffer.size as usize))
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let device = &self.device.device;
        // SAFETY: nothing uses the buffer or the fence once it is signaled,
        // and a lost device signals too
        unsafe {
            if self.submitted {
                let _ = device.wait_for_fences(&[self.fence], true, u64::MAX);
            }
            device.destroy_fence(self.fence, None);
            device.destroy_buffer(self.buffer.buffer, None);
            device.free_memory(self.buffer.memory, None);
        }
    }
}

/// what write_back needs of a surface, taken when its pixels were copied.
struct Drawn {
    /// the buffer's address and the rows drawn.
    addr: u32,
    rows: (u32, u32),
    width: u32,
    height: u32,
    kind: Kind,
    tiled: bool,
    /// where its pixels are in the staging buffer, and by how much the
    /// image they came from was bigger than the buffer.
    at: usize,
    len: usize,
    factor: u32,
    /// the rows as memory held them, and as the image last matched them.
    now: Vec<u8>,
    was: Option<Vec<u8>>,
    /// bytes of those rows a fill wrote over since.
    stale: Option<(usize, usize)>,
}

/// kinds of work the GPU does, to tell where its time goes.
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

/// what the pipeline statistics count, in the order the results come.
const STATISTICS: vk::QueryPipelineStatisticFlags = vk::QueryPipelineStatisticFlags::from_raw(
    vk::QueryPipelineStatisticFlags::VERTEX_SHADER_INVOCATIONS.as_raw()
        | vk::QueryPipelineStatisticFlags::CLIPPING_PRIMITIVES.as_raw()
        | vk::QueryPipelineStatisticFlags::FRAGMENT_SHADER_INVOCATIONS.as_raw()
        | vk::QueryPipelineStatisticFlags::COMPUTE_SHADER_INVOCATIONS.as_raw(),
);
/// timestamps a batch can take.
const TIMESTAMPS: u32 = 4096;
/// batches the times are added up over before they are logged.
const TIMED_BATCHES: u32 = 600;

/// the GPU's time per kind of work, from timestamps written whenever the
/// work changes kind, ZAKURO_GPU_TIMES=1 turns it on.
struct Timing {
    /// nanoseconds a tick of the GPU's clock lasts.
    period: f64,
    /// each command buffer's timestamps, and the work between them.
    pools: HashMap<vk::CommandBuffer, (vk::QueryPool, Vec<Work>)>,
    current: Work,
    /// milliseconds per kind of work.
    totals: [f64; WORK_NAMES.len()],
    batches: u32,
    barriers: u64,
    renderings: u64,
    draws: u64,
    /// each command buffer's pipeline statistics, when the device keeps
    /// them, and the vertices, primitives past clipping, fragments and
    /// compute invocations they added up to.
    statistics: Option<HashMap<vk::CommandBuffer, vk::QueryPool>>,
    counts: [u64; 4],
    /// milliseconds the host waited for the GPU and how many times, for a
    /// batch to record the next in, then for what it needed done.
    waited: [(f64, u32); 2],
}

/// what the host waited for the GPU for.
#[derive(Clone, Copy)]
enum Wait {
    /// a batch to record in, all of them in flight.
    Room,
    /// work done, to read what it wrote or reuse what it read.
    Done,
}

/// whether descriptors go into sets of the batch's rather than being pushed,
/// as chosen, else where the driver is Qualcomm's own. that one, the Adreno
/// 740's 0676.53, frees memory while it records a push and writes to it later,
/// as Android's malloc_debug shows.
fn uses_sets(chosen: Option<bool>, driver: vk::DriverId) -> bool {
    chosen.unwrap_or(driver == vk::DriverId::QUALCOMM_PROPRIETARY)
}

/// the flags of a set layout, for pushes or for sets out of a pool.
fn set_layout_flags(pushes: bool) -> vk::DescriptorSetLayoutCreateFlags {
    match pushes {
        true => vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR,
        false => vk::DescriptorSetLayoutCreateFlags::empty(),
    }
}

/// a pool POOL_SETS sets of any layout here fit in.
fn set_pool(device: &ash::Device) -> Result<vk::DescriptorPool, String> {
    let sizes = SET_SIZES.map(|(kind, count)| vk::DescriptorPoolSize::default().ty(kind).descriptor_count(count * POOL_SETS as u32));
    let info = vk::DescriptorPoolCreateInfo::default().max_sets(POOL_SETS as u32).pool_sizes(&sizes);
    // SAFETY: plain object creation, the create info lives as long as the call
    unsafe { device.create_descriptor_pool(&info, None) }.map_err(vk_error("create a descriptor pool"))
}

/// the pools a batch's descriptor sets come from, filled one after another.
/// they go with its command buffer, and are reset once the GPU is done with it.
#[derive(Default)]
struct SetPools {
    pools: Vec<vk::DescriptorPool>,
    /// the sets taken since the last reset.
    used: usize,
    /// whether the batch left a draw out for want of a set.
    failed: bool,
}

impl SetPools {
    /// whether that many more sets fit, making pools for them up to MOST_POOLS.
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

    /// the pool the next set comes from, past MOST_POOLS too, as a dispatch
    /// can't end the batch it is in.
    fn next(&mut self, make: impl Fn() -> Result<vk::DescriptorPool, String>) -> Result<vk::DescriptorPool, String> {
        if self.used == self.pools.len() * POOL_SETS {
            self.pools.push(make()?);
        }
        let pool = self.pools[self.used / POOL_SETS];
        self.used += 1;
        Ok(pool)
    }

    /// starts over, with the pools that need a reset.
    fn recycle(&mut self) -> &[vk::DescriptorPool] {
        let filled = self.used.div_ceil(POOL_SETS);
        (self.used, self.failed) = (0, false);
        &self.pools[..filled]
    }

    fn destroy(&self, device: &ash::Device) {
        for &pool in &self.pools {
            // SAFETY: the GPU is done with the sets
            unsafe { device.destroy_descriptor_pool(pool, None) };
        }
    }
}

/// a batch's command buffer, the fence the GPU signals once done with it, the
/// ring it stages in and the pools of its descriptor sets.
struct Frame {
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    ring: Buffer,
    sets: SetPools,
    /// the batch it holds while the GPU may still be running it.
    pending: Option<u64>,
}

/// a TextureCopy, its bytes in lines w/ gaps between them (see Gpu::texture_copy)
pub(crate) struct TileCopy {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) size: u32,
    /// the bytes of each line and the gap after it, a zero line one run of them all
    pub(crate) input_line: (u32, u32),
    pub(crate) output_line: (u32, u32),
}

/// a display transfer's registers, taken apart.
pub(crate) struct Transfer {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) input_width: u32,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    /// the pixels written, width and height.
    pub(crate) copy: (u32, u32),
    /// the input pixels averaged into each output pixel, across and down.
    pub(crate) scale: (u32, u32),
    pub(crate) flip: bool,
    pub(crate) input_linear: bool,
    pub(crate) output_tiled: bool,
    pub(crate) input_format: ColorFormat,
    pub(crate) output_format: ColorFormat,
}

/// a compute pipeline, the shader and what it takes.
#[derive(Clone, Copy)]
struct Compute {
    shader: vk::ShaderModule,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

/// a buffer only the GPU uses.
struct Local {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
}

/// a texture copied from a surface the GPU drew.
struct Copied {
    image: Image,
    surface: usize,
    /// the surface's generation when it was copied.
    generation: u64,
    /// the texture as memory held it, for the rows past the surface when
    /// it reaches past its last row.
    memory: Option<Arc<[[u8; 4]]>>,
    used: u64,
}

struct Texture {
    image: Image,
    /// holds the decoded texels the key points at, so the key stays theirs.
    _texels: Arc<[[u8; 4]]>,
    used: u64,
}

/// a texture pack's picture, drawn with for every texture it replaces.
struct Replaced {
    image: Image,
    bytes: u64,
    used: u64,
    width: u32,
    height: u32,
    levels: u32,
    /// the game's own texture upscaled rather than a pack's picture.
    upscaled: bool,
}

impl Replaced {
    /// the smallest of its sizes a texture of this size is drawn with, the
    /// one nearest the texture's own and no smaller, so that what a game
    /// shows at a distance stays as it was, and alpha tested leaves and
    /// fences do not thin out as smaller sizes average them away.
    fn smallest(&self, (width, height): (u32, u32)) -> u32 {
        let times = (self.width / width.max(1)).min(self.height / height.max(1));
        times.max(1).ilog2().min(self.levels - 1)
    }
}

/// how a sampler filters and wraps, and goes between an image's sizes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Filtering {
    /// bilinear rather than point sampling, magnifying and minifying.
    magnify: bool,
    minify: bool,
    /// blends the two sizes about the level of detail rather than taking
    /// the nearer.
    between: bool,
    s: Wrap,
    t: Wrap,
    /// the levels of detail it is kept between, see Lod, and its bias in
    /// 256ths.
    levels: (u8, u8),
    bias: i16,
    /// takes several samples along the way a texture seen at an angle is
    /// squeezed.
    anisotropic: bool,
}

impl Filtering {
    /// a unit's, for its texture's sizes.
    fn of(bound: &BoundTexture) -> Filtering {
        let lod = bound.lod;
        match bound.levels {
            // one size is only ever magnified
            1 => Filtering { minify: bound.linear, between: false, levels: (0, 0), bias: 0, ..Filtering::wrapping(bound) },
            _ => Filtering { minify: lod.linear, between: lod.between, levels: (lod.min, lod.max), bias: lod.bias, ..Filtering::wrapping(bound) },
        }
    }

    /// for a texture pack's picture, going between its sizes down to
    /// smallest, a little sharper than the rate the coordinates change
    /// gives, so that one drawn a little smaller than its own size, as at 3
    /// times the console's resolution, stays as sharp as it is.
    fn picture(bound: &BoundTexture, smallest: u32) -> Filtering {
        let lod = bound.lod;
        let finer = bound.replacement.as_ref().and_then(|material| material.upscaled_levels());
        if let Some(finer) = finer.filter(|_| bound.levels > 1) {
            // the texture's own sizes follow the finer ones
            let least = if lod.min == 0 { 0 } else { lod.min + finer };
            return Filtering { levels: (least, lod.max + finer), ..Filtering::of(bound) };
        }
        // of the game's own drawn without a filter only text is redrawn,
        // whose finer texels are not to show either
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

    /// the unit's magnifying filter and wrapping, one size of its texture.
    fn wrapping(bound: &BoundTexture) -> Filtering {
        Filtering { s: bound.wrap_s, t: bound.wrap_t, magnify: bound.linear, ..Filtering::OFF }
    }

    /// what a unit that is off samples with.
    const OFF: Filtering =
        Filtering { magnify: false, minify: false, between: false, s: Wrap::ClampToEdge, t: Wrap::ClampToEdge, levels: (0, 0), bias: 0, anisotropic: false };
}

/// runs a picture's copy on a thread of its own rather than rayon's, which
/// the draws shade their vertices on and would wait for.
fn copy_apart(job: impl FnOnce() + Send + 'static) {
    static COPIER: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    match COPIER.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(1).thread_name(|_| "picture copy".into()).build().ok()) {
        Some(pool) => pool.spawn(job),
        None => rayon::spawn(job),
    }
}

/// how long a refresh spends uploading texture pack pictures, and how many
/// bytes of them it uploads, past the first picture, so that a scene's
/// pictures coming in at once are spread over a few frames rather than hold
/// one up. each costs most of a millisecond however small.
const REPLACING_TIME: std::time::Duration = std::time::Duration::from_millis(2);
const REPLACING_BYTES: u64 = 64 << 20;
/// the bytes a refresh uploads with the size budget on, more only for one
/// picture alone that has been put off once.
const UPLOAD_BYTES: u64 = 8 << 20;

fn replacement_fits(spent: std::time::Duration, uploaded: u64, bytes: u64) -> bool {
    // One oversized picture must fit an empty budget or it can never upload.
    spent < REPLACING_TIME && (uploaded == 0 || bytes <= REPLACING_BYTES.saturating_sub(uploaded))
}

/// whether a picture of bytes may upload with the size budget on: when it
/// fits what is left, or is on its own in a refresh and has waited a turn.
fn upload_fits(spent: std::time::Duration, uploaded: u64, bytes: u64, deferred: bool) -> bool {
    spent < REPLACING_TIME && (bytes <= UPLOAD_BYTES.saturating_sub(uploaded) || (uploaded == 0 && deferred))
}

/// what the game's textures upscaled may take of the GPU's memory together,
/// and no more than half of what the pictures may, and how many are made or
/// wait to be uploaded at once.
const UPSCALED_BYTES: u64 = 512 << 20;
const UPSCALING_MOST: usize = 16;

/// pictures up to this size are staged in the ring rather than a buffer
/// of their own, which takes a while to make.
const RING_PICTURE: u64 = 4 << 20;

/// images nothing draws with any more that go in one batch, as each takes
/// the driver a while and a scene left behind leaves hundreds at once.
const LET_GO: usize = 8;

/// how many of the stale images go now, of room for so many: a share of a
/// long line of them goes past that, so that it can't grow without end.
fn going(stale: usize, room: usize) -> usize {
    let now = stale.min(room.max(stale / 64));
    if now < stale {
        crate::tally(2, 1);
    }
    now
}

/// batches a picture goes unused before it goes to make room for others,
/// when they take most of the room they may, otherwise they stay.
const REPLACED_IDLE: u64 = 60;

/// batches a picture read for a texture no longer drawn waits to be
/// uploaded before the memory it takes goes.
const WAITING_IDLE: u64 = 120;

/// batches pictures wait to be read and uploaded after the GPU had no
/// memory for one.
const REPLACING_PAUSE: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    /// the blend function register, when blending.
    blend: Option<u32>,
    /// the logic op, when one other than copy is in use.
    logic_op: Option<LogicOp>,
    /// red, green, blue and alpha writes, one bit each.
    mask: u32,
    depth: bool,
    vertex: VertexStage,
    /// the fragment shader's specialization constants, what decides its
    /// shape, the combiners, the units, lighting, the alpha test, depth.
    fragment: [u32; FRAGMENT_CONSTANTS],
}

impl PipelineKey {
    /// whether it runs the generic fragment shader.
    fn is_generic(&self) -> bool {
        self.fragment[FRAGMENT_CONSTANTS - 1] != 0
    }
}

/// the fragment shader's specialization constants, as raster.frag numbers
/// them, the last one making it the generic shader.
const FRAGMENT_CONSTANTS: usize = 30;

/// the generic fragment shader's specialization, which reads what the
/// others have as constants from the draw's registers.
const GENERIC: [u32; FRAGMENT_CONSTANTS] = {
    let mut constants = [0; FRAGMENT_CONSTANTS];
    constants[FRAGMENT_CONSTANTS - 1] = 1;
    constants
};

/// the generic fragment shader for a draw's constants. it keeps whether
/// lighting and the procedural texture are on as constants, a lot of code
/// it goes without when they are off, which costs a lot on a small GPU, and
/// which build of the shader it is.
fn generic(fragment: &[u32; FRAGMENT_CONSTANTS]) -> [u32; FRAGMENT_CONSTANTS] {
    let mut generic = GENERIC;
    generic[25] = fragment[25] & 0x400;
    generic[26] = fragment[26];
    generic[28] = fragment[28] & WRITES_DEPTH;
    generic
}

/// the bit of the depth mode constant for the build of raster.frag that
/// works depth out itself.
const WRITES_DEPTH: u32 = 4;

/// the state draws set as they go rather than their pipelines hold, when
/// the device can, so that draws differing only in it share a pipeline.
/// the generic pipelines are then few enough to make them all at the start,
/// rather than each on the draw that first needs it, which stalled the game
/// for as long as the driver took, up to a third of a second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Dynamic {
    /// blending on or off, its equation, and the color write mask.
    pub(crate) blend: bool,
    /// the logic op on or off, and which.
    pub(crate) logic_op: bool,
}

/// every generic pipeline a draw can need when the blend state is dynamic,
/// with the vertex stages that draws have.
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

/// what the PICA's blend function register asks for.
fn blend_equation(config: u32) -> vk::ColorBlendEquationEXT {
    let factor = |raw: u32| {
        if raw & 0xF == 15 {
            vk::BlendFactor::ONE
        } else {
            // the PICA numbers its factors the way Vulkan does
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

/// the build of raster.frag a pipeline runs, of the one leaving depth to
/// the rasterizer and the one working it out.
fn fragment_module([plain, writing]: [vk::ShaderModule; 2], key: &PipelineKey) -> vk::ShaderModule {
    if key.fragment[28] & WRITES_DEPTH != 0 {
        writing
    } else {
        plain
    }
}

/// what a draw's vertices go through on the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum VertexStage {
    /// triangles the CPU shaded and placed, raster.vert passing them on.
    Placed,
    /// the title's program interpreted, shade.vert.
    Interpreted,
    /// the title's program translated into a module of its own.
    Translated(vk::ShaderModule),
}

/// a program translated, by its fingerprint, its entry point and where
/// its outputs go, what the translation is made from.
type ProgramKey = (u64, u32, [u32; SEMANTICS]);

/// how far a program's translation got.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Translation {
    /// the compiler is on it.
    Pending,
    /// it stays interpreted.
    Failed,
    Done(vk::ShaderModule),
}

/// work for the compiler thread.
enum Job {
    /// a program to translate.
    Translate(ProgramKey, Arc<Program>),
    /// a pipeline to compile, with its vertex shader's module.
    Compile(PipelineKey, vk::ShaderModule),
}

/// what the compiler thread made of a job.
enum Made {
    /// the SPIR-V and the source it came from, which programs that run
    /// the same share a module by.
    Translated(ProgramKey, Result<(Vec<u32>, String), String>),
    Compiled(PipelineKey, Result<vk::Pipeline, String>),
}

/// the jobs waiting for the compiler threads, translations first, as they
/// are quick and pipelines wait for them, then the generic pipelines made at
/// the start, which draws fall back on, then the pipelines asked for last,
/// as those are what is being drawn now, and whether the threads should stop.
struct Queue {
    translations: VecDeque<Job>,
    generic: VecDeque<Job>,
    compiles: Vec<Job>,
    /// the pipelines of earlier runs, made when nothing else waits, and by
    /// no more of the threads than leaves one for what is asked for.
    warm: VecDeque<Job>,
    warm_running: usize,
    warm_limit: usize,
    warm_left: usize,
    warm_started: Option<std::time::Instant>,
    /// the keys of the pipelines asked for, those of earlier runs too, and
    /// how many were kept on disk. none when they are not kept.
    keys: Option<Vec<PipelineKey>>,
    keys_saved: usize,
    stopped: bool,
    /// pipelines compiled since the cache was last kept on disk, and when
    /// that was, which a thread with nothing else to do sees to.
    compiled: usize,
    saved: std::time::Instant,
}

/// threads translating programs and compiling pipelines, which takes the
/// driver up to seconds for one. draws go on meanwhile through pipelines
/// that draw the same, rather than stall.
struct Compiler {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    made: mpsc::Receiver<Made>,
    /// the jobs queued and not made yet.
    outstanding: usize,
    /// the pipelines asked for, each only once.
    asked: QuickSet<PipelineKey>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Compiler {
    /// the threads, compiling with a cache, a layout and a fragment shader
    /// that outlive them. a slow driver takes a long while over a scene's
    /// pipelines, which are drawn through the slower generic shader until
    /// then, so there is one for each core the emulation and the driver
    /// leave, up to three.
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
            translations: VecDeque::new(),
            generic: VecDeque::new(),
            compiles: Vec::new(),
            warm: VecDeque::new(),
            warm_running: 0,
            warm_limit: 1,
            warm_left: 0,
            warm_started: None,
            keys: (kept.is_some() && warms_pipelines()).then(Vec::new),
            keys_saved: 0,
            stopped: false,
            compiled: 0,
            saved: std::time::Instant::now(),
        };
        let queue = Arc::new((Mutex::new(waiting), Condvar::new()));
        let (sent, made) = mpsc::channel();
        let count = thread::available_parallelism().map_or(1, |cores| cores.get().saturating_sub(2).clamp(1, 3));
        queue.0.lock().unwrap_or_else(PoisonError::into_inner).warm_limit = count.saturating_sub(1).max(1);
        let threads = (0..count)
            .map_while(|_| {
                let (jobs, sent, device, kept) = (queue.clone(), sent.clone(), device.clone(), kept.clone());
                thread::Builder::new()
                    .name("shader compiler".into())
                    .spawn(move || { crate::threads::give_way(); compile(&jobs, &sent, &device, cache, kept.as_deref(), layout, fragments, dynamic, depth_format) })
                    .ok()
            })
            .collect();
        Compiler { queue, made, outstanding: 0, asked: QuickSet::default(), threads }
    }

    /// queues a generic pipeline ahead of the pipelines asked for, unless
    /// there are no threads, when it is not made until a draw needs it.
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

    /// queues the pipelines of earlier runs behind everything else, and
    /// has the keys kept from now on. their pipelines land in the map as
    /// the others do, before the game asks for them. the generic ones among
    /// them are kept too, but went ahead through send_generic.
    fn warm(&mut self, keys: Vec<PipelineKey>, mut job: impl FnMut(PipelineKey) -> Job) {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(kept) = waiting.keys.as_mut() else {
            return;
        };
        *kept = keys.clone();
        waiting.keys_saved = keys.len();
        let keys: Vec<PipelineKey> = keys.into_iter().filter(|key| !key.is_generic()).collect();
        if self.threads.is_empty() || keys.is_empty() {
            return;
        }
        log::info!("{} pipelines of earlier runs are made in the background", keys.len());
        let count = keys.len();
        crate::WARM_QUEUED[1].store(count, std::sync::atomic::Ordering::Relaxed);
        crate::WARM_LEFT[1].store(count, std::sync::atomic::Ordering::Relaxed);
        waiting.warm_left = count;
        waiting.warm_started = Some(std::time::Instant::now());
        waiting.warm.extend(keys.into_iter().map(&mut job));
        ready.notify_all();
        self.outstanding += count;
    }

    /// notes a pipeline the game asked for, to be kept for the next run.
    fn record(&self, key: PipelineKey) {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(keys) = waiting.keys.as_mut() {
            if keys.len() < MOST_KEYS && !matches!(key.vertex, VertexStage::Translated(_)) && !keys.contains(&key) {
                keys.push(key);
                ready.notify_one();
            }
        }
    }

    /// queues a job for the threads, or gives it back when there are none.
    fn send(&mut self, job: Job) -> Option<Job> {
        if self.threads.is_empty() {
            return Some(job);
        }
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        match job {
            Job::Translate(..) => waiting.translations.push_back(job),
            Job::Compile(..) => waiting.compiles.push(job),
        }
        ready.notify_one();
        self.outstanding += 1;
        None
    }

    /// waits for the jobs the threads are on and drops the rest, giving
    /// back the pipelines they made that no one took.
    fn finish(&mut self) -> Vec<vk::Pipeline> {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.stopped = true;
        waiting.translations.clear();
        waiting.generic.clear();
        waiting.compiles.clear();
        waiting.warm.clear();
        ready.notify_all();
        drop(waiting);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        // after the threads, which count down the jobs they were on
        for left in &crate::WARM_LEFT[1..] {
            left.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        let made = self.made.try_iter().filter_map(|made| match made {
            Made::Compiled(_, Ok(pipeline)) => Some(pipeline),
            _ => None,
        });
        made.collect()
    }
}

/// what a compiler thread does until it is told to stop, jobs as they come,
/// and keeping the cache on disk now and then when there are none.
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
) {
    let (queue, ready) = jobs;
    let lock = || queue.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let mut waiting = lock();
        let mut warmed = false;
        let mut fallback;
        let job = loop {
            if waiting.stopped {
                return;
            }
            fallback = waiting.translations.is_empty() && !waiting.generic.is_empty();
            if let Some(job) =
                waiting.translations.pop_front().or_else(|| waiting.generic.pop_front()).or_else(|| waiting.compiles.pop())
            {
                break job;
            }
            if waiting.warm_running < waiting.warm_limit {
                if let Some(job) = waiting.warm.pop_front() {
                    waiting.warm_running += 1;
                    warmed = true;
                    break job;
                }
            }
            if waiting.compiled == 0 && waiting.keys.as_ref().map_or(0, Vec::len) == waiting.keys_saved {
                waiting = ready.wait(waiting).unwrap_or_else(PoisonError::into_inner);
            } else if let Some(left) = SAVE_EVERY.checked_sub(waiting.saved.elapsed()).filter(|left| !left.is_zero()) {
                waiting = ready.wait_timeout(waiting, left).unwrap_or_else(PoisonError::into_inner).0;
            } else {
                // the others find nothing to keep meanwhile
                (waiting.compiled, waiting.saved) = (0, std::time::Instant::now());
                let keys = waiting.keys.clone();
                waiting.keys_saved = keys.as_ref().map_or(0, Vec::len);
                drop(waiting);
                if let Some(path) = kept {
                    save_pipeline_cache(device, cache, path);
                    if let Some(keys) = keys {
                        save_keys(&keys_path(path), &keys, dynamic);
                    }
                }
                waiting = lock();
            }
        };
        drop(waiting);
        let compiles = matches!(job, Job::Compile(..));
        let made = work(job, device, cache, layout, fragments, dynamic, depth_format);
        let mut waiting = lock();
        waiting.compiled += compiles as usize;
        if warmed {
            waiting.warm_running -= 1;
            waiting.warm_left -= 1;
            crate::WARM_LEFT[1].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            if waiting.warm_left == 0 {
                if let Some(started) = waiting.warm_started.take() {
                    log::info!("the pipelines of earlier runs are made, in {:.1} s", started.elapsed().as_secs_f64());
                }
            }
        }
        drop(waiting);
        if sent.send(made).is_err() {
            return;
        }
        // once a draw can take it in
        if fallback && crate::WARM_LEFT[2].fetch_sub(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            log::info!("the fallback pipelines are made");
        }
    }
}

/// a job done, on the compiler thread or, when waiting for it, on the
/// caller's.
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
            // a panic is a bug in the translation, which the interpreter
            // can cover for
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

/// a draw pipeline for a key, with its vertex and fragment shader modules,
/// drawing depth in the depth format given.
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
    crate::PIPELINES_COMPILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    // the shaded pipelines read their vertices out of a storage buffer
    let vertex_input = match key.vertex {
        VertexStage::Placed => vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes),
        _ => vk::PipelineVertexInputStateCreateInfo::default(),
    };
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    // depth comes from the fragment shader, what the CPU sends it has
    // been clipped already, what the GPU shades has z clipped to 0..w.
    // the images run bottom up, so a triangle wound counter-clockwise
    // with y up is wound clockwise to Vulkan, which culls per draw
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
    // SAFETY: every state the create info points at lives until it
    // returns
    unsafe { device.create_graphics_pipelines(cache, &[info], None) }
        .map(|pipelines| pipelines[0])
        .map_err(|(_, error)| format!("could not create a pipeline, {error}"))
}

pub struct Hardware {
    /// the device, maybe the presenter's too, kept until this lets go.
    _shared: Arc<SharedDevice>,
    /// the buffer of the last copy_drawn.
    point_staging: Option<Arc<Staging>>,
    /// whether the presenter shares the device, and shows screens straight
    /// from the images the GPU turns them upright into.
    direct: bool,
    device: ash::Device,
    push: ash::khr::push_descriptor::Device,
    /// whether descriptors are pushed, see uses_sets.
    pushes: bool,
    /// the batch's descriptor sets where they aren't.
    sets: SetPools,
    queue: vk::Queue,
    memory_types: vk::PhysicalDeviceMemoryProperties,
    uniform_alignment: u64,
    storage_alignment: u64,
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    /// the batches handed to the GPU that it may still be running, oldest
    /// first.
    in_flight: VecDeque<Frame>,
    /// command buffers, fences and rings free for the next batch.
    free: Vec<Frame>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    vertex_shader: vk::ShaderModule,
    fragment_shader: vk::ShaderModule,
    depth_fragment_shader: vk::ShaderModule,
    shade_shader: vk::ShaderModule,
    /// whether draws go to shade_shader.
    shades: bool,
    /// whether programs are translated rather than interpreted.
    translates: bool,
    /// what a surface's memory was read into last, the next read's buffer.
    scratch: Vec<u8>,
    /// the programs seen and how far their translation got.
    translated: QuickMap<ProgramKey, Translation>,
    /// the last draw's program and how far its translation got, which the
    /// next draw mostly shares, until the compiler brings anything in.
    last_translation: Option<(ProgramKey, Translation)>,
    /// the modules made, by their source, which programs differing only in
    /// words they never run share, and so their pipelines.
    modules: HashMap<String, vk::ShaderModule>,
    /// whether draws wait for their translations and pipelines rather than
    /// draw the same through others meanwhile.
    waits: bool,
    /// whether draws always go through the generic fragment shader, to
    /// compare the two.
    generic: bool,
    compiler: Compiler,
    /// what goes to crate::DRAW_PIPELINES.
    waited: [u64; 4],
    /// whether the device does logic ops.
    logic_ops: bool,
    /// the state draws set as they go, and what sets it.
    dynamic: Dynamic,
    blend_state: Option<ash::ext::extended_dynamic_state3::Device>,
    logic_op_state: Option<ash::ext::extended_dynamic_state2::Device>,
    /// where the batch copied programs, by their fingerprints.
    programs: QuickMap<u64, u64>,
    /// the blocks the last draw staged, its uniforms and what else its
    /// vertex shader read.
    uniforms: Block,
    shading: Block,
    pipelines: QuickMap<PipelineKey, vk::Pipeline>,
    /// the last pipeline a draw found made for its own key, which the next
    /// draw mostly shares. a pipeline stays in the map for good.
    last_pipeline: Option<(PipelineKey, vk::Pipeline)>,
    /// made the first time a display transfer runs here.
    transfer: Option<Compute>,
    /// made the first time a texture is read out of a depth buffer, with
    /// where the samples go on the way.
    depth: Option<Compute>,
    /// made the first time a scaled screen is captured.
    upright: Option<Compute>,
    /// the same writing an image, made the first time it is needed.
    upright_image: Option<Compute>,
    samples: Option<Local>,
    samplers: QuickMap<Filtering, vk::Sampler>,
    /// the furthest a sampler's bias reaches, past which a unit's is cut.
    max_bias: f32,
    /// the most samples anisotropic filtering takes, 1 for none.
    pub(super) anisotropy: f32,
    ring: Buffer,
    used: u64,
    /// vertex arrays kept across batches, how much of it they take, and
    /// the arrays draws read, by address and length, see kept.
    heap: Buffer,
    heap_used: u64,
    arrays: QuickMap<u64, Seen>,
    /// what the command buffer was last set to draw with.
    set: Set,
    /// what each binding of the draws' descriptor set was last pushed
    /// with in the command buffer, a view and a sampler or a buffer, where
    /// in it and how much. the rest keep theirs when a draw pushes some,
    /// the layout being the same for every draw.
    pushed: [Option<[u64; 3]>; BINDINGS],
    readback: Option<Buffer>,
    surfaces: Vec<Surface>,
    /// by the address of the decoded texels.
    textures: QuickMap<usize, Texture>,
    /// textures copied from surfaces, by what they are.
    copies: QuickMap<DrawnTexture, Copied>,
    /// texture pack pictures, by the hash of the textures they replace.
    replaced: HashMap<u64, Replaced>,
    /// the bytes those take, and how many they may, half the GPU's memory.
    replaced_bytes: u64,
    replaced_budget: u64,
    /// how many of them may stay, each being memory of its own, of which
    /// some drivers give out 4096 in all.
    replaced_most: usize,
    /// the bytes of those that are textures upscaled, and the most they may be.
    pub(super) upscaled_bytes: u64,
    pub(super) upscaled_budget: u64,
    /// how long this refresh spent uploading them, and how many
    /// bytes it uploaded.
    replacing: (std::time::Duration, u64),
    /// the buffers they were uploaded from, by batch, freed once it is done.
    staged: Vec<(u64, Buffer)>,
    /// the switches for pooled memory, the size budget and copying
    /// pictures on another thread.
    pooled_uploads: bool,
    /// the same memory for the game's own textures.
    pooled_textures: bool,
    upload_size_budget: bool,
    threaded_picture_copy: bool,
    /// the kept_arrays switch: off stages every array in the ring.
    kept_arrays: bool,
    /// device memory blocks pictures are carved from.
    picture_heap: std::cell::RefCell<Vec<HeapBlock>>,
    /// staging buffers the GPU is done with, kept for the next big picture.
    spare: Vec<Buffer>,
    /// pictures being copied to staging memory, by hash.
    copying: HashMap<u64, Copying>,
    films: Option<Films>,
    /// pictures put off for their size, by hash.
    deferred: std::collections::HashSet<u64>,
    /// the pictures of texts that more was written on since.
    outgrown: std::collections::HashSet<u64>,
    /// pictures asked for and not uploaded yet, by hash, with the batch
    /// they were last asked for in.
    waiting: HashMap<u64, (Arc<Material>, u64)>,
    /// the batch pictures are read and uploaded again from, after the GPU
    /// had no memory for one.
    replacing_from: u64,
    /// the widest or highest image the GPU makes.
    max_image_size: u32,
    /// what unused texture units sample.
    blank: Image,
    /// the tables' generation and where the batch copied them.
    tables: Option<((u64, u64, u64, Read), u64)>,
    /// a hash of each lighting table, with the generation it was taken
    /// at, and which tables those were.
    light_hashes: (u64, [(u64, u64); lighting::TABLES]),
    /// the sets of tables the batch copied and where, by the hashes of
    /// the lighting tables and the generations of the others.
    copied_tables: Vec<(TablesKey, u64)>,
    recording: bool,
    /// uploads waiting for a barrier before anything reads them.
    uploads: bool,
    /// the color and depth surfaces being rendered into.
    rendering: Option<(usize, Option<usize>)>,
    /// what the draws do for frame interpolation.
    pub(crate) pass: Pass,
    /// whether draws go into twins at all, which frame interpolation turns
    /// on for a title drawing a picture every other refresh.
    twins: bool,
    /// draws waiting to go into twins, after the rendering they follow ends,
    /// so that each run of draws into the same buffers renders into their
    /// twins once rather than once a draw.
    twin_draws: Vec<Recorded>,
    /// textures copied from twins, as copies has those from surfaces.
    twin_copies: QuickMap<DrawnTexture, Copied>,
    /// the batch the draw a draw in between follows staged its vertices
    /// and its indices in, and where, which the one in between reads too.
    twinned_inputs: Option<(u64, Staged, Staged, bool)>,
    batch: u64,
    name: String,
    /// twice how many times the console's resolution surfaces are drawn
    /// at, so 1 is half of it. see scaled.
    scale2: u32,
    /// what depth buffers are drawn into, DEPTH_FORMAT, or where the GPU
    /// can't, FLOAT_DEPTH_FORMAT.
    depth_format: vk::Format,
    /// whether the GPU can blit the color format, which scaling needs.
    blits: bool,
    /// whether it can blit the depth format too. Intel's drivers for
    /// Windows can't blit into it, so there a depth buffer is scaled on the
    /// CPU on its way to and from memory, which is rare, and it has no image
    /// at the console's resolution.
    depth_blits: bool,
    timing: Option<Timing>,
    barriers: u64,
    /// whether anything that writes memory was recorded since the last
    /// barrier, without which another one adds nothing.
    unfenced: bool,
    /// the tile_passes switch: full clears happen as a pass loads, draws to
    /// other buffers wait for the open pass to end, and passes wait only for
    /// what their fragments read. after Pocket Native's Vulkan renderer (MIT).
    pub(super) tile_passes: bool,
    /// surfaces waiting to be cleared whole, by the next pass into them or
    /// before anything else uses them.
    clears: Vec<(usize, vk::ClearValue)>,
    /// draws into other buffers than those of the open pass, see record_or_hold.
    held: Vec<Recorded>,
    renderings: u64,
    draws: u64,
    /// the ambient occlusion of the top screen's scene, when it is on.
    occlusion: Option<occlusion::Occlusion>,
    /// the pipelines compiled before, kept on disk between runs, so a
    /// combination of fragment stages seen once does not stall again.
    pipeline_cache: vk::PipelineCache,
    /// the file they are kept in, none for nowhere.
    kept_pipelines: Option<Arc<std::path::Path>>,
}

impl Hardware {
    /// on a device of its own, keeping no pipelines, as the tests draw.
    #[cfg(test)]
    pub fn new() -> Result<Hardware, String> {
        Hardware::with_device(Arc::new(own_device()?), false, None)
    }

    /// draws with a device made by render_device, which the presenter may
    /// share, and then shows screens straight from the GPU when direct. the
    /// pipelines it compiles are kept in the file given.
    pub fn with_device(shared: Arc<SharedDevice>, direct: bool, kept_pipelines: Option<std::path::PathBuf>) -> Result<Hardware, String> {
        let kept_pipelines: Option<Arc<std::path::Path>> = kept_pipelines.map(Into::into);
        let (instance, device, physical, family) = (shared.instance.clone(), shared.device.clone(), shared.physical, shared.family);
        let (logic_ops, statistics, dynamic) = (shared.logic_ops, shared.statistics, shared.dynamic);
        let most_samples = anisotropy().min(shared.anisotropy);
        // SAFETY: the physical device came from this instance
        let properties = unsafe { instance.get_physical_device_properties(physical) };
        let name = properties.device_name_as_c_str().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let push = ash::khr::push_descriptor::Device::new(&instance, &device);
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        // SAFETY: the physical device came from this instance, both Vulkan 1.3
        unsafe { instance.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut driver)) };
        // ZAKURO_DESCRIPTOR_SETS=1 or 0 to tell the two apart
        let chosen = crate::backend::renderer_options()
            .map_or_else(|| std::env::var("ZAKURO_DESCRIPTOR_SETS").ok().map(|v| v != "0"), |options| options.descriptor_sets);
        let mut pushes = !uses_sets(chosen, driver.driver_id);
        // the layouts are made for one or the other, so this is where a
        // device without room for the pools can still go back to pushes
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

        // SAFETY: everything below is made from the device just created,
        // with create infos that live as long as each call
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

            // the fragment stages', then the program, what else it reads and
            // the inputs of the vertex shader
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
            // ZAKURO_DEPTH_BLITS=0 scales depth buffers the other way all the
            // same, to tell the two apart
            let depth_blits = blits_into(depth_format) && crate::backend::renderer_options().map_or_else(|| std::env::var("ZAKURO_DEPTH_BLITS").map_or(true, |v| v != "0"), |options| options.depth_blits);
            if !depth_blits {
                log::info!("the GPU can't blit depth buffers, they are scaled on the CPU on their way to and from memory");
            }
            let timestamps = instance.get_physical_device_queue_family_properties(physical)[family as usize].timestamp_valid_bits > 0;
            // the driver checks the data is for this GPU and ignores it if not
            let saved = kept_pipelines.as_deref().and_then(read_pipeline_cache).unwrap_or_default();
            let pipeline_cache = device
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&saved), None)
                .or_else(|_| device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None))
                .map_err(vk_error("create a pipeline cache"))?;
            let compiler = Compiler::start(device.clone(), pipeline_cache, kept_pipelines.clone(), layout, [fragment_shader, depth_fragment_shader], dynamic, depth_format);
            let blend_state = dynamic.blend.then(|| ash::ext::extended_dynamic_state3::Device::new(&instance, &device));
            let logic_op_state = dynamic.logic_op.then(|| ash::ext::extended_dynamic_state2::Device::new(&instance, &device));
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
                // shading on the CPU instead, to tell the two apart. an
                // integrated GPU does worse at it than the CPU, its draws
                // read each vertex's inputs and uniforms out of storage
                // buffers, a load after another. ZAKURO_GPU_SHADERS=1 has
                // it shade all the same
                shades: crate::backend::renderer_options().map_or_else(|| match (std::env::var_os("ZAKURO_CPU_SHADERS"), std::env::var_os("ZAKURO_GPU_SHADERS")) {
                    (Some(_), _) => false,
                    (None, Some(_)) => true,
                    (None, None) => properties.device_type != vk::PhysicalDeviceType::INTEGRATED_GPU,
                }, |options| options.gpu_shaders.unwrap_or(properties.device_type != vk::PhysicalDeviceType::INTEGRATED_GPU)),
                // interpreting them all instead, to tell the two apart
                translates: crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_INTERPRET_SHADERS").is_none(), |options| options.translate_shaders),
                scratch: Vec::new(),
                translated: QuickMap::default(),
                last_translation: None,
                modules: HashMap::new(),
                // to draw through the pipeline made for each draw from the
                // first on, as the tests do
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
                transfer: None,
                depth: None,
                upright: None,
                upright_image: None,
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
                // half the GPU's own memory, up to 4 GiB, and a quarter, up
                // to 2, of an integrated one's, which is the computer's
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
                pooled_textures: crate::backend::renderer_options().is_some_and(|options| options.pooled_uploads && options.pooled_textures),
                upload_size_budget: crate::backend::renderer_options().map_or(true, |options| options.upload_size_budget),
                threaded_picture_copy: crate::backend::renderer_options().map_or(true, |options| options.threaded_picture_copy),
                kept_arrays: crate::backend::renderer_options().map_or(true, |options| options.kept_arrays),
                picture_heap: std::cell::RefCell::new(Vec::new()),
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
                // the queue has to count time for timestamps to mean anything
                timing: (std::env::var_os("ZAKURO_GPU_TIMES").is_some() && timestamps).then(|| Timing {
                        period: properties.limits.timestamp_period as f64,
                        pools: HashMap::new(),
                        current: Work::Other,
                        totals: [0.0; WORK_NAMES.len()],
                        batches: 0,
                        barriers: 0,
                        renderings: 0,
                        draws: 0,
                        statistics: statistics.then(HashMap::new),
                        counts: [0; 4],
                        waited: [(0.0, 0); 2],
                    }),
                barriers: 0,
                unfenced: true,
                tile_passes: crate::backend::renderer_options().map_or(true, |options| options.tile_passes),
                clears: Vec::new(),
                held: Vec::new(),
                renderings: 0,
                draws: 0,
                occlusion: occlusion::Occlusion::wanted(&instance, physical, depth_format),
                pipeline_cache,
                kept_pipelines,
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

    /// has the compiler make the generic pipelines, while the title starts,
    /// then those of earlier runs. a draw that needs a generic one before it
    /// is made makes it itself. where the pipelines hold some of the blend
    /// state there are too many generic ones to make them all, those that
    /// earlier runs drew through are made instead.
    fn start_pipelines(&mut self) {
        let (dynamic, shades) = (self.dynamic, self.shades);
        let mut keys = match &self.kept_pipelines {
            Some(path) if warms_pipelines() => read_keys(&keys_path(path), dynamic),
            _ => Vec::new(),
        };
        // an interpreted key is of no use to a run that does not shade
        keys.retain(|key| shades || key.vertex == VertexStage::Placed);
        let mut fallbacks = if dynamic.blend { generic_keys(shades) } else { Vec::new() };
        for key in keys.iter().filter(|key| key.is_generic()) {
            if !fallbacks.contains(key) {
                fallbacks.push(*key);
            }
        }
        log::info!("{} fallback pipelines are made at the start, dynamic blend {} logic op {}", fallbacks.len(), dynamic.blend, dynamic.logic_op);
        crate::WARM_QUEUED[2].store(fallbacks.len(), std::sync::atomic::Ordering::Relaxed);
        for key in fallbacks {
            let module = self.vertex_module(key.vertex);
            self.compiler.send_generic(Job::Compile(key, module));
        }
        let modules = [self.vertex_shader, self.shade_shader];
        self.compiler.warm(keys, |key| Job::Compile(key, if key.vertex == VertexStage::Placed { modules[0] } else { modules[1] }));
    }

    /// the GPU it draws with.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// whether it runs vertex shaders.
    pub(crate) fn shades(&self) -> bool {
        self.shades
    }

    /// twice how many times the console's resolution it draws at, 1 for half.
    pub fn scale2(&self) -> u32 {
        self.scale2
    }

    /// draws at a multiple of the console's resolution, 0 for half of it,
    /// before anything is drawn, when the GPU can scale surfaces, and says
    /// the one it took, twice over as scale2.
    pub fn set_scale(&mut self, scale: u32) -> u32 {
        if self.surfaces.is_empty() && self.blits {
            self.scale2 = scale2_for(scale, self.depth_blits, self.max_image_size);
        }
        self.scale2
    }

    /// a host visible buffer, mapped for as long as it lives. one the host
    /// reads back from is cached, reading uncached memory is slow.
    fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, readback: bool) -> Result<Buffer, String> {
        // SAFETY: plain object creation on our device
        unsafe {
            let buffer = self
                .device
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                )
                .map_err(vk_error("create a buffer"))?;
            let requirements = self.device.get_buffer_memory_requirements(buffer);
            let visible = vk::MemoryPropertyFlags::HOST_VISIBLE;
            let allocated = if readback {
                self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_CACHED)
                    .or_else(|_| self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_COHERENT))
            } else {
                self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_COHERENT)
            };
            // what was made goes again when a later step fails
            let (memory, flags) = match allocated {
                Ok(allocated) => allocated,
                Err(error) => {
                    self.device.destroy_buffer(buffer, None);
                    return Err(error);
                }
            };
            let mapped = self.device.bind_buffer_memory(buffer, memory, 0).map_err(vk_error("bind buffer memory")).and_then(|()| {
                self.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(vk_error("map memory"))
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

    /// memory with at least flags, and the flags it really has.
    fn allocate(
        &self,
        requirements: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<(vk::DeviceMemory, vk::MemoryPropertyFlags), String> {
        let types = &self.memory_types.memory_types[..self.memory_types.memory_type_count as usize];
        let index = types
            .iter()
            .enumerate()
            .position(|(i, t)| requirements.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(flags))
            .ok_or("no memory type fits")?;
        let start = std::time::Instant::now();
        // SAFETY: an allocation of a type the device reported
        let memory = unsafe {
            self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index as u32),
                None,
            )
        }
        .map_err(vk_error("allocate memory"))?;
        crate::tally(5, 1);
        crate::tally(6, start.elapsed().as_micros() as u64);
        Ok((memory, types[index].property_flags))
    }

    /// an image in device memory, put in the general layout by the batch
    /// being recorded, which it never leaves.
    fn image(&self, width: u32, height: u32, format: vk::Format, usage: vk::ImageUsageFlags, aspect: vk::ImageAspectFlags) -> Result<Image, String> {
        self.image_levels(width, height, 1, format, usage, aspect)
    }

    /// the same with levels sizes, each half the last.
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

    /// memory for an image carved from a pooled block, with the offset in
    /// it and whether it is pooled, otherwise memory of its own.
    fn image_memory(&self, requirements: vk::MemoryRequirements) -> Result<(vk::DeviceMemory, u64, bool), String> {
        let flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let types = &self.memory_types.memory_types[..self.memory_types.memory_type_count as usize];
        let index = types.iter().enumerate().position(|(i, t)| requirements.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(flags));
        let (Some(index), true) = (index, requirements.size <= POOL_BLOCK) else {
            return self.allocate(requirements, flags).map(|(memory, _)| (memory, 0, false));
        };
        let mut heap = self.picture_heap.borrow_mut();
        for block in heap.iter_mut().filter(|block| block.kind == index as u32) {
            if let Some(at) = carve(&mut block.free, requirements.size, requirements.alignment) {
                return Ok((block.memory, at, true));
            }
        }
        let start = std::time::Instant::now();
        // SAFETY: an allocation of a type the device reported
        let made = unsafe {
            self.device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(POOL_BLOCK).memory_type_index(index as u32), None)
        };
        crate::tally(7, 1);
        crate::tally(8, start.elapsed().as_micros() as u64);
        let Ok(memory) = made else {
            drop(heap);
            return self.allocate(requirements, flags).map(|(memory, _)| (memory, 0, false));
        };
        let mut block = HeapBlock { memory, kind: index as u32, size: POOL_BLOCK, free: vec![(0, POOL_BLOCK)] };
        let at = carve(&mut block.free, requirements.size, requirements.alignment).unwrap_or(0);
        heap.push(block);
        Ok((memory, at, true))
    }

    /// gives pooled memory back, and a block wholly free goes unless it is
    /// the only such one. ponytail: that one stays, 64 MB held for good.
    fn pool_free(&self, memory: vk::DeviceMemory, at: u64, size: u64) {
        let mut heap = self.picture_heap.borrow_mut();
        let Some(index) = heap.iter().position(|block| block.memory == memory) else { return };
        uncarve(&mut heap[index].free, at, size);
        if surplus(&heap, index) {
            // SAFETY: nothing is carved from it, and the GPU is done with what was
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
        debug_assert!(self.rendering.is_none(), "an image made inside a pass");
        // SAFETY: plain object creation on our device, and a barrier into
        // the command buffer being recorded
        unsafe {
            let image = self
                .device
                .create_image(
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
                )
                .map_err(vk_error("create an image"))?;
            let requirements = self.device.get_image_memory_requirements(image);
            // what was made goes again when a later step fails
            let made = if pooled {
                self.image_memory(requirements)
            } else {
                self.allocate(requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL).map(|(memory, _)| (memory, 0, false))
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
            let view = self.device.bind_image_memory(image, memory, at).map_err(vk_error("bind image memory")).and_then(|()| {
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
            });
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
        crate::tally(1, 1);
        // SAFETY: only called once the GPU is done with the image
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
            // SAFETY: the command buffer is not in use, the last batch was
            // waited for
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
            self.start_timing()?;
            // the batch before may still be running
            self.unfenced = true;
            self.barrier();
        }
        Ok(())
    }

    /// stamps the start of a batch, when its time is being measured.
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
                // SAFETY: a pool of ours, made once per command buffer
                let pool = unsafe { self.device.create_query_pool(&info, None) }.map_err(vk_error("create a query pool"))?;
                timing.pools.insert(commands, (pool, Vec::new()));
                pool
            }
        };
        timing.current = Work::Other;
        // SAFETY: recording, outside rendering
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
                    // SAFETY: a pool of ours, made once per command buffer
                    let pool = unsafe { self.device.create_query_pool(&info, None) }.map_err(vk_error("create a query pool"))?;
                    statistics.insert(commands, pool);
                    pool
                }
            };
            // SAFETY: recording, outside rendering, ended before submitting
            unsafe {
                self.device.cmd_reset_query_pool(commands, pool, 0, 1);
                self.device.cmd_begin_query(commands, pool, 0, vk::QueryControlFlags::empty());
            }
        }
        Ok(())
    }

    /// the GPU starts on another kind of work, the time since the last
    /// stamp goes to the kind before. ended stamps the end of the batch.
    fn mark(&mut self, work: Work, ended: bool) {
        let commands = self.commands;
        let Some(timing) = &mut self.timing else { return };
        if !self.recording || (timing.current == work && !ended) {
            return;
        }
        if let Some((pool, marks)) = timing.pools.get_mut(&commands) {
            if (marks.len() as u32) + 1 < TIMESTAMPS {
                // SAFETY: recording, the query was reset when the batch began
                unsafe { self.device.cmd_write_timestamp2(commands, vk::PipelineStageFlags2::ALL_COMMANDS, *pool, marks.len() as u32 + 1) };
                marks.push(timing.current);
            }
        }
        timing.current = work;
    }

    /// adds up a finished batch's times, and logs them every so many.
    fn add_times(&mut self, commands: vk::CommandBuffer) -> Result<(), String> {
        let barriers = std::mem::take(&mut self.barriers);
        let renderings = std::mem::take(&mut self.renderings);
        let draws = std::mem::take(&mut self.draws);
        let Some(timing) = &mut self.timing else { return Ok(()) };
        let Some((pool, marks)) = timing.pools.get_mut(&commands) else { return Ok(()) };
        if !marks.is_empty() {
            let mut stamps = vec![0u64; marks.len() + 1];
            // SAFETY: the batch finished, its fence was waited for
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
            // SAFETY: the batch finished, its fence was waited for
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
        timing.renderings += renderings;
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
                "GPU over {TIMED_BATCHES} batches: {total:.1} ms, {}, {} barriers, {} render passes, {} draws{shaded}, \
                 the host waited {room:.1} ms for room {rooms} times and {done:.1} ms for work done {dones} times",
                parts.join(", "),
                timing.barriers,
                timing.renderings,
                timing.draws
            );
            timing.waited = [(0.0, 0); 2];
            timing.totals = [0.0; WORK_NAMES.len()];
            timing.batches = 0;
            timing.barriers = 0;
            timing.renderings = 0;
            timing.draws = 0;
            timing.counts = [0; 4];
        }
        Ok(())
    }

    /// makes everything recorded so far visible to everything after it,
    /// unless nothing was recorded since the last time.
    fn barrier(&mut self) {
        self.barrier_before(vk::PipelineStageFlags2::ALL_COMMANDS);
    }

    /// the barrier before a pass. its vertices read nothing the GPU wrote, so
    /// a GPU that draws in tiles can sort them while the pass before still runs.
    /// the next full barrier waits for all that came before this one too.
    fn pass_barrier(&mut self) {
        self.barrier_before(match self.tile_passes {
            true => {
                vk::PipelineStageFlags2::FRAGMENT_SHADER
                    | vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS
                    | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
            }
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
        // what it takes is timed on its own, then the work before goes on
        let work = self.timing.as_ref().map(|timing| timing.current);
        self.mark(Work::Barrier, false);
        // SAFETY: recording is on whenever this is called
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&barrier)) };
        if let Some(work) = work {
            self.mark(work, false);
        }
    }

    /// ends the rendering, and does all that waits for it, before anything
    /// else reads or writes what is drawn into.
    fn end_rendering(&mut self) {
        self.end_passes();
        if !self.clears.is_empty() {
            self.clear_waiting();
        }
    }

    /// records the clears no pass did as it began.
    fn clear_waiting(&mut self) {
        self.barrier();
        self.unfenced = true;
        self.uploads = true;
        for (index, value) in std::mem::take(&mut self.clears) {
            let surface = &self.surfaces[index];
            let range = |aspect| [vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(1).layer_count(1)];
            // SAFETY: recording, outside rendering, on an image in the
            // general layout that allows transfers into it, with the field
            // of the value its kind was made with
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

    /// records a draw into the open pass, or holds it back while that one
    /// draws into buffers of its own. a title going back and forth between
    /// two buffers then has a pass for each rather than one every time.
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
            // the clears wait on, this pass may do them
            self.end_passes();
            self.pass_barrier();
            self.begin_rendering(recorded.color, recorded.depth);
        }
        self.record(&recorded);
    }

    /// ends the rendering, then records the draws held back during it, a
    /// pass for each of their buffers, and those waiting to go into twins.
    fn end_passes(&mut self) {
        self.end_pass();
        while let Some(first) = self.held.first() {
            let into = (first.color, first.depth);
            let (now, later) = std::mem::take(&mut self.held).into_iter().partition(|held| (held.color, held.depth) == into);
            self.held = later;
            self.pass_barrier();
            self.begin_rendering(into.0, into.1);
            let now: Vec<Recorded> = now;
            for recorded in &now {
                self.record(recorded);
            }
            self.end_pass();
        }
        if !self.twin_draws.is_empty() {
            self.draw_twins();
        }
    }

    fn end_pass(&mut self) {
        if self.rendering.take().is_some() {
            // SAFETY: rendering was begun in this command buffer
            unsafe { self.device.cmd_end_rendering(self.commands) };
        }
    }

    /// records the draws waiting to go into twins, each run of them into
    /// the same buffers in a rendering of its own. what they read was made
    /// before the rendering they follow, behind its barrier, and nothing
    /// else wrote the twins since.
    fn draw_twins(&mut self) {
        let draws = std::mem::take(&mut self.twin_draws);
        let mut into = None;
        for recorded in &draws {
            let buffers = (recorded.color, recorded.depth);
            if into != Some(buffers) {
                if into.take().is_some() {
                    // SAFETY: begun below in this command buffer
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
                self.begin_rendering_into(recorded.color, color, depth, (None, None));
                into = Some(buffers);
            }
            self.record(recorded);
        }
        if into.is_some() {
            // SAFETY: begun above in this command buffer
            unsafe { self.device.cmd_end_rendering(self.commands) };
        }
        self.unfenced = true;
        self.twin_draws = draws;
        self.twin_draws.clear();
    }

    /// room for size bytes in the ring, where it starts.
    fn stage(&mut self, size: u64, align: u64) -> Result<u64, String> {
        let offset = self.used.next_multiple_of(align);
        if offset + size > self.ring.size {
            return Err(format!("a draw needs {size} more bytes than a batch has"));
        }
        self.used = offset + size;
        Ok(offset)
    }

    /// where the batch holds a block's words, staged here unless they are
    /// the words of the last block of its kind, which draws in a row mostly
    /// share, the GPU reading those again. the ring is memory the CPU
    /// writes past its caches, slower than gathering the words and
    /// comparing them, and it takes a run of whole lines best, so the words
    /// go in at once.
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
        // SAFETY: the ring is mapped for its whole size and stage kept the
        // range inside it, the GPU is not reading it while this batch is
        // being recorded
        unsafe { std::slice::from_raw_parts_mut(self.ring.mapped.add(offset as usize), size as usize) }
    }

    /// the surface for a guest buffer, matching guest memory.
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

    /// the surface for a guest buffer, matching guest memory over the rows
    /// of memory given, or all of them.
    /// clears rows of memory of a surface to one pixel, on the GPU.
    fn clear_rows(&mut self, index: usize, rows: (u32, u32), pixel: &[u8]) -> Result<(), String> {
        self.begin()?;
        self.mark(Work::Clear, false);
        self.end_rendering();
        self.barrier();
        self.clear_rows_of(index, self.surface_view(index, false), rows, pixel);
        // and in between, where it has a twin
        if self.surfaces[index].twinned {
            self.clear_rows_of(index, self.surface_view(index, true), rows, pixel);
        }
        self.uploads = true;
        Ok(())
    }

    /// records clearing rows of a surface's image or its twin's.
    fn clear_rows_of(&mut self, index: usize, view: vk::ImageView, rows: (u32, u32), pixel: &[u8]) {
        let surface = &self.surfaces[index];
        let (width, height, kind) = (surface.width, surface.height, surface.kind);
        let scale2 = self.scale2;
        self.renderings += 1;
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::GENERAL)
            .load_op(vk::AttachmentLoadOp::LOAD)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let area = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: vk::Extent2D { width: scaled(width, scale2), height: scaled(height, scale2) } };
        let info = vk::RenderingInfo::default().render_area(area).layer_count(1);
        let (info, clear) = match kind {
            Kind::Color(format) => {
                let rgba = format.decode(pixel).map(|c| c as f32 / 255.0);
                let clear = vk::ClearAttachment::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .color_attachment(0)
                    .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: rgba } });
                (info.color_attachments(&attachment), clear)
            }
            Kind::Depth(sample) => {
                let (depth, stencil) = match sample {
                    2 => (((u16::from_le_bytes([pixel[0], pixel[1]]) as u64 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32, 0),
                    3 => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), 0),
                    _ => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), pixel[3] as u32),
                };
                let value = vk::ClearDepthStencilValue { depth: float_depth(depth), stencil };
                let clear = vk::ClearAttachment::default()
                    .aspect_mask(vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL)
                    .clear_value(vk::ClearValue { depth_stencil: value });
                (info.depth_attachment(&attachment[0]).stencil_attachment(&attachment[0]), clear)
            }
        };
        // rows of memory run down from the window's top, which is the
        // image's last row
        let rect = [vk::ClearRect::default()
            .rect(vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: scaled(height - rows.1, scale2) as i32 },
                extent: vk::Extent2D { width: scaled(width, scale2), height: scaled(height - rows.0, scale2) - scaled(height - rows.1, scale2) },
            })
            .layer_count(1)];
        // SAFETY: recording, outside rendering, on an image in the general
        // layout made to be rendered into, the rectangle inside it
        unsafe {
            self.unfenced = true;
            self.device.cmd_begin_rendering(self.commands, &info);
            self.device.cmd_clear_attachments(self.commands, &[clear], &rect);
            self.device.cmd_end_rendering(self.commands);
        }
    }

    /// the height of the tallest surface of a kind at an address and width,
    /// at least height, the one a draw of that height goes into.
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
                // making an image records a barrier, which can't go in a pass
                self.end_passes();
                let (format, usage, aspect) = surface_image(kind, self.depth_format);
                let image = self.image(scaled(width, self.scale2), scaled(height, self.scale2), format, usage | self.occlusion_usage(kind), aspect)?;
                let native = match self.scale2 {
                    2 => None,
                    // scaled on the CPU on its way to and from memory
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
                });
                // none is ever let go, so the last line tells how many there are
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
        // what another surface over the same memory drew has to reach guest
        // memory before this one reads it, where this one is used
        let size = self.surfaces[index].size();
        let row = self.surfaces[index].row_bytes();
        let (from, to) = rows.map_or((addr, size), |(start, end)| (addr + start * row, (end - start) * row));
        let others: Vec<usize> = (0..self.surfaces.len())
            .filter(|&i| i != index && self.surfaces[i].dirty_overlaps(from, to))
            .collect();
        if !others.is_empty() {
            let t = std::time::Instant::now();
            let done = self.write_back(memory, others);
            note_caller(Caller::Rows, t);
            done?;
            self.begin()?;
        }
        // into the last lookup's buffer, a surface's worth of bytes allocated
        // for each costs more than reading them. compared in place where
        // memory is in one piece, most lookups find nothing changed
        let mut bytes = std::mem::take(&mut self.scratch);
        let whole = 0..size as usize;
        // bytes a fill wrote can hold what the shadow does, and still be
        // newer than the image
        let stale = self.surfaces[index].stale.is_some();
        // and none at all where nothing wrote over them since memory last
        // held what the shadow does, a frame's buffers are megabytes
        let unchanged = !stale && self.surfaces[index].watch.is_some_and(|watch| memory.unchanged(addr, size, watch));
        let same = unchanged
            || (!stale && memory.slice(addr, size as usize).is_some_and(|now| self.surfaces[index].shadows(whole.clone(), now)));
        if !same {
            bytes.resize(size as usize, 0);
            memory.read(addr, &mut bytes);
        }
        if !same && (stale || !self.surfaces[index].shadows(whole, &bytes)) {
            if self.surfaces[index].dirty.is_some() {
                // memory changed beside rows the GPU drew and it lacks, which
                // an upload alone would lose. they come down first, along
                // with what changed
                let t = std::time::Instant::now();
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
            // memory holds what the shadow does now, until something writes
            // over it
            self.surfaces[index].watch = memory.watch(addr, size);
        }
        // a flush above can have dropped what was checked before
        let known = known.filter(|_| self.surfaces[index].checked);
        self.surfaces[index].checked = true;
        self.surfaces[index].checked_rows = joined(known, asked);
        Ok(index)
    }

    /// about the memory the surfaces' images and shadows take.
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

    /// the GPU drew rows of a surface, which other surfaces over the same
    /// memory hold older, the next use of one looks at memory again, after
    /// what this one drew is written back. the other buffer of the same draw
    /// is left alone, titles pack color and depth next to each other.
    fn overdrawn(&mut self, index: usize, (start, end): (u32, u32), pair: Option<usize>) {
        let s = &self.surfaces[index];
        let row = s.row_bytes();
        // whole rows of tiles, as a draw changes tiled memory
        let (start, end) = (start / 8 * 8, end.div_ceil(8).saturating_mul(8).min(s.height));
        let (addr, len) = (s.addr + start * row, end.saturating_sub(start) * row);
        for i in 0..self.surfaces.len() {
            if i != index && Some(i) != pair && self.surfaces[i].overlaps(addr, len) {
                self.surfaces[i].checked = false;
            }
        }
    }

    /// starts the next emulated refresh's texture upload budget.
    pub(crate) fn refresh_done(&mut self) {
        self.replacing = (std::time::Duration::ZERO, 0);
        // every half a minute or so, for sessions without a hitch line
        static REFRESHES: AtomicU32 = AtomicU32::new(0);
        if REFRESHES.fetch_add(1, Ordering::Relaxed) % 1800 == 1799 {
            log::info!("texture work {}", crate::texture_work());
        }
    }

    /// whether draws go into twins.
    pub(crate) fn twins(&self) -> bool {
        self.twins
    }

    /// draws pictures in between into twins of the surfaces from now on,
    /// for frame interpolation, or stops, the twins no longer different.
    pub(crate) fn set_twins(&mut self, twins: bool) {
        if !twins {
            // what waits for them goes first, it may draw into them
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

    /// whether a texture is rows of a surface with a twin.
    fn reads_twin(&self, texture: &DrawnTexture) -> bool {
        self.texture_source(texture).is_some_and(|(index, _)| self.surfaces[index].twinned)
    }

    /// gives a surface a twin holding what the surface does, before a draw
    /// in between goes into it.
    fn make_twin(&mut self, index: usize) -> Result<(), String> {
        if self.surfaces[index].twinned {
            return Ok(());
        }
        self.begin()?;
        self.end_rendering();
        let (width, height, kind) = {
            let s = &self.surfaces[index];
            (scaled(s.width, self.scale2), scaled(s.height, self.scale2), s.kind)
        };
        if self.surfaces[index].twin.is_none() {
            let (format, usage, aspect) = surface_image(kind, self.depth_format);
            let image = self.image(width, height, format, usage | self.occlusion_usage(kind), aspect)?;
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
        // SAFETY: recording, outside rendering, between two images of the
        // same size and format in the general layout made for transfers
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

    /// copies a guest buffer's bytes into its surface.
    fn upload(&mut self, index: usize, bytes: &[u8]) -> Result<(), String> {
        self.end_rendering();
        // what drew into or cleared the surface's image in this batch comes
        // first, the copy can go straight into the image it draws in
        self.barrier();
        self.mark(Work::Upload, false);
        let (width, height, kind, tiled) = {
            let s = &self.surfaces[index];
            (s.width, s.height, s.kind, s.tiled)
        };
        let pixels = (width * height) as u64;
        let image = self.surfaces[index].native.as_ref().unwrap_or(&self.surfaces[index].image).image;
        let extent = vk::Extent3D { width, height, depth: 1 };
        let region = |offset: u64, aspect: vk::ImageAspectFlags| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                .image_extent(extent)
        };
        match kind {
            Kind::Color(format) => {
                let offset = self.stage(pixels * 4, 16)?;
                decode_color(format, tiled, (width, height), bytes, self.ring(offset, pixels * 4));
                let regions = [region(offset, vk::ImageAspectFlags::COLOR)];
                // SAFETY: recording, and the regions lie inside the ring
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
                // a depth buffer with no image at the console's resolution
                // goes straight to its scaled one, scaled here the way a blit
                // up scales, through a buffer of its own when that is more
                // than the ring takes
                let n = if self.surfaces[index].native.is_some() { 1 } else { self.scale2 / 2 };
                if n > 1 {
                    values = scale_up(&values, width, height, n);
                    stencil = scale_up(&stencil, width, height, n);
                }
                let texels = values.len() as u64;
                let in_ring = n == 1 || (texels * 5 <= RING_PICTURE && self.used + texels * 5 + 16 <= RING_FLUSH);
                let (buffer, depths, staging) = if in_ring {
                    (self.ring.buffer, self.stage(texels * 5, 16)?, None)
                } else {
                    let staging = self.buffer(texels * 5, vk::BufferUsageFlags::TRANSFER_SRC, false)?;
                    (staging.buffer, 0, Some(staging))
                };
                let stencils = depths + texels * 4;
                let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
                let out = match &staging {
                    Some(staging) => {
                        // SAFETY: the buffer is mapped for its whole size,
                        // texels * 5 bytes, and the GPU has not seen it yet
                        unsafe { std::slice::from_raw_parts_mut(staging.mapped, (texels * 5) as usize) }
                    }
                    None => self.ring(depths, texels * 5),
                };
                let (words, bytes) = out.split_at_mut((texels * 4) as usize);
                for (word, &value) in words.as_chunks_mut::<4>().0.iter_mut().zip(&values) {
                    *word = if floats { float_depth(value).to_bits() } else { value }.to_le_bytes();
                }
                bytes.copy_from_slice(&stencil);
                let extent = vk::Extent3D { width: width * n, height: height * n, depth: 1 };
                let regions = [region(depths, vk::ImageAspectFlags::DEPTH).image_extent(extent), region(stencils, vk::ImageAspectFlags::STENCIL).image_extent(extent)];
                // SAFETY: as above, the regions lie inside the ring or the
                // buffer made for them
                unsafe {
                    self.unfenced = true;
                    self.device.cmd_copy_buffer_to_image(self.commands, buffer, image, vk::ImageLayout::GENERAL, &regions)
                };
                if let Some(staging) = staging {
                    self.staged.push((self.batch, staging));
                }
            }
        }
        if self.scale2 != 2 {
            self.barrier();
            self.blit(index, true);
        }
        self.uploads = true;
        // what memory holds is the same in between
        self.surfaces[index].replaced();
        self.surfaces[index].untwin();
        Ok(())
    }

    /// records a blit between a scaled surface and its image at the
    /// console's resolution, up or down, taking the nearest pixel either way.
    /// a surface with no such image, a depth buffer on a GPU that can't blit
    /// them, is scaled on the CPU instead, see scale_up and scale_down_depth.
    fn blit(&mut self, index: usize, up: bool) {
        let s = &self.surfaces[index];
        let Some(native) = &s.native else { return };
        let aspect = match s.kind {
            Kind::Color(_) => vk::ImageAspectFlags::COLOR,
            Kind::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let corner = |width: u32, height: u32| [vk::Offset3D::default(), vk::Offset3D { x: width as i32, y: height as i32, z: 1 }];
        let small = corner(s.width, s.height);
        let big = corner(scaled(s.width, self.scale2), scaled(s.height, self.scale2));
        let (from, to, from_corner, to_corner) =
            if up { (native.image, s.image.image, small, big) } else { (s.image.image, native.image, big, small) };
        let region = [vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets(from_corner)
            .dst_subresource(layers)
            .dst_offsets(to_corner)];
        // SAFETY: recording, outside rendering, between two images of the
        // surface's format in the general layout made for transfers
        unsafe {
            self.unfenced = true;
            self.device.cmd_blit_image(
                self.commands,
                from,
                vk::ImageLayout::GENERAL,
                to,
                vk::ImageLayout::GENERAL,
                &region,
                vk::Filter::NEAREST,
            )
        };
    }

    /// the texture's image, uploaded the first time it is drawn with, all
    /// its sizes, or a texture pack's picture in its place once it has been
    /// read, with the smallest of the picture's sizes to draw with.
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
        // only an upload is timed, most draws find their textures there and
        // reading the clock twice took longer than finding them
        let _timed = crate::timed(3);
        self.mark(Work::Upload, false);
        self.end_passes();
        let image = self.image_in(
            bound.width,
            bound.height,
            bound.levels,
            COLOR_FORMAT,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
            self.pooled_textures,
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
        // the sizes one after the other, each half the last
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
        // SAFETY: recording, the regions lie inside the ring and the image
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, self.ring.buffer, image.image, vk::ImageLayout::GENERAL, &regions)
        };
        self.uploads = true;
        let view = image.view;
        self.textures.insert(key, Texture { image, _texels: bound.texels.clone(), used: self.batch });
        Ok((view, None))
    }

    /// the image of a texture pack's picture for a texture of size, and
    /// the smallest of its sizes to draw with, uploaded once it has been
    /// read, none until then, or while the pictures take most of the room
    /// they may, the texture drawing as it is meanwhile.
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
        // read meanwhile, uploaded in a batch with room for it
        self.waiting.entry(hash).or_insert_with(|| (material.clone(), batch)).1 = batch;
        // as fine as the GPU draws the largest textures, 1024 texels across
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
        // copied on another thread, uploaded once that is done
        let mut copied = None;
        if let Some(copy) = self.copying.get_mut(&hash) {
            copy.used = batch;
            if !copy.done.load(Ordering::Acquire) {
                return None;
            }
            // several may be done at once, each takes a while to upload too
            if spent >= REPLACING_TIME {
                crate::tally(11, 1);
                return None;
            }
            copied = self.copying.remove(&hash);
        }
        // the picture the copy was made from is the one uploaded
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
                // making the staging buffer takes from the refresh's time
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
        // a finished copy was charged when it began
        let charged = if copied.is_some() { 0 } else { bytes };
        let start = std::time::Instant::now();
        let image = self.upload_picture(&picture, copied.map(|copy| copy.staging));
        self.replacing = (spent + start.elapsed(), uploaded + charged);
        match image {
            Ok(image) => {
                // the GPU's copy is the one kept, read again should it go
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
                // memory may well come free, the picture waits until then
                log::warn!("a texture pack picture can't go on the GPU yet, {error}");
                self.replacing_from = batch + REPLACING_PAUSE;
                None
            }
        }
    }

    /// a text's picture from before more was written on it, the last there
    /// is, while that is redrawn, so that its letters do not go back to what
    /// they were.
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

    /// whether a texture may be upscaled now: there is something in it to
    /// upscale, room for it, and not too many on the way already.
    fn upscales(&mut self, material: &Arc<Material>, bytes: u64) -> bool {
        if material.broken() {
            self.waiting.remove(&material.hash());
            return false;
        }
        self.upscaled_bytes + bytes <= self.upscaled_budget.min(self.replaced_budget / 2)
            && (self.waiting.contains_key(&material.hash())
                || self.waiting.values().filter(|(material, _)| material.upscaled_bytes().is_some() && !material.passed()).count() < UPSCALING_MOST)
    }

    /// uploads a picture and its smaller sizes, through the ring when there
    /// is room, otherwise through a buffer of its own, as one can be bigger
    /// than the ring.
    fn upload_picture(&mut self, picture: &crate::pack::Picture, copied: Option<Buffer>) -> Result<Image, String> {
        let (width, height) = (picture.width, picture.height);
        self.mark(Work::Upload, false);
        self.end_passes();
        let size = picture.texels.len() as u64;
        let (source, start, staging) = if let Some(copied) = copied {
            // its texels are in already, from another thread
            (copied.buffer, 0, Some(copied))
        } else if size <= RING_PICTURE && self.used + size <= RING_FLUSH {
            let offset = self.stage(size, 16)?;
            self.ring(offset, size).copy_from_slice(&picture.texels);
            (self.ring.buffer, offset, None)
        } else {
            let staging = self.staging(size)?;
            // SAFETY: the buffer is mapped for its whole size, the picture's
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
        // SAFETY: recording, the regions lie inside the buffer and the image
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, source, image.image, vk::ImageLayout::GENERAL, &regions)
        };
        self.uploads = true;
        if let Some(staging) = staging {
            self.staged.push((self.batch, staging));
        }
        Ok(image)
    }

    /// a mapped staging buffer of size bytes, one the GPU is done with when
    /// pooled uploads are on, otherwise a new one.
    fn staging(&mut self, size: u64) -> Result<Buffer, String> {
        if !self.pooled_uploads {
            return self.buffer(size, vk::BufferUsageFlags::TRANSFER_SRC, false);
        }
        let best = self.spare.iter().enumerate().filter(|(_, spare)| spare.size >= size).min_by_key(|(_, spare)| spare.size).map(|(i, _)| i);
        if let Some(best) = best {
            return Ok(self.spare.swap_remove(best));
        }
        crate::tally(10, 1);
        // grown on demand, a bigger picture may follow
        self.buffer(size.next_power_of_two().max(8 << 20), vk::BufferUsageFlags::TRANSFER_SRC, false)
    }

    /// a staging buffer nothing reads any more goes to the spares, a few of
    /// them, otherwise it goes. ponytail: 3 of them, each as big as the
    /// biggest picture rounded up, stay held.
    fn keep_staging(&mut self, buffer: Buffer) {
        if self.pooled_uploads && buffer.size >= RING_PICTURE && self.spare.len() < 3 {
            self.spare.push(buffer);
        } else {
            self.destroy_buffer(&buffer);
        }
    }

    /// starts copying a picture's texels into staging memory on another
    /// thread, and the flag that is set once it is done.
    /// ponytail: one thread for all of them, and the picture is
    /// uploaded when it is next asked for, a frame or more later.
    fn start_copy(&mut self, picture: &Arc<crate::pack::Picture>) -> Result<(Buffer, Arc<std::sync::atomic::AtomicBool>), String> {
        let staging = self.staging(picture.texels.len() as u64)?;
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (picture, flag, to) = (picture.clone(), done.clone(), staging.mapped as usize);
        // SAFETY: the buffer is mapped for at least the picture's size, and
        // is no one else's until the flag is set, the Drop waits for it
        copy_apart(move || {
            unsafe { std::ptr::copy_nonoverlapping(picture.texels.as_ptr(), to as *mut u8, picture.texels.len()) };
            flag.store(true, Ordering::Release);
        });
        Ok((staging, done))
    }

    fn destroy_buffer(&self, buffer: &Buffer) {
        // SAFETY: only called once the GPU is done with the buffer
        unsafe {
            self.device.destroy_buffer(buffer.buffer, None);
            self.device.free_memory(buffer.memory, None);
        }
    }

    /// the most samples the device filters with.
    #[cfg(test)]
    pub(super) fn device_anisotropy(&self) -> f32 {
        self._shared.anisotropy
    }

    /// a sampler for a unit.
    fn sampler(&mut self, filtering: Filtering) -> Result<vk::Sampler, String> {
        if let Some(&sampler) = self.samplers.get(&filtering) {
            return Ok(sampler);
        }
        // the border is the shader's to draw, past the edge it clamps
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
        // SAFETY: plain object creation on our device
        let sampler = unsafe { self.device.create_sampler(&info, None) }.map_err(vk_error("create a sampler"))?;
        self.samplers.insert(filtering, sampler);
        Ok(sampler)
    }

    /// where the batch holds the current lighting tables, the ones a draw
    /// reads, which the rest of what is staged for it lacks.
    fn tables(&mut self, tables: &Tables, procedural: &proctex::Tables, fog: &fog::Table, read: Read) -> Result<u64, String> {
        let generation = (tables.generation(), procedural.generation(), fog.generation(), read);
        if let Some((staged, offset)) = self.tables {
            if staged == generation {
                return Ok(offset);
            }
        }
        // titles switch between a few sets of lighting tables, sending a
        // set again each time it comes back, and a set the batch already
        // copied is found by the hashes of its tables, each taken again
        // only once its table changed. copying is what costs, the ring
        // being memory the CPU writes past its caches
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
        // each lighting table, then the others, in the places the shader
        // reads them from, only the ones the draw reads being copied, a
        // draw reading a few of the 24. a plain loop over each, which goes
        // as fast as copying, a chain of flattened iterators took a
        // quarter of a frame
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

    /// counts a draw's wait since started, for a compile at 0 or a look in
    /// the driver's cache at 2.
    fn note_waited(&mut self, at: usize, started: std::time::Instant) {
        self.waited[at] += 1;
        self.waited[at + 1] += started.elapsed().as_nanos() as u64;
        for i in [at, at + 1] {
            crate::DRAW_PIPELINES[i].store(self.waited[i], std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// the generic pipeline a draw falls back on, made right here when it is
    /// not there, and then kept for the next run to make at its start.
    fn fallback(&mut self, key: PipelineKey) -> Result<vk::Pipeline, String> {
        if !self.pipelines.contains_key(&key) {
            self.compiler.record(key);
        }
        self.pipeline(key)
    }

    fn pipeline(&mut self, key: PipelineKey) -> Result<vk::Pipeline, String> {
        if let Some(&pipeline) = self.pipelines.get(&key) {
            return Ok(pipeline);
        }
        let modules = [self.vertex_module(key.vertex), fragment_module(self.fragment_modules(), &key)];
        let started = std::time::Instant::now();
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

    /// the pipeline for a key when the cache on disk has it, made without
    /// compiling anything.
    fn cached(&mut self, key: PipelineKey) -> Option<vk::Pipeline> {
        let modules = [self.vertex_module(key.vertex), fragment_module(self.fragment_modules(), &key)];
        let started = std::time::Instant::now();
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

    /// the pipeline a draw goes through. until the one made for its key is
    /// ready the compiler makes it, and the draw goes through one that
    /// draws the same, the interpreter's with the same fragment stages when
    /// there is one, or else the generic fragment shader's, made right away
    /// once per blend function and the like. a program still being
    /// translated does not have its interpreted pipeline asked for, it
    /// would not be used for long.
    fn pipeline_for(&mut self, key: PipelineKey, translating: bool) -> Result<vk::Pipeline, String> {
        let vertex = match key.vertex {
            VertexStage::Placed => VertexStage::Placed,
            _ => VertexStage::Interpreted,
        };
        let generic = PipelineKey { vertex, fragment: generic(&key.fragment), ..key };
        if self.generic {
            return self.fallback(generic);
        }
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
            self.compiler.record(key);
            if let Some(pipeline) = self.cached(key) {
                return Ok(pipeline);
            }
            // made right here when waiting for it
            self.hand(Job::Compile(key, self.vertex_module(key.vertex)));
            if let Some(&pipeline) = self.pipelines.get(&key) {
                return Ok(pipeline);
            }
        }
        // meanwhile, or for good when the driver turned it down
        if let VertexStage::Translated(_) = key.vertex {
            let interpreted = PipelineKey { vertex: VertexStage::Interpreted, ..key };
            if self.waits || self.pipelines.contains_key(&interpreted) {
                return self.pipeline(interpreted);
            }
        }
        self.fallback(generic)
    }

    /// raster.frag leaving depth to the rasterizer, and working it out.
    fn fragment_modules(&self) -> [vk::ShaderModule; 2] {
        [self.fragment_shader, self.depth_fragment_shader]
    }

    /// the module a vertex stage runs.
    fn vertex_module(&self, vertex: VertexStage) -> vk::ShaderModule {
        match vertex {
            VertexStage::Placed => self.vertex_shader,
            VertexStage::Interpreted => self.shade_shader,
            VertexStage::Translated(module) => module,
        }
    }

    /// a memory fill wrote bytes at addr, a pattern of up to four bytes over
    /// and over. a surface it covered with one value is cleared to it on the
    /// GPU as well, rather than uploaded again the next time it is drawn
    /// into.
    pub(crate) fn filled(&mut self, addr: u32, bytes: &[u8]) -> Result<(), String> {
        let end = addr as u64 + bytes.len() as u64;
        self.occlude_filled(addr, bytes.len() as u32);
        for index in 0..self.surfaces.len() {
            let surface = &self.surfaces[index];
            let size = surface.size() as usize;
            if let Some(rows) = rows_filled(surface, addr, bytes.len() as u32) {
                // whole rows of tiles of it, cleared on the GPU, the rest of
                // what it drew stays there
                let row = surface.row_bytes() as usize;
                let at = (surface.addr as usize + rows.0 as usize * row) - addr as usize;
                let filled = &bytes[at..at + (rows.1 - rows.0) as usize * row];
                let bpp = surface.kind.bytes() as usize;
                if filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]) {
                    let pixel = filled[..bpp].to_vec();
                    self.clear_rows(index, rows, &pixel)?;
                    let surface = &mut self.surfaces[index];
                    surface.keep_rows(rows.0 as usize * row..rows.1 as usize * row, &pixel);
                    // memory holds those rows as the image does now, what
                    // the GPU drew that has not come down is the rest. a
                    // buffer of another shape drawn over the filled rows
                    // does not have this one written back first, Inazuma
                    // Eleven GO draws both screens through one every frame
                    let left = surface.dirty.and_then(|dirty| without(dirty, rows));
                    if left != surface.dirty {
                        surface.dirty = left;
                        // the next draw guards what it draws again
                        surface.guarded = None;
                        surface.write_guarded = None;
                    }
                    if left.is_none() {
                        // nothing it drew is left to come down around them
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
            // a pattern that does not line up with the pixels leaves them
            // different from each other, and uploading handles that, what
            // the GPU drew is gone
            if !filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]) {
                let surface = &mut self.surfaces[index];
                // the image is not what memory holds, even when the fill left
                // memory as the shadow had it, which is the same in between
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
            self.end_passes();
            self.clears.retain(|&(waiting, _)| waiting != index);
            self.clears.push((index, value));
            if !self.tile_passes {
                self.clear_waiting();
            }
            let surface = &mut self.surfaces[index];
            // the pixel stands in for the bytes rather than a copy of them,
            // and is all of it in between too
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

    /// makes sure guest memory holds what the GPU drew over a range, before
    /// something reads it.
    pub(crate) fn prepare_read<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        if self.surfaces.iter().any(|s| s.dirty_overlaps(addr, len)) {
            let t = std::time::Instant::now();
            let done = self.sync(memory, addr, len);
            note_caller(Caller::Read, t);
            done?;
        }
        Ok(())
    }

    /// a fill is about to write a range, whatever the GPU drew over the part
    /// of a buffer it leaves alone has to come down first.
    pub(crate) fn before_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, width: u32) -> Result<(), String> {
        let end = addr as u64 + len as u64;
        // whole rows of tiles get cleared on the GPU, when the pattern lines
        // up with the pixels
        let cleared = |s: &Surface| s.kind.bytes().is_multiple_of(width) && rows_filled(s, addr, len).is_some();
        let partial: Vec<usize> = (0..self.surfaces.len())
            .filter(|&i| {
                let s = &self.surfaces[i];
                s.dirty_overlaps(addr, len) && (s.addr < addr || s.addr as u64 + s.size() as u64 > end) && !cleared(s)
            })
            .collect();
        // rather than coming down now, which waits for the GPU, what it
        // drew past the fill can come down when something needs it. Inazuma
        // Eleven GO clears a depth buffer over the start of another every
        // frame, which it clears whole before drawing into it again
        let written: Vec<usize> = partial.into_iter().filter(|&i| !self.surfaces[i].supersede(addr, len)).collect();
        if !written.is_empty() {
            let t = std::time::Instant::now();
            let done = self.write_back(memory, written);
            note_caller(Caller::Fill, t);
            done?;
        }
        Ok(())
    }

    /// copies the vertices the CPU shaded and placed into the batch, with
    /// the target's pixels as clip space and w kept for perspective, then
    /// the indices of the triangles, and says where both start.
    fn place(&mut self, vertices: &[Screen], indices: &[u32], (width, height): (f32, f32), depth_map: DepthMap) -> Result<(u64, u64), String> {
        let index_bytes = (indices.len() * 4) as u64;
        let index_offset = self.stage(index_bytes, 4)?;
        let staging = self.ring(index_offset, index_bytes);
        for (out, index) in staging.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
            *out = index.to_le_bytes();
        }
        let vertex_bytes = (vertices.len() * VERTEX_SIZE) as u64;
        let vertex_offset = self.stage(vertex_bytes, 16)?;
        // a pixel whose center sits exactly on an edge goes to the triangle
        // on its right, or above it for a flat edge, on the PICA, and in
        // Vulkan to the one on its right or further down the image, so the
        // images run bottom up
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

    /// whether programs get translated, for comparing the two, and whether
    /// draws wait for that.
    #[cfg(test)]
    pub(super) fn set_translates(&mut self, translates: bool, waits: bool) {
        self.translates = translates;
        self.waits = waits;
    }

    /// how much of the heap kept arrays take.
    #[cfg(test)]
    pub(super) fn heap_used(&self) -> u64 {
        self.heap_used
    }

    #[cfg(test)]
    pub(super) fn renderings(&mut self) -> u64 {
        self.end_passes();
        self.renderings
    }

    /// whether draws always go through the generic fragment shader.
    #[cfg(test)]
    pub(super) fn set_generic(&mut self, generic: bool) {
        self.generic = generic;
    }

    /// whether the device does logic ops, without which draws leave them out.
    #[cfg(test)]
    pub(super) fn logic_ops(&self) -> bool {
        self.logic_ops
    }

    /// the programs that run translated so far.
    #[cfg(test)]
    pub(super) fn translations(&self) -> usize {
        self.translated.values().filter(|translation| matches!(translation, Translation::Done(_))).count()
    }

    /// the pipelines made for translated programs so far.
    #[cfg(test)]
    pub(super) fn translated_pipelines(&self) -> usize {
        self.pipelines.keys().filter(|key| matches!(key.vertex, VertexStage::Translated(_))).count()
    }

    /// the stage a draw's program runs in, and whether it is still being
    /// translated. the first time it is seen the compiler starts translating
    /// it, and it is interpreted until that is done, and for good if it
    /// cannot be.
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

    /// how far a program's translation got, the compiler starting on it the
    /// first time the program is seen.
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

    /// has the compiler do a job, or does it here, when waiting for it or
    /// when there is no compiler.
    fn hand(&mut self, job: Job) {
        let job = match self.waits {
            true => job,
            false => match self.compiler.send(job) {
                Some(job) => job,
                None => return,
            },
        };
        let started = std::time::Instant::now();
        let made = work(job, &self.device, self.pipeline_cache, self.layout, self.fragment_modules(), self.dynamic, self.depth_format);
        self.note_waited(0, started);
        self.take(made);
    }

    /// takes in what the compiler made since last time.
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
        // a translation may have come in or gone back to the interpreter
        self.last_translation = None;
        match made {
            Made::Translated(key, Ok((words, source))) => {
                let module = match self.modules.get(&source) {
                    Some(&module) => module,
                    None => {
                        let info = vk::ShaderModuleCreateInfo::default().code(&words);
                        // SAFETY: the words are SPIR-V naga made and validated
                        match unsafe { self.device.create_shader_module(&info, None) } {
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
            // the compiler said why
            Made::Translated(key, Err(_)) => {
                self.translated.insert(key, Translation::Failed);
            }
            Made::Compiled(key, Ok(pipeline)) => match self.pipelines.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(pipeline);
                }
                // a draw made it meanwhile
                // SAFETY: nothing recorded uses the one just made
                Entry::Occupied(_) => unsafe { self.device.destroy_pipeline(pipeline, None) },
            },
            Made::Compiled(key, Err(error)) => match key.vertex {
                // a translated program the driver turns down goes back to
                // the interpreter
                VertexStage::Translated(failed) => {
                    log::warn!("a translated vertex shader could not be used, {error}, interpreting it");
                    for translation in self.translated.values_mut() {
                        if *translation == Translation::Done(failed) {
                            *translation = Translation::Failed;
                        }
                    }
                }
                // the generic fragment shader goes on drawing it
                _ => log::warn!("could not compile a pipeline, {error}, drawing through the generic one"),
            },
        }
    }

    /// copies what the vertex shader reads into the batch, and says where
    /// the program, the rest of what it reads, the inputs and the indices
    /// went.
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
                // the program, then its descriptors, each a run as fast as
                // copying, a chain of the two goes a word at a time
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

        // only the input registers the program reads are worked out, the
        // others read zero. for each, the byte its attribute starts at in
        // the first vertex, the bytes from one vertex to the next, and
        // offset | type << 8 | count << 16, no count reading the default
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
        // whether the arrays are read from the heap
        let mut kept = false;
        let input_bytes = match shading.inputs {
            Inputs::Decoded(decoded) => {
                // the registers a vertex reads in turn, four floats each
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
                        // each array from a word on, and a word after the
                        // last, a value can run into the word after its own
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
        // the arrays go in as slices, a flattened iterator has no length to
        // reserve by and pushes a word at a time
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

        // indices from the guest's arrays have 8 or 16 bits, and draws
        // seldom have more vertices, so they mostly go in at half the size,
        // the ring being memory the CPU writes past its caches. vertices in
        // a row need none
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
        // the draw in between reads the vertices its own draw staged just
        // before, only its uniforms differ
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
                // the inner loop copies a register at a time, simple enough to
                // run at memory speed, a vertex can have thousands of them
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
            // the guest's indices less the first, which none is below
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

    /// where the heap has each of a draw's arrays, none when one of them is
    /// new or something wrote over it since it was last seen, the draw then
    /// staging them all in the ring. an array seen twice the same goes to
    /// the heap, which later batches read it from while memory has nothing
    /// written over it, as most of a title's models are, and the ring takes
    /// those a title writes each frame.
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
                        // from a word on and with a word after it, as in
                        // the ring
                        let (at, room) = (self.heap_used, (len.div_ceil(4) * 4 + 4) as u64);
                        let bytes = memory.slice(addr, len as usize).filter(|_| at + room <= HEAP_SIZE);
                        let Some(bytes) = bytes else {
                            kept = false;
                            continue;
                        };
                        // SAFETY: the heap is mapped for its whole size and
                        // the range is inside it, past what any batch reads
                        unsafe { std::slice::from_raw_parts_mut(self.heap.mapped.add(at as usize), len as usize) }.copy_from_slice(bytes);
                        self.heap_used = at + room;
                        seen.at = Some(at as u32);
                        *start = at as u32;
                    }
                },
                _ => {
                    // new or written over, watched from now on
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
        // blocks used again add nothing to the ring, so a batch can run on
        // past where it used to be handed over, which moves when that
        // happens but not what is drawn
        if self.used > RING_FLUSH || !self.sets_fit() {
            self.submit()?;
        }
        if self.arrays.len() > MOST_ARRAYS {
            self.arrays.retain(|_, seen| seen.at.is_some());
        }
        // the batches reading the heap finish before it starts over, which
        // takes far more frames than are in flight
        if self.heap_used > HEAP_FLUSH || self.arrays.len() > MOST_ARRAYS / 2 {
            self.submit()?;
            self.wait()?;
            self.heap_used = 0;
            self.arrays.clear();
        }
        self.begin()?;

        // the rows of memory the draw can touch, window rows run up from the
        // bottom of the buffer
        let rows = ((draw.height as i32 - top) as u32, (draw.height as i32 - bottom) as u32);
        // titles draw both screens into one buffer, the bottom one into the
        // start of the top one's memory. a taller buffer over the same memory
        // takes the draw, its first rows of memory are the window's top rows,
        // so the window goes up by the rows it lacks
        let height = self.taller(draw.target, Kind::Color(draw.format), draw.width, draw.height);
        let height = match draw.depth {
            Some((addr, bytes)) if self.taller(addr, Kind::Depth(bytes), draw.width, draw.height) != height => draw.height,
            _ => height,
        };
        let raise = (height - draw.height) as i32;
        // a flush looking one of them up drops what the other had checked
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

        // frame interpolation draws it into the twins of its buffers too, the
        // draw in between where it moved, as it is where its buffers or what
        // it reads have twins, which hold the picture in between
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
            // what the buffers hold before the draw, the title's own goes
            // into them first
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
        // drawn here as the title made it, and into the twins here or in the
        // draw in between that follows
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
                            // where the game blends texels itself, never a drawn buffer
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
        // gathered in place and added at once, each addition to the block
        // checks its room again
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
        // the depth map goes through the viewport where it fits, and what
        // the CPU placed carries its depth in its position, so the fragment
        // shader leaves depth alone and the GPU skips what is hidden before
        // shading it. a w-buffer is not linear on the screen, the fragment
        // shader works that out as before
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

        // what the draw may change
        let color_mask = if r[REG_COLOR_BUFFER_WRITE] != 0 { (r[REG_DEPTH_COLOR_MASK] >> 8) & 0xF } else { 0 };
        let mask = r[REG_DEPTH_COLOR_MASK];
        let writable = r[REG_DEPTH_STENCIL_WRITE] != 0;
        let depth_test = mask & 1 != 0;
        let depth_write = writable && mask & (1 << 12) != 0;
        // the stencil's operations apply with its test's bit clear too, the
        // test then passing always, see Stencil::read
        let stencil_test = draw.depth.is_some_and(|(_, bytes)| bytes == 4) && super::Stencil::read(r, writable).is_some();
        let stencil_compare = match r[REG_STENCIL_TEST] & 1 {
            0 => r[REG_STENCIL_TEST] & !0x70 | 0x10,
            _ => r[REG_STENCIL_TEST],
        };
        // only the bits compile_pipeline reads, so draws that differ
        // elsewhere share a pipeline
        let blend = (r[REG_COLOR_OPERATION] & 0x100 != 0).then_some(r[REG_BLEND_FUNC] & 0xFFFF_0707);
        let mut logic_op = LogicOp::read(r);
        let mut color_mask = color_mask;
        if !self.logic_ops {
            // without logic ops, a draw that keeps the colors can still just
            // not write them
            if logic_op == Some(LogicOp::Noop) {
                color_mask = 0;
            }
            logic_op = None;
        }
        // only the bits the shader reads, so draws that differ elsewhere
        // share a pipeline
        let mut fragment = [0u32; FRAGMENT_CONSTANTS];
        for (i, base) in STAGE_REGISTERS.into_iter().enumerate() {
            fragment[i] = r[base] & 0x0FFF_0FFF;
            fragment[6 + i] = r[base + 1] & 0x0077_7FFF;
            fragment[12 + i] = r[base + 2] & 0x000F_000F;
            fragment[18 + i] = r[base + 4] & 0x0003_0003;
        }
        fragment[24] = r[REG_UPDATE_BUFFER] & 0xFF00;
        fragment[25] = texture_config & 0x2707;
        fragment[26] = draw.lighting.is_some() as u32;
        fragment[27] = r[REG_ALPHA_TEST] & 0x71;
        fragment[28] = depth_flags | ((writes_depth as u32) * WRITES_DEPTH);
        // what stands in for a translated program's pipeline, the
        // interpreter, has the program staged and bound all the same. what
        // is dynamic is set below rather than held by the pipeline
        let dynamic = self.dynamic;
        let key = PipelineKey {
            blend: blend.filter(|_| !dynamic.blend),
            logic_op: logic_op.filter(|_| !dynamic.logic_op),
            mask: if dynamic.blend { 0xF } else { color_mask },
            depth: depth.is_some(),
            vertex,
            fragment,
        };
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
                    // only depth, which titles read to tell what is in view.
                    // Super Mario 3D Land reads small color buffers back on
                    // loading a course and stalls on what the GPU drew there,
                    // it goes on with them as memory holds them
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

        // a buffer upside down has the window's rows run from its top, a
        // viewport of negative height turning clip space over, and the
        // triangles that turns over cull as they would the right way up.
        // the CPU placed its vertices that way already
        let flip = super::upside_down(draw.registers) && matches!(draw.geometry, Geometry::Shaded(_));
        // where the PICA's viewport puts clip space, for what the GPU
        // shades, the whole target for what the CPU placed on it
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
                extent: vk::Extent2D { width: scaled((right - left) as u32, scale2), height: scaled((top - bottom) as u32, scale2) },
            },
            cull,
            // with the test off the PICA still writes depth, which Vulkan
            // only does while testing
            depth_test: depth.is_some() && (depth_test || depth_write),
            depth_compare: if depth_test { COMPARES[((mask >> 4) & 7) as usize] } else { vk::CompareOp::ALWAYS },
            depth_write: depth.is_some() && depth_write,
            stencil_test,
            stencil: (stencil_compare, r[REG_STENCIL_OP]),
            writable,
            blend_constants: r[REG_BLEND_COLOR].to_le_bytes().map(|c| c as f32 / 255.0),
            blend,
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

    /// records a draw, inside the rendering into its buffers or their twins.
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
            // the inputs, the heap's or the ring's
            if staged.kept {
                infos[2][0] = infos[2][0].buffer(self.heap.buffer);
            }
            infos
        });
        // what each binding takes, the ones a draw the CPU placed lacks
        // left as they were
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
        // a new set holds only what is written into it, so any change writes
        // all the draw has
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
        // SAFETY: recording inside rendering, with everything the draw
        // reads staged in the ring and every image in the general layout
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
                    // left out rather than drawn with another draw's
                    self.pushed = [None; BINDINGS];
                    if !std::mem::replace(&mut self.sets.failed, true) {
                        log::error!("a draw is left out, {error}");
                    }
                    return;
                }
            }
            let device = &self.device;
            self.draws += 1;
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
        let views = (self.surfaces[color].image.view, depth.map(|d| self.surfaces[d].image.view));
        let mut take = |index| self.clears.iter().position(|&(waiting, _)| waiting == index).map(|at| self.clears.swap_remove(at).1);
        let clears = (take(color), depth.and_then(take));
        self.begin_rendering_into(color, views.0, views.1, clears);
        self.rendering = Some((color, depth));
    }

    /// begins rendering into views the size of a color surface, its own
    /// image and its depth surface's or their twins.
    fn begin_rendering_into(&mut self, color: usize, color_view: vk::ImageView, depth_view: Option<vk::ImageView>, clears: (Option<vk::ClearValue>, Option<vk::ClearValue>)) {
        self.renderings += 1;
        let surface = &self.surfaces[color];
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width: scaled(surface.width, self.scale2), height: scaled(surface.height, self.scale2) },
        };
        let attachment = |view: vk::ImageView, clear: Option<vk::ClearValue>| {
            vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::GENERAL)
                .load_op(if clear.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD })
                .clear_value(clear.unwrap_or_default())
                .store_op(vk::AttachmentStoreOp::STORE)
        };
        let colors = [attachment(color_view, clears.0)];
        let depth_attachment = depth_view.map(|view| attachment(view, clears.1));
        let mut info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&colors);
        if let Some(depth_attachment) = &depth_attachment {
            info = info.depth_attachment(depth_attachment).stencil_attachment(depth_attachment);
        }
        // SAFETY: recording, outside rendering, with images in the general
        // layout
        self.unfenced = true;
        unsafe { self.device.cmd_begin_rendering(self.commands, &info) };
    }

    /// runs what the batch recorded and writes everything it drew back to
    /// guest memory.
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

    /// copies what the GPU drew that guest memory lacks into a buffer of its
    /// own and hands it over without waiting. what it gives waits for the
    /// GPU, on any thread, and gives the bytes a flush would have written
    /// now, leaving memory and the surfaces as they are. none when there is
    /// nothing, or memory is not all there to be read.
    pub(crate) fn copy_drawn<M: GpuMemory>(&mut self, memory: &mut M) -> Result<Option<crate::Drawn>, String> {
        let _timed = crate::timed(5);
        let mut dirty: Vec<usize> = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].dirty_overlaps(0, u32::MAX)).collect();
        // in the order write_back writes them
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
        // the last one again, once whoever read it let go
        let mut staging = match self.point_staging.take().map(Arc::try_unwrap) {
            Some(Ok(staging)) if staging.buffer.size >= total => staging,
            _ => {
                let buffer = self.buffer(total.next_power_of_two(), vk::BufferUsageFlags::TRANSFER_DST, true)?;
                // SAFETY: plain object creation on our device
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
        self.end_rendering();
        let offsets = self.record_readback(&dirty, staging.buffer.buffer);
        self.submit()?;
        if std::mem::take(&mut staging.submitted) {
            // SAFETY: signaled and waited for, or nobody would have let go
            unsafe {
                self.device.wait_for_fences(&[staging.fence], true, u64::MAX).map_err(vk_error("wait for the GPU"))?;
                self.device.reset_fences(&[staging.fence]).map_err(vk_error("reset a fence"))?;
            }
        }
        // SAFETY: nothing to run, the fence is signaled once what was
        // submitted before it is done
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
                    factor: self.readback_factor(s),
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

    /// lets go of what the GPU drew that guest memory lacks, memory having
    /// been put back as a saved state had it. each buffer takes memory's
    /// bytes at its next use.
    pub(crate) fn forget(&mut self) {
        // the heap starts over before the next draw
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

    /// makes guest memory right over a range something other than a draw
    /// is about to read or write, what the GPU drew there comes down, and
    /// the next draw looks at the memory again.
    #[track_caller]
    pub(crate) fn sync<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        self.sync_where(memory, addr, len, |_| true)
    }

    /// the same over the depth buffers alone, for the CPU reading where a
    /// depth buffer was drawn. the color buffers there it reads as memory
    /// holds them, see draw, even over memory a depth buffer had before.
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
        // the core's line tells a CPU read of depth, a CPU write and a
        // service apart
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

    /// a display transfer out of a buffer the GPU holds, one it drew or an
    /// earlier transfer wrote, done on the GPU, false when the input is
    /// anything else, for the CPU to do. the output stays on the GPU, and a
    /// copy of it heads for the host in the same batch, which goes to the
    /// GPU right away without waiting for it.
    pub(crate) fn display_transfer<M: GpuMemory>(&mut self, memory: &mut M, transfer: &Transfer) -> Result<bool, String> {
        let t = transfer;
        let input_kind = Kind::Color(t.input_format);
        let output_kind = Kind::Color(t.output_format);
        let output_size = (t.output_width, t.output_height);
        // a tiled output of part of a tile goes to the CPU, which leaves out
        // the pixels the layout puts past its end, as draws do
        let whole = t.output_width.is_multiple_of(8) && t.output_height.is_multiple_of(8);
        // flipped, an input shorter than the output fills the output's last
        // rows, which the CPU puts where they go
        let short = t.flip && t.copy.1 < t.output_height;
        if t.copy.0 == 0 || t.copy.1 == 0 || (t.output_tiled && !whole) || short {
            return Ok(false);
        }
        // the input rows read, from the first, which can start some rows into
        // a buffer the GPU holds, titles draw both screens into one, a tiled
        // buffer a row of tiles at a time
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
        // rows read where the output goes, the CPU does in order. the rest
        // of the input's buffer can be under the output, Monster Hunter 3
        // Ultimate puts the bottom screen right before the rows it reads, and
        // the output drawn over them is the overdrawn below
        let row_bytes = (input_size.0 * input_kind.bytes()) as u64;
        let read_start = addr as u64 + row as u64 * row_bytes;
        let read_end = read_start + rows as u64 * row_bytes;
        let output_end = t.output as u64 + (t.output_width * t.output_height * output_kind.bytes()) as u64;
        if read_start < output_end && (t.output as u64) < read_end {
            return Ok(false);
        }
        self.occlude_transferred(t.input);
        self.begin()?;
        // a flush looking one of them up drops what the other had checked
        let (source, target) = loop {
            // the rows it reads, what is drawn over the rest stays on the GPU
            let source = self.surface_rows(memory, addr, input_size, input_kind, tiled, Some((row, row + rows)))?;
            let target = self.surface(memory, t.output, output_size, output_kind, t.output_tiled)?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        // drawn scaled, every size and row is that many times more, and the
        // pixels averaged stay as many
        let scale2 = self.scale2;
        let n = move |size: u32| scaled(size, scale2) as i32;
        // a tiled output made smaller is a texture to be blurred (Ultra Moon's bloom), its texels come out as the console's,
        // drawn scaled the bloom would keep all the detail and show copies of what glows instead of a glow
        let footprint = match scale2 > 2 && t.output_tiled && (t.scale.0 > 1 || t.scale.1 > 1) {
            true => (scale2 / 2) as i32,
            false => 0,
        };
        let constants: [i32; 12] = [
            n(t.copy.0),
            n(t.copy.1),
            // a flip turns the rows read over, not the whole input
            n(rows),
            n(t.output_height),
            t.scale.0 as i32,
            t.scale.1 as i32,
            t.flip as i32,
            format_index(t.input_format),
            format_index(t.output_format),
            n(row),
            n(input_size.1),
            footprint,
        ];
        // and in between, from the input's twin into the output's, which
        // holds what the output did before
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
        let size = (scaled(t.copy.0, self.scale2), scaled(t.copy.1, self.scale2));
        self.dispatch_transfer(views, constants, size)?;
        if twinned {
            self.dispatch_transfer((self.surface_view(source, true), self.surface_view(target, true)), constants, size)?;
            self.surfaces[target].twin_changed();
        }
        self.surfaces[target].changed();
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (0, self.surfaces[target].height), None);
        self.capture(target)?;
        // turned upright for showing at any scale, at the console's own too
        // that beats the CPU waiting for the GPU and decoding the buffer
        self.capture_screen(target)?;
        if twinned && self.direct {
            self.upright_image(target, true)?;
        }
        self.submit()?;
        Ok(true)
    }

    /// a TextureCopy out of a color buffer the GPU holds, done on the GPU, false for anything else, which the CPU does
    /// whole tiles of the buffer laid out as tiles again, a bit of the picture turned into a texture (Final Fantasy Explorers does 6 a frame)
    /// on the CPU each one waited on the GPU, wrote the buffer back and sent the texture up again, ouch
    pub(crate) fn texture_copy<M: GpuMemory>(&mut self, memory: &mut M, copy: &TileCopy) -> Result<bool, String> {
        let c = copy;
        // where in a buffer it reads, when it's whole tiles from the same place in each row of tiles into lines of tiles
        // as wide, x and the width in pixels, y and the rows in rows of memory from the buffer's start, then the output's width
        let place = |s: &Surface| {
            if !matches!(s.kind, Kind::Color(_)) || !s.tiled || c.input < s.addr || c.size == 0 {
                return None;
            }
            let tile = 64 * s.kind.bytes();
            let tile_row = s.width / 8 * tile;
            // a zero width on either side copies one run, skipping nothing on both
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
            // textures go up to 1024
            (y + rows <= s.height && out_width <= 1024).then_some((x, y, line / tile * 8, rows, out_width))
        };
        // the buffer that drew those rows last
        let Some((found, (x, y, copy_width, rows, out_width))) = (0..self.surfaces.len())
            .filter_map(|i| Some((i, place(&self.surfaces[i])?)))
            .max_by_key(|&(i, (_, y, _, rows, _))| newest(&self.surfaces[i], (y, y + rows)))
        else {
            return Ok(false);
        };
        // rows memory has already are the CPU's
        if !newest(&self.surfaces[found], (y, y + rows)).0 {
            return Ok(false);
        }
        let (addr, width, height, kind) = {
            let s = &self.surfaces[found];
            (s.addr, s.width, s.height, s.kind)
        };
        // an output over the rows read is the CPU's too, which goes in order
        let row_bytes = (width * kind.bytes()) as u64;
        let (read, read_end) = (addr as u64 + y as u64 * row_bytes, addr as u64 + (y + rows) as u64 * row_bytes);
        let output_end = c.output as u64 + (out_width * rows * kind.bytes()) as u64;
        if read < output_end && (c.output as u64) < read_end {
            return Ok(false);
        }
        self.begin()?;
        // a flush looking one of them up drops what the other had checked
        let (source, target) = loop {
            let source = self.surface_rows(memory, addr, (width, height), kind, true, Some((y, y + rows)))?;
            let target = self.surface(memory, c.output, (out_width, rows), kind, true)?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        // and in between, from the input's twin into the output's, which holds what the output did b4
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
        self.end_rendering();
        self.mark(Work::Copy, false);
        self.barrier();
        let n = { let scale2 = self.scale2; move |v: u32| scaled(v, scale2) };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        // the images hold rows bottom first, the output's rows are all of it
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
            // safe bc we're recording, outside rendering, between two color images in the general layout,
            // the regions inside them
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

    /// records the transfer shader going over size pixels, from one image
    /// to another, as the constants say.
    fn dispatch_transfer(&mut self, (source, target): (vk::ImageView, vk::ImageView), constants: [i32; 12], size: (u32, u32)) -> Result<(), String> {
        self.mark(Work::Transfer, false);
        let Compute { layout, set_layout, pipeline, .. } = self.transfer_pipeline()?;
        self.end_rendering();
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
        // SAFETY: recording, outside rendering, on images in the general
        // layout made for storage
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind(vk::PipelineBindPoint::COMPUTE, layout, set_layout, &mut writes)?;
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &bytes);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, size.0.div_ceil(8), size.1.div_ceil(8), 1);
        }
        Ok(())
    }

    /// the surface a texture is rows of, and the row it starts at, when
    /// they line up the way the PICA lays both out.
    /// a color buffer in its own format, or a depth buffer whose samples
    /// are as wide as the texture's pixels, d24s8 read as rgba8 or d24 as
    /// rgb8. a texture can reach past a color buffer's last row, as a
    /// texture's sides are powers of two and the buffer drawn into it need
    /// not be, Inazuma Eleven GO reads 800 rows drawn as 1024, one holding
    /// all of it goes first.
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

    /// whether the surface a texture is rows of holds all of its rows.
    pub(crate) fn covers(&self, texture: &DrawnTexture) -> bool {
        self.texture_source(texture).is_some_and(|(index, row)| row + texture.height <= self.surfaces[index].height)
    }

    /// whether a texture is rows of a surface the GPU drew and guest memory
    /// has not got back, which draw then copies on the GPU. rows a fill
    /// cleared of it hold what memory held then, when memory may have
    /// changed there since, or another surface drew over them, the texture
    /// comes from memory once what was drawn is written back.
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
        // nor where a fill wrote over what it drew
        let row_bytes = surface.row_bytes();
        let stale = surface.stale.is_some_and(|(from, to)| from < (row + texture.height) * row_bytes && row * row_bytes < to);
        surface.dirty.is_some() && !changed && !stale
    }

    /// whether a texture is rows of a color surface guest memory got back
    /// and has not changed since, which draw then copies on the GPU as it
    /// does one memory lacks, at the scale it was drawn. a game that reads
    /// its frame as a texture narrower than it was drawn, which writes the
    /// frame back, then draws the frame over itself as a texture its own
    /// width, would otherwise have the console's resolution in memory take
    /// the place of the scaled frame.
    pub(crate) fn holds_unchanged<M: GpuMemory>(&self, memory: &mut M, texture: &DrawnTexture) -> bool {
        let Some((index, row)) = self.texture_source(texture) else { return false };
        let surface = &self.surfaces[index];
        if !matches!(surface.kind, Kind::Color(_)) || surface.dirty.is_some() || surface.stale.is_some() {
            return false;
        }
        let row_bytes = surface.row_bytes();
        let rows = (surface.height - row).min(texture.height);
        let (at, len) = (surface.addr + row * row_bytes, rows * row_bytes);
        // memory behind another surface drawn over it says nothing of this one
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

    /// the image of a texture copied from the surface it is part of, copied
    /// again whenever the surface changed. a texture reaching past the
    /// surface's last row has the rows past it as memory holds them. a twin
    /// one is copied from the surface's twin, when it has one.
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
            // the rows past the surface as memory has them, scaled up, the
            // copy's rows run as memory's do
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
            // SAFETY: recording, outside rendering, between two color images
            // in the general layout made for transfers, both their size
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
            // the texture's rows run top first, the surface's bottom first,
            // so the copy flips them, and its pixels round to the format as
            // memory would have them
            let format = format_index(texture.format);
            let n = { let scale2 = self.scale2; move |size: u32| scaled(size, scale2) };
            let (width, height) = (n(texture.width) as i32, n(rows) as i32);
            let (row, source_height) = (n(row) as i32, n(self.surfaces[source].height) as i32);
            let constants = [width, height, height, height, 1, 1, 1, format, format, row, source_height, 0];
            let from = self.surface_view(source, twin);
            self.dispatch_transfer((from, view), constants, (n(texture.width), n(rows)))?;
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

    /// the textures copied from surfaces, or from their twins.
    fn copies(&mut self, twin: bool) -> &mut QuickMap<DrawnTexture, Copied> {
        match twin {
            true => &mut self.twin_copies,
            false => &mut self.copies,
        }
    }

    /// a surface's image, or its twin's.
    fn surface_view(&self, index: usize, twin: bool) -> vk::ImageView {
        let surface = &self.surfaces[index];
        match &surface.twin {
            Some(image) if twin && surface.twinned => image.view,
            _ => surface.image.view,
        }
    }

    /// records a texture read out of a depth surface, its depth and stencil
    /// copied into a buffer and then made into the colors their bytes read
    /// as, or out of its twin.
    #[allow(clippy::too_many_arguments)]
    fn copy_depth(&mut self, source: usize, row: u32, bytes: u32, view: vk::ImageView, texture: &DrawnTexture, twin: bool) -> Result<(), String> {
        let n = { let scale2 = self.scale2; move |size: u32| scaled(size, scale2) };
        let (width, height) = (n(self.surfaces[source].width), n(self.surfaces[source].height));
        let pixels = (width * height) as u64;
        let samples = self.samples(pixels * 5)?;
        let Compute { layout, set_layout, pipeline, .. } = self.depth_pipeline()?;
        self.end_rendering();
        self.barrier();
        let extent = vk::Extent3D { width, height, depth: 1 };
        let region = |offset: u64, aspect: vk::ImageAspectFlags| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                .image_extent(extent)
        };
        let regions = [region(0, vk::ImageAspectFlags::DEPTH), region(pixels * 4, vk::ImageAspectFlags::STENCIL)];
        let depths = [vk::DescriptorBufferInfo::default().buffer(samples).offset(0).range(pixels * 4)];
        let stencils = [vk::DescriptorBufferInfo::default().buffer(samples).offset(pixels * 4).range(pixels.next_multiple_of(4))];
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
        // SAFETY: recording, outside rendering, from a depth image in the
        // general layout into a buffer big enough for both aspects, then a
        // barrier before the shader reads it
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

    /// records a copy of a surface for the host to read later.
    fn capture(&mut self, index: usize) -> Result<(), String> {
        self.mark(Work::Capture, false);
        let (width, height) = (self.surfaces[index].width, self.surfaces[index].height);
        let size = (width * height * 4) as u64;
        if self.surfaces[index].capture.is_none() {
            let buffer = self.buffer(size, vk::BufferUsageFlags::TRANSFER_DST, true)?;
            self.surfaces[index].capture = Some(Capture { buffer, batch: 0, current: false, watched: false, pictures: VecDeque::new() });
        }
        self.end_rendering();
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
        // SAFETY: recording, outside rendering, into a buffer the size of
        // the image, which the host reads only once this batch is done
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_image_to_buffer(self.commands, source, vk::ImageLayout::GENERAL, capture.buffer.buffer, &region);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        capture.batch = batch;
        capture.current = true;
        Ok(())
    }

    /// records a copy of a scaled surface turned upright, for showing it.
    fn capture_screen(&mut self, index: usize) -> Result<(), String> {
        if self.direct {
            return self.upright_image(index, false);
        }
        self.mark(Work::Capture, false);
        // a row of the surface is a column of the screen
        let (width, height) = (scaled(self.surfaces[index].height, self.scale2), scaled(self.surfaces[index].width, self.scale2));
        let size = (width * height * 4) as u64;
        if self.surfaces[index].screen.is_none() {
            let buffer = self.buffer(size, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
            self.surfaces[index].screen = Some(Capture { buffer, batch: 0, current: false, watched: false, pictures: VecDeque::new() });
        }
        let Compute { layout, set_layout, pipeline, .. } = self.upright_pipeline()?;
        self.end_rendering();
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
        // SAFETY: recording, outside rendering, from an image in the general
        // layout into a buffer the size of the screen, which the host reads
        // only once this batch is done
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

    /// records a surface turned upright into the image a presenter sharing
    /// the device draws it from, or its twin into the twin's. the batch's
    /// first barrier waits for the presents submitted before, which may
    /// still read the image.
    fn upright_image(&mut self, index: usize, twin: bool) -> Result<(), String> {
        self.mark(Work::Capture, false);
        // a row of the surface is a column of the screen
        let (width, height) = (scaled(self.surfaces[index].height, self.scale2), scaled(self.surfaces[index].width, self.scale2));
        let made = match twin {
            true => self.surfaces[index].twin_upright.is_some(),
            false => self.surfaces[index].upright.is_some(),
        };
        if !made {
            // copied out of for frame generation, a saved picture and a video
            let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
            self.end_rendering();
            let image = self.image(width, height, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            let upright = Some(Upright { image, batch: 0, current: false });
            match twin {
                true => self.surfaces[index].twin_upright = upright,
                false => self.surfaces[index].upright = upright,
            }
        }
        let Compute { layout, set_layout, pipeline, .. } = self.upright_image_pipeline()?;
        self.end_rendering();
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
        // SAFETY: recording, outside rendering, between two images in the
        // general layout, the presenter reads the target only in a later
        // submission, behind a barrier of its own
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind(vk::PipelineBindPoint::COMPUTE, layout, set_layout, &mut writes)?;
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, width.div_ceil(8), height.div_ceil(8), 1);
        }
        Ok(())
    }

    /// whether screens are shown straight from images on the GPU.
    pub(crate) fn direct(&self) -> bool {
        self.direct
    }

    /// the image a screen's picture, or the picture in between, is upright
    /// in, read back, and its width. it waits for the GPU.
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
        // SAFETY: recording, outside rendering, into a buffer the image fits
        unsafe {
            self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, buffer.buffer, &[region]);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        self.submit()?;
        self.wait()?;
        // SAFETY: the GPU is done with the buffer, which is mapped and goes
        // right after
        unsafe {
            if buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                self.device.invalidate_mapped_memory_ranges(&range).map_err(vk_error("invalidate memory"))?;
            }
            let pixels = std::slice::from_raw_parts(buffer.mapped, (width * height * 4) as usize).to_vec();
            self.device.destroy_buffer(buffer.buffer, None);
            self.device.free_memory(buffer.memory, None);
            Ok((pixels, width))
        }
    }

    /// the image a screen's picture is upright in, for a presenter sharing
    /// the device, and where the screen's pixels lie in it. none once a later
    /// picture took its image. the batch that drew it goes to the GPU first,
    /// so it runs before whatever the presenter submits next.
    pub(crate) fn screen_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        self.upright_screen(screen, false)
    }

    /// a screen's picture or the picture in between, upright RGBA the way
    /// the screen shows it, and the scale it is at, read back from the GPU,
    /// which it waits for.
    pub(crate) fn upright_picture(&mut self, screen: ScreenRef, between: bool) -> Option<Picture> {
        let (pixels, _) = self.upright_pixels(screen, between).ok()?;
        Some((crop(Arc::new(pixels), screen, self.scale2), self.scale2))
    }

    /// takes both screens for a video and gives the oldest ones the GPU is
    /// done with, with the time they were asked for. it does not wait: with
    /// nothing free these are left out. a screen comes as it is drawn, and
    /// no larger than FILM_SIZES. one the CPU drew comes along as given.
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
                    // ponytail: four pixels for each, all of them at 4x, a few left out at 5x
                    let blit = [vk::ImageBlit::default()
                        .src_subresource(color)
                        .src_offsets([corner(x, y, 0), corner(x + width, y + height, 1)])
                        .dst_subresource(color)
                        .dst_offsets([corner(0, 0, 0), corner(most.0, most.1, 1)])];
                    let general = vk::ImageLayout::GENERAL;
                    // SAFETY: recording, outside rendering, between two images in the general layout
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
                // SAFETY: recording, outside rendering, no more than the buffer has room for
                unsafe { self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, film.buffer.buffer, &[region]) };
                size
            });
        }
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // SAFETY: recording, outside rendering
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host)) };
        Ok(())
    }

    /// the oldest screens taken for a video, once the GPU is done with them.
    fn filmed(&mut self) -> Result<Option<crate::Filmed>, String> {
        let oldest = |films: &Films| films.waiting.iter().enumerate().filter_map(|(i, film)| Some((film.at?, i, film.batch))).min();
        let Some((at, index, batch)) = self.films.as_ref().and_then(oldest) else { return Ok(None) };
        // a title that draws nothing sends no batch along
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
            // SAFETY: the memory is mapped and the GPU is done with it
            unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
        }
        let mut start = 0;
        let screens = [0, 1].map(|index| {
            let from = start;
            start += (FILM_SIZES[index].0 * FILM_SIZES[index].1 * 4) as usize;
            match std::mem::replace(&mut film.screens[index], Ok((0, 0))) {
                Ok((width, height)) => {
                    // SAFETY: the batch that filled the buffer is done, and nothing writes it before film.at is set again
                    let pixels = unsafe { std::slice::from_raw_parts(film.buffer.mapped.add(from), (width * height * 4) as usize) };
                    (Arc::new(pixels.to_vec()), width, height)
                }
                Err(given) => given,
            }
        });
        Ok(Some((at, screens)))
    }

    /// no more is filmed: what was held for it goes.
    pub(crate) fn film_end(&mut self) -> Result<(), String> {
        let Some(films) = &self.films else { return Ok(()) };
        if let Some(last) = films.waiting.iter().map(|film| film.batch).max() {
            self.wait_for(last)?;
        }
        self.drop_films();
        Ok(())
    }

    /// only once the GPU is done with them.
    fn drop_films(&mut self) {
        if let Some(films) = self.films.take() {
            self.destroy_image(&films.small);
            for film in &films.waiting {
                self.destroy_buffer(&film.buffer);
            }
        }
    }

    /// the image the picture in between a screen's picture and the one
    /// before is upright in, as screen_image has the screen's own, none
    /// when the transfer that left it left none.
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
        // the rows of the surface the screen shows are columns of the upright
        // picture, the pixels of each run down it from the bottom of a row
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

    /// the newest picture a display transfer left in a buffer for a screen,
    /// while guest memory still holds what the transfer wrote there, or the
    /// GPU has not written it back yet. from now on each picture it gets is
    /// kept as its batch finishes.
    pub(crate) fn screen(&mut self, addr: u32, (width, height): (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        // the buffer the screen is rows of, maybe some rows into it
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

    /// a screen's picture upright, RGBA the way the screen shows it, and the
    /// scale it is at, waiting for the GPU to finish it when it has not yet.
    /// none once a later picture took its buffer.
    pub(crate) fn picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        // a presenter sharing the device has the pictures, one that can't
        // gets them late from the native copy, when that is asked for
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
        // the buffer holds it until a later picture is drawn over it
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
        // its batch finished before a screen showed the surface
        self.read_picture(index)?;
        Ok(picture(&self.surfaces, index).and_then(crop))
    }

    /// a screen's picture at the console's size out of the copy a display
    /// transfer made for the CPU, when the buffer still holds that transfer's
    /// drawing and nothing wrote over it since. guest memory is not touched.
    /// for the picture a screen had a presentation ago the wait is over.
    fn native_picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        let found = self.surfaces.iter().position(|s| {
            s.addr == screen.addr && (s.width, s.height) == screen.size && s.kind == Kind::Color(screen.format) && !s.tiled
        });
        let current = |s: &Surface| s.captured().is_some_and(|capture| capture.batch == screen.batch);
        let Some(index) = found.filter(|&i| current(&self.surfaces[i])) else { return Ok(None) };
        let t = std::time::Instant::now();
        let done = self.wait_for(screen.batch);
        note_caller(Caller::Picture, t);
        done?;
        let Some(capture) = self.surfaces[index].captured() else { return Ok(None) };
        let buffer = &capture.buffer;
        if buffer.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
            // SAFETY: the memory is mapped and the GPU is done with it
            unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
        }
        let (row_pixels, rows) = screen.size;
        // SAFETY: the batch that filled the buffer is done, and nothing
        // writes it again before this returns
        let data = unsafe { std::slice::from_raw_parts(buffer.mapped, (row_pixels * rows * 4) as usize) };
        Ok(Some((crop(Arc::new(upright_native(data, screen.size)), screen, 2), 2)))
    }

    /// reads the picture a finished batch left in a surface's screen buffer.
    fn read_picture(&mut self, index: usize) -> Result<(), String> {
        let Some(capture) = self.surfaces[index].screen.as_mut() else { return Ok(()) };
        let buffer = &capture.buffer;
        if buffer.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
            // SAFETY: the memory is mapped and the GPU is done with it
            unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
        }
        // SAFETY: the batch that filled the buffer is done, and nothing
        // writes it again before this returns
        let data = unsafe { std::slice::from_raw_parts(buffer.mapped, buffer.size as usize) };
        capture.pictures.push_back((capture.batch, Arc::new(data.to_vec())));
        while capture.pictures.len() > 2 {
            capture.pictures.pop_front();
        }
        Ok(())
    }

    /// the pipeline display transfers run on, made the first time.
    fn transfer_pipeline(&mut self) -> Result<Compute, String> {
        if self.transfer.is_none() {
            let images = [vk::DescriptorType::STORAGE_IMAGE; 2];
            self.transfer = Some(self.compute(TRANSFER_SPIRV, &images, 12 * 4)?);
        }
        Ok(self.transfer.expect("made above"))
    }

    /// the pipeline screens are turned upright into an image with, for a
    /// presenter sharing the device, made the first time.
    fn upright_image_pipeline(&mut self) -> Result<Compute, String> {
        if self.upright_image.is_none() {
            let bindings = [vk::DescriptorType::STORAGE_IMAGE; 2];
            self.upright_image = Some(self.compute(UPRIGHT_IMAGE_SPIRV, &bindings, 2 * 4)?);
        }
        Ok(self.upright_image.expect("made above"))
    }

    /// the pipeline scaled screens are turned upright with, made the first
    /// time.
    fn upright_pipeline(&mut self) -> Result<Compute, String> {
        if self.upright.is_none() {
            let bindings = [vk::DescriptorType::STORAGE_IMAGE, vk::DescriptorType::STORAGE_BUFFER];
            self.upright = Some(self.compute(UPRIGHT_SPIRV, &bindings, 2 * 4)?);
        }
        Ok(self.upright.expect("made above"))
    }

    /// the pipeline textures are read out of depth buffers with, made the
    /// first time.
    fn depth_pipeline(&mut self) -> Result<Compute, String> {
        if self.depth.is_none() {
            let bindings = [vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorType::STORAGE_IMAGE];
            self.depth = Some(self.compute(DEPTH_SPIRV, &bindings, 7 * 4)?);
        }
        Ok(self.depth.expect("made above"))
    }

    /// whether the batch has descriptor sets left for another draw, after
    /// those held back or waiting to go into twins.
    fn sets_fit(&mut self) -> bool {
        let more = self.held.len() + self.twin_draws.len() + SPARE_SETS;
        self.pushes || self.sets.room(more, || set_pool(&self.device))
    }

    /// binds what the writes say for the draws or dispatches recorded next,
    /// pushed or in a new set of the batch's, which holds nothing else.
    fn bind(&mut self, point: vk::PipelineBindPoint, layout: vk::PipelineLayout, set_layout: vk::DescriptorSetLayout, writes: &mut [vk::WriteDescriptorSet]) -> Result<(), String> {
        // Qualcomm's driver lets a push for compute disturb the draws' too,
        // so the next draw brings all of its own again
        if point == vk::PipelineBindPoint::COMPUTE {
            self.pushed = [None; BINDINGS];
        }
        if self.pushes {
            // SAFETY: recording, and the layout is made for pushes
            unsafe { self.push.cmd_push_descriptor_set(self.commands, point, layout, 0, writes) };
            return Ok(());
        }
        let pool = self.sets.next(|| set_pool(&self.device))?;
        let layouts = [set_layout];
        let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts);
        let mut set = vk::DescriptorSet::null();
        // SAFETY: the pool and the set are the batch's, which is recording, and
        // the pool is reset only once the GPU is done with it. allocated
        // without ash's wrapper, which makes a Vec for each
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

    /// a compute pipeline running spirv, with a descriptor per binding, see
    /// bind, and push constants of push bytes.
    fn compute(&self, spirv: &[u8], bindings: &[vk::DescriptorType], push: u32) -> Result<Compute, String> {
        debug_assert!(bindings.iter().all(|kind| SET_SIZES.iter().any(|&(of, most)| of == *kind && bindings.iter().filter(|b| *b == kind).count() <= most as usize)));
        // SAFETY: plain object creation on our device, with create infos
        // that live as long as each call
        unsafe {
            let words = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|e| e.to_string())?;
            let shader = self
                .device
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
            let set_layout = self
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().flags(set_layout_flags(self.pushes)).bindings(&bindings),
                    None,
                )
                .map_err(vk_error("create a descriptor set layout"))?;
            let set_layouts = [set_layout];
            let ranges = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(push)];
            let layout = self
                .device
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
            let pipeline = self
                .device
                .create_compute_pipelines(self.pipeline_cache, &[info], None)
                .map_err(|(_, error)| format!("could not create a pipeline, {error}"))?[0];
            Ok(Compute { shader, set_layout, layout, pipeline })
        }
    }

    /// a buffer in the GPU's own memory of at least size bytes for depth
    /// samples on their way to a texture, grown when it has to be.
    fn samples(&mut self, size: u64) -> Result<vk::Buffer, String> {
        if let Some(samples) = self.samples.as_ref().filter(|samples| samples.size >= size) {
            return Ok(samples.buffer);
        }
        // the batch before may still use the old one
        self.submit()?;
        self.wait()?;
        self.begin()?;
        if let Some(old) = self.samples.take() {
            // SAFETY: the GPU is done with everything that used it
            unsafe {
                self.device.destroy_buffer(old.buffer, None);
                self.device.free_memory(old.memory, None);
            }
        }
        let size = size.next_power_of_two();
        // SAFETY: plain object creation on our device
        unsafe {
            let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
            let buffer = self
                .device
                .create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE), None)
                .map_err(vk_error("create a buffer"))?;
            let requirements = self.device.get_buffer_memory_requirements(buffer);
            let (memory, _) = self.allocate(requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            self.device.bind_buffer_memory(buffer, memory, 0).map_err(vk_error("bind buffer memory"))?;
            self.samples = Some(Local { buffer, memory, size });
            Ok(buffer)
        }
    }

    /// hands the batch being recorded to the GPU without waiting for it.
    /// recording goes on in another command buffer, once the GPU is done
    /// with the batch that used it last.
    fn submit(&mut self) -> Result<(), String> {
        let _timed = crate::timed(4);
        if !self.recording {
            return Ok(());
        }
        self.end_rendering();
        self.mark(Work::Other, true);
        if let Some(&pool) = self.timing.as_ref().and_then(|timing| timing.statistics.as_ref()?.get(&self.commands)) {
            // SAFETY: begun when the batch began, outside rendering
            unsafe { self.device.cmd_end_query(self.commands, pool, 0) };
        }
        self.retire_finished()?;
        if self.free.is_empty() {
            let t = std::time::Instant::now();
            let done = self.block(Wait::Room);
            note_caller(Caller::Room, t);
            done?;
        }
        // SAFETY: the command buffer is recording and gets submitted once
        unsafe {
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

        // textures nobody drew with for a while go, long after the GPU
        // last used them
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

    /// textures whose texels only this still holds go once no batch in
    /// flight reads them: the key is the texels' address, so no draw can ask
    /// for them again. one a title animates leaves one behind each change.
    fn let_go_of_replaced_textures(&mut self) {
        // looking at every texture's count takes a while, so not each batch
        if self.batch % 4 != 0 {
            return;
        }
        let oldest = self.in_flight.front().and_then(|frame| frame.pending).unwrap_or(self.batch);
        let gone = self.textures.iter().filter(|(_, t)| t.used < oldest && Arc::strong_count(&t._texels) == 1);
        // a few at a time, as each takes the driver a while
        let gone: Vec<usize> = gone.map(|(&key, _)| key).take(16).collect();
        for key in gone {
            if let Some(texture) = self.textures.remove(&key) {
                crate::tally(3, 1);
                self.destroy_image(&texture.image);
            }
        }
    }

    /// whether the pictures take most of the room they may, in bytes or in
    /// how many there are.
    fn crowded(&self) -> bool {
        self.replaced_bytes > self.replaced_budget / 8 * 7 || self.replaced.len() > self.replaced_most / 8 * 7
    }

    /// pictures read for textures no longer drawn go rather than wait in
    /// memory to be uploaded. uploaded ones stay, unless they take most of
    /// the room they may, when those unused for a second or so go, the
    /// longest unused first, none a batch in flight may still read.
    fn let_go_of_pictures(&mut self) {
        let batch = self.batch;
        self.waiting.retain(|_, (material, asked)| {
            let wanted = batch - *asked <= WAITING_IDLE;
            if !wanted {
                material.release();
            }
            wanted
        });
        // copies done for textures no longer drawn, their buffers are free
        let idle: Vec<u64> = self.copying.iter().filter(|(_, copy)| batch - copy.used > WAITING_IDLE && copy.done.load(Ordering::Acquire)).map(|(&hash, _)| hash).collect();
        for hash in idle {
            if let Some(copy) = self.copying.remove(&hash) {
                self.keep_staging(copy.staging);
            }
        }
        // a line typed out leaves a picture for each letter
        let outgrown: Vec<u64> = self.outgrown.iter().copied().filter(|hash| self.replaced.get(hash).is_none_or(|replaced| batch - replaced.used > REPLACED_IDLE)).take(LET_GO).collect();
        for hash in outgrown {
            self.outgrown.remove(&hash);
            self.drop_replaced(hash);
        }
        let upscaled_budget = self.upscaled_budget.min(self.replaced_budget / 2);
        if !self.crowded() && self.upscaled_bytes <= upscaled_budget / 8 * 7 {
            return;
        }
        // textures upscaled before the pack's pictures
        let mut idle: Vec<(bool, u64, u64)> = self
            .replaced
            .iter()
            .filter(|(_, replaced)| batch - replaced.used > REPLACED_IDLE)
            .map(|(&hash, replaced)| (!replaced.upscaled, replaced.used, hash))
            .collect();
        idle.sort_unstable();
        // the rest in the next batches, while they still take most of it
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

    /// waits for the GPU to finish everything handed to it.
    fn wait(&mut self) -> Result<(), String> {
        while !self.in_flight.is_empty() {
            self.block(Wait::Done)?;
        }
        Ok(())
    }

    /// waits for a batch, handing it to the GPU first if it is the one
    /// being recorded.
    fn wait_for(&mut self, batch: u64) -> Result<(), String> {
        if batch == self.batch {
            self.submit()?;
        }
        while self.in_flight.front().is_some_and(|frame| frame.pending.is_some_and(|pending| pending <= batch)) {
            self.block(Wait::Done)?;
        }
        Ok(())
    }

    /// retires the oldest batch in flight, timing the wait for it when the
    /// GPU's times are being measured.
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

    /// frees the batches the GPU already finished, oldest first.
    fn retire_finished(&mut self) -> Result<(), String> {
        while let Some(frame) = self.in_flight.front() {
            // SAFETY: a fence of ours, submitted with its batch
            let done = unsafe { self.device.get_fence_status(frame.fence) }.map_err(vk_error("ask the GPU"))?;
            if !done {
                break;
            }
            self.retire_oldest()?;
        }
        Ok(())
    }

    /// waits for the oldest batch in flight and frees what it used.
    fn retire_oldest(&mut self) -> Result<(), String> {
        let Some(mut frame) = self.in_flight.pop_front() else { return Ok(()) };
        // SAFETY: the fence belongs to the batch, and the command buffer is
        // reset only once the GPU is done with it
        unsafe {
            let start = std::time::Instant::now();
            GPU_WAITING.store(true, Ordering::Relaxed);
            let waited = self.device.wait_for_fences(&[frame.fence], true, u64::MAX);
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
        self.add_times(frame.commands)?;
        self.free.push(frame);
        // the buffers pictures were uploaded from in it
        if let Some(batch) = batch {
            let (done, waiting) = std::mem::take(&mut self.staged).into_iter().partition(|&(staged, _)| staged <= batch);
            self.staged = waiting;
            for (_, buffer) in done {
                self.keep_staging(buffer);
            }
        }
        // pictures for screens are read out before a later batch can draw
        // over them
        for index in 0..self.surfaces.len() {
            let finished = self.surfaces[index].screen.as_ref().is_some_and(|capture| capture.watched && Some(capture.batch) == batch);
            if finished {
                self.read_picture(index)?;
            }
        }
        Ok(())
    }

    /// writes the given surfaces back to guest memory, from their captures
    /// when those still hold them, else running the batch and reading them
    /// back.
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
            // running the others may have finished it already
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
                // SAFETY: the memory is mapped and the GPU is done with it
                unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
            }
            // SAFETY: the batch that filled the buffer is done, and nothing
            // writes it again before this returns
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

    /// runs what the batch recorded, then reads the given surfaces back and
    /// writes them to guest memory.
    fn run<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        self.begin()?;
        self.end_rendering();

        let total: u64 = dirty.iter().map(|&i| self.readback_size(&self.surfaces[i])).sum();
        if total > self.readback.as_ref().map_or(0, |b| b.size) {
            if let Some(old) = self.readback.take() {
                // SAFETY: the old buffer was last used by a batch already
                // waited for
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
            // SAFETY: the memory is mapped and the GPU is done with it
            unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
        }
        let mapped = readback.mapped;
        for (&i, &offset) in dirty.iter().zip(&offsets) {
            // SAFETY: the GPU finished writing the buffer, and the range was
            // sized for this surface
            let data = unsafe { std::slice::from_raw_parts(mapped.add(offset as usize), self.readback_size(&self.surfaces[i]) as usize) };
            match self.readback_factor(&self.surfaces[i]) {
                1 => self.store(memory, i, data),
                n => {
                    let (width, height) = (self.surfaces[i].width, self.surfaces[i].height);
                    let data = scale_down_depth(data, width, height, n);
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

    /// by how much the image a surface comes back through is bigger than it
    /// is. one with no image at the console's resolution, a depth buffer on a
    /// GPU that can't blit them, comes back at its scaled size and is scaled
    /// down on the host. only whole scales come without a native depth image,
    /// set_scale keeps half off then.
    fn readback_factor(&self, s: &Surface) -> u32 {
        let scale = self.scale2 / 2;
        if scale > 1 && s.native.is_none() && matches!(s.kind, Kind::Depth(_)) { scale } else { 1 }
    }

    /// the room a surface comes back in, colors as RGBA, depth as a word and
    /// stencil as a byte per sample.
    fn readback_size(&self, s: &Surface) -> u64 {
        let n = self.readback_factor(s);
        let pixels = (s.width * s.height * n * n) as u64;
        match s.kind {
            Kind::Color(_) => pixels * 4,
            Kind::Depth(_) => pixels * 5,
        }
    }

    /// records copying surfaces into a host buffer big enough for them, one
    /// after another, and gives where each goes.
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
            let n = self.readback_factor(s);
            let extent = vk::Extent3D { width: s.width * n, height: s.height * n, depth: 1 };
            let region = |at: u64, aspect: vk::ImageAspectFlags| {
                vk::BufferImageCopy::default()
                    .buffer_offset(at)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                    .image_extent(extent)
            };
            let pixels = (s.width * s.height * n * n) as u64;
            let regions: Vec<_> = match s.kind {
                Kind::Color(_) => vec![region(offset, vk::ImageAspectFlags::COLOR)],
                Kind::Depth(_) => vec![
                    region(offset, vk::ImageAspectFlags::DEPTH),
                    region(offset + pixels * 4, vk::ImageAspectFlags::STENCIL),
                ],
            };
            let image = s.native.as_ref().unwrap_or(&s.image).image;
            // SAFETY: recording, outside rendering, into a buffer big enough
            // for every region
            unsafe { self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::GENERAL, readback, &regions) };
            offsets.push(offset);
            offset += self.readback_size(s);
        }
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // SAFETY: recording
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host)) };

        offsets
    }

    /// writes what the GPU read back of a surface to guest memory.
    fn store<M: GpuMemory>(&mut self, memory: &mut M, index: usize, data: &[u8]) {
        // the drawing goes over some rows of a shadow a pixel stood in for
        self.surfaces[index].shadow();
        let s = &self.surfaces[index];
        let (width, height, kind, tiled) = (s.width, s.height, s.kind, s.tiled);
        // only the rows drawn, the others can be another buffer's by now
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
            // the image still matches what memory held where it did before,
            // and the rows written hold what it drew, what memory kept
            // instead shows as a change the next time it is looked up
            surface.shadow[rows].copy_from_slice(&drawn);
        } else {
            // what memory holds now, the rows drawn and the others as they were
            memory.read(addr, &mut bytes);
            surface.shadow = bytes;
        }
        surface.dirty = None;
        surface.guarded = None;
        surface.write_guarded = None;
        surface.cleared = None;
        // where a fill wrote, the image is behind memory, which it takes
        // again before it is used, whatever the shadow came to hold
        if surface.stale.take().is_some() {
            surface.shadow.clear();
            surface.pixel = None;
            surface.watch = None;
            surface.checked = false;
        }
    }
}

/// the guest's bytes of a surface's rows as the GPU drew them, from its
/// pixels as they came back, bottom row first. the other rows are zero.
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

/// encode's color rows, a loop for each format so the match leaves the
/// pixels.
fn encode_color(format: ColorFormat, tiled: bool, size: (u32, u32), rows: (u32, u32), data: &[u8], bytes: &mut [u8]) {
    fn put<const BPP: usize>(tiled: bool, (width, height): (u32, u32), (first, last): (u32, u32), data: &[u8], bytes: &mut [u8], encode: impl Fn([u8; 4], &mut [u8])) {
        // where the eight pixels of a tile's row are from its first, the
        // same in every row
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

/// the part of the rows drawn a fill wrote over since, from where they start.
fn stale_in(stale: Option<(u32, u32)>, rows: &std::ops::Range<usize>) -> Option<(usize, usize)> {
    let (from, to) = stale?;
    let (from, to) = ((from as usize).max(rows.start), (to as usize).min(rows.end));
    (from < to).then(|| (from - rows.start, to - rows.start))
}

/// keeps in the rows drawn what memory has that came after the drawing. what
/// was written over the buffer since the image last matched it stays, the
/// console's GPU had put its pixels in memory first. the CPU's writes and the
/// files services read have them written back first, see guard_writes, this
/// keeps what anything else wrote, but for bytes it left as they were. the
/// bytes a fill wrote over since are memory's whatever they hold.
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

/// what a write-back of the surfaces, one after another, would put in memory.
fn read_drawn(staging: &Staging, floats: bool, drawn: Vec<Drawn>) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let data = staging.wait()?;
    let mut written: Vec<(u32, Vec<u8>)> = Vec::with_capacity(drawn.len());
    for mut s in drawn {
        let row = (s.width * s.kind.bytes()) as usize;
        let rows = s.rows.0 as usize * row..s.rows.1 as usize * row;
        let start = s.addr + rows.start as u32;
        // the surfaces before are in memory by the time this one reads it
        for (addr, bytes) in &written {
            let from = start.max(*addr);
            let to = (start + s.now.len() as u32).min(addr + bytes.len() as u32);
            if from < to {
                s.now[(from - start) as usize..(to - start) as usize].copy_from_slice(&bytes[(from - addr) as usize..(to - addr) as usize]);
            }
        }
        let data = &data[s.at..s.at + s.len];
        let scaled;
        let data = match s.factor {
            1 => data,
            n => {
                scaled = scale_down_depth(data, s.width, s.height, n);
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

/// the range of memory to guard for the rows drawn, which joins the rows
/// guarded before, none when they all were.
fn widen(guarded: &mut Option<(u32, u32)>, dirty: Option<(u32, u32)>, addr: u32, row: u32) -> Option<(u32, u32)> {
    let (start, end) = dirty?;
    if guarded.is_some_and(|(from, to)| from <= start && end <= to) {
        return None;
    }
    // all of it, which overlaps what was guarded before and joins it
    let (start, end) = guarded.map_or((start, end), |(from, to)| (from.min(start), to.max(end)));
    *guarded = Some((start, end));
    Some((addr + start * row, (end - start) * row))
}

/// a color format as the transfer shader numbers it, the register's value.
pub(crate) fn format_index(format: ColorFormat) -> i32 {
    match format {
        ColorFormat::Rgba8 => 0,
        ColorFormat::Rgb8 => 1,
        ColorFormat::Rgb565 => 2,
        ColorFormat::Rgb5A1 => 3,
        ColorFormat::Rgba4 => 4,
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        // the compiler first, it uses the cache, the layout and the modules
        let unclaimed = self.compiler.finish();
        // SAFETY: waits for the GPU before anything it uses goes
        unsafe {
            let _ = self.device.device_wait_idle();
            self.drop_occlusion();
            self.drop_films();
            // threads still copying write into staging buffers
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
                    save_keys(&keys_path(path), &keys, self.dynamic);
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
            for compute in [&self.transfer, &self.depth, &self.upright, &self.upright_image].into_iter().flatten() {
                self.device.destroy_pipeline(compute.pipeline, None);
                self.device.destroy_pipeline_layout(compute.layout, None);
                self.device.destroy_descriptor_set_layout(compute.set_layout, None);
                self.device.destroy_shader_module(compute.shader, None);
            }
            if let Some(samples) = &self.samples {
                self.device.destroy_buffer(samples.buffer, None);
                self.device.free_memory(samples.memory, None);
            }
            for &pipeline in self.pipelines.values().chain(&unclaimed) {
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
            self.device.destroy_command_pool(self.pool, None);
            // the device goes with the last of the presenter and this
        }
    }
}

// SAFETY: the mapped pointers belong to buffers only this value uses, and
// Vulkan handles may move between threads
unsafe impl Send for Hardware {}

/// the part of a buffer's upright picture a screen shows. a row of the
/// buffer is a column of the picture, and a row's first pixels are the
/// bottom of the screen, a longer row reaches past its top.
/// a surface's native copy, its first row of memory last, turned the way the
/// screen shows it: a row of memory is a column, from the bottom up.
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

/// the Vulkan logic op for one of the PICA's.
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

/// texels, rows of width, at n times their size each way, each the square
/// of them that a nearest blit up makes of it.
/// set_scale's scale2 for a scale asked, 0 for half.
fn scale2_for(scale: u32, depth_blits: bool, max_image_size: u32) -> u32 {
    // half needs depth buffers blitted down and up: the CPU's way scales by
    // whole numbers only
    if scale == 0 && depth_blits {
        return 1;
    }
    if scale == 0 {
        log::warn!("0.5x resolution needs a GPU that blits depth buffers, drawing at 1x");
    }
    // up to 8, and no more than keeps the largest buffers, 1024 pixels
    // across, within what the GPU makes
    scale.clamp(1, 8).min((max_image_size / 1024).max(1)) * 2
}

/// a size or offset in console pixels as drawn at scale2, twice the scale.
/// at half an odd one rounds down: an edge at an odd console pixel moves half
/// a console pixel up or left, and an odd-sized rectangle is measured between
/// its rounded edges (scaled(end) - scaled(start)), not its size rounded, so
/// neighbouring ones still meet.
pub(crate) fn scaled(size: u32, scale2: u32) -> u32 {
    size * scale2 / 2
}

fn scale_up<T: Copy>(texels: &[T], width: u32, height: u32, n: u32) -> Vec<T> {
    let (width, height, n) = (width as usize, height as usize, n as usize);
    let mut scaled = Vec::with_capacity(texels.len() * n * n);
    for row in texels.chunks(width).take(height) {
        let start = scaled.len();
        scaled.extend(row.iter().flat_map(|&texel| std::iter::repeat_n(texel, n)));
        for _ in 1..n {
            scaled.extend_from_within(start..start + width * n);
        }
    }
    scaled
}

/// a depth buffer read back at n times its size, its words then its
/// stencil bytes, at its own size, each pixel the one a nearest blit down
/// takes, the one at the middle of the square it was scaled to. at an even
/// n the middle falls between two texels, where GPUs' blits pick either
/// one as their rounding goes, and this takes the one the spec's floor does.
fn scale_down_depth(data: &[u8], width: u32, height: u32, n: u32) -> Vec<u8> {
    let (width, height, n) = (width as usize, height as usize, n as usize);
    let scaled = width * n;
    let (words, stencil) = data.split_at(width * height * n * n * 4);
    let mut out = vec![0u8; width * height * 5];
    let (out_words, out_stencil) = out.split_at_mut(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let from = (y * n + n / 2) * scaled + x * n + n / 2;
            let to = y * width + x;
            out_words[to * 4..to * 4 + 4].copy_from_slice(&words[from * 4..from * 4 + 4]);
            out_stencil[to] = stencil[from];
        }
    }
    out
}

/// the float FLOAT_DEPTH_FORMAT holds a 24-bit depth as, the one nearest
/// what it stands for, which clearing a depth buffer to it gives in either
/// format. d24_from_float gives the 24 bits back.
fn float_depth(d24: u32) -> f32 {
    d24 as f32 / 16_777_215.0
}

/// the 24-bit depth nearest a float one, a half going up, as depth.comp
/// works it out too, and as DEPTH_FORMAT would hold what was drawn, give or
/// take how the GPU rounds halves.
fn d24_from_float(depth: f32) -> u32 {
    (depth as f64 * 16_777_215.0 + 0.5).floor().clamp(0.0, 16_777_215.0) as u32
}

/// whether the renderer can draw on a GPU, Vulkan 1.3, push descriptors,
/// depth clamping and a depth format, see depth_format.
fn renders_on(instance: &ash::Instance, device: vk::PhysicalDevice) -> bool {
    // SAFETY: queries on a GPU of the instance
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

/// the format a GPU draws depth buffers into, DEPTH_FORMAT, the console's
/// 24 bits, or where it can't, FLOAT_DEPTH_FORMAT. Vulkan has every GPU do
/// one of the two, AMD's and Apple's only the floats. ZAKURO_FLOAT_DEPTH set has the
/// floats wherever the GPU does them, to tell the two apart.
fn depth_format(instance: &ash::Instance, device: vk::PhysicalDevice) -> Option<vk::Format> {
    let draws_into = |format| {
        // SAFETY: a query on a GPU of the instance
        let features = unsafe { instance.get_physical_device_format_properties(device, format) }.optimal_tiling_features;
        features.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
    };
    let mut formats = [DEPTH_FORMAT, FLOAT_DEPTH_FORMAT];
    if crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_FLOAT_DEPTH").is_some(), |options| options.float_depth) {
        formats.reverse();
    }
    formats.into_iter().find(|&format| draws_into(format))
}

/// whether the renderer can draw on a GPU through a family of its queues,
/// which has to do compute as well, for display transfers.
pub(crate) fn can_render(instance: &ash::Instance, device: vk::PhysicalDevice, family: u32) -> bool {
    // SAFETY: as above
    let families = unsafe { instance.get_physical_device_queue_family_properties(device) };
    let both = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
    families.get(family as usize).is_some_and(|f| f.queue_flags.contains(both)) && renders_on(instance, device)
}

/// a device the renderer draws with, on a GPU can_render or pick chose,
/// with the extensions given besides its own. it owns the instance from then
/// on, destroying it when it goes, which stays the caller's when it fails.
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
    // SAFETY: the physical device came from this instance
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
    // what the GPU shades counted along with its times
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
    // the cache control, to make a pipeline only when the cache on disk
    // has it, every Vulkan 1.3 device does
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
    // SAFETY: the caller checked the device has all of this
    let device = unsafe { instance.create_device(physical, &info, None) }.map_err(vk_error("create a device"))?;
    // SAFETY: a queue the device was made with
    let queue = unsafe { device.get_device_queue(family, 0) };
    let (_entry, instance) = (entry.clone(), instance.clone());
    // SAFETY: the physical device came from this instance
    let limits = unsafe { instance.get_physical_device_properties(physical) }.limits;
    let anisotropy = if anisotropic { limits.max_sampler_anisotropy } else { 1.0 };
    Ok(SharedDevice { _entry, instance, physical, family, device, queue, logic_ops, statistics, anisotropy, dynamic })
}

/// the samples of anisotropic filtering asked for, 1 for none.
fn anisotropy() -> f32 {
    crate::backend::renderer_options().map_or(1, |options| options.anisotropy) as f32
}

/// which of the blend state the device lets draws set as they go, none
/// with ZAKURO_STATIC_BLEND set, to compare the two.
fn dynamic_state(instance: &ash::Instance, physical: vk::PhysicalDevice, logic_ops: bool) -> Dynamic {
    if crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_STATIC_BLEND").is_some(), |options| options.static_blend) {
        return Dynamic::default();
    }
    // SAFETY: the physical device came from this instance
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
        // SAFETY: as above, with a chain of structures that live as long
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

/// a device of the renderer's own, on the GPU pick chooses.
pub(crate) fn own_device() -> Result<SharedDevice, String> {
    let entry = crate::instance::entry().map_err(|e| format!("no Vulkan loader, {e}"))?;
    let app = vk::ApplicationInfo::default().application_name(c"zakuro").api_version(vk::API_VERSION_1_3);
    let instance = crate::instance::new(&entry, &app, &[]).map_err(vk_error("create an instance"))?;
    let made = pick(&instance).and_then(|(physical, family)| render_device(&entry, &instance, physical, family, &[]));
    if made.is_err() {
        // SAFETY: nothing made from the instance is left
        unsafe { instance.destroy_instance(None) };
    }
    made
}

/// the device to draw with and its graphics queue family, a discrete GPU
/// when there is one.
fn pick(instance: &ash::Instance) -> Result<(vk::PhysicalDevice, u32), String> {
    // SAFETY: queries on an instance we own
    let devices = unsafe { instance.enumerate_physical_devices() }.map_err(vk_error("list the GPUs"))?;
    let mut best: Option<(u32, vk::PhysicalDevice, u32)> = None;
    for device in devices {
        // SAFETY: as above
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
    fn descriptors_go_into_sets_on_qualcomms_driver_or_as_chosen() {
        let drivers = [vk::DriverId::QUALCOMM_PROPRIETARY, vk::DriverId::MESA_TURNIP, vk::DriverId::NVIDIA_PROPRIETARY];
        assert_eq!(drivers.map(|driver| uses_sets(None, driver)), [true, false, false]);
        assert_eq!(drivers.map(|driver| uses_sets(Some(true), driver)), [true; 3]);
        assert_eq!(drivers.map(|driver| uses_sets(Some(false), driver)), [false; 3]);
    }

    /// pools fill one after another, are made once and used again, and stay
    /// within bounds, or within those there are when no more can be made.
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
        // only the pools used are reset
        sets.next(no_more).unwrap();
        assert_eq!(sets.recycle().len(), 1);

        // room ahead of a draw, without a pool more than it takes
        assert!(sets.room(3 * POOL_SETS, no_more));
        assert!(!sets.room(3 * POOL_SETS + 1, no_more));
        assert!(sets.room(3 * POOL_SETS + 1, make));
        assert_eq!(made.get(), 4);
        assert!(!sets.room(MOST_POOLS * POOL_SETS + 1, make));
        assert_eq!(made.get(), MOST_POOLS as u64);

        // a full batch says so, a dispatch still gets its set, and the next
        // batch has room again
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

    /// whole scales size everything as the integer code did, and half
    /// halves the screens, odd sizes rounding down.
    /// reading a drawn color buffer back against a pixel at a time, then
    /// timed: cargo test --release --features vulkan store_speed --
    /// --ignored --nocapture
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
            // a viewport's float scale is exact too
            assert_eq!(399.5 * (scale * 2) as f32 / 2.0, 399.5 * scale as f32);
            // a scissor's signed offset
            assert_eq!(37 * (scale * 2) as i32 / 2, 37 * scale as i32);
        }
        // the screens at half: 400x240 top, 320x240 bottom, 3D's right eye the top's
        assert_eq!((scaled(400, 1), scaled(240, 1)), (200, 120));
        assert_eq!((scaled(320, 1), scaled(240, 1)), (160, 120));
        // odd sizes round down, odd edges measured between rounded edges meet
        assert_eq!([1, 3, 5, 239].map(|size| scaled(size, 1)), [0, 1, 2, 119]);
        let (first, count) = (3, 5);
        assert_eq!(scaled(first + count, 1) - scaled(first, 1), 3);
        assert_eq!(scaled(first, 1) + (scaled(first + count, 1) - scaled(first, 1)) + (scaled(240, 1) - scaled(first + count, 1)), 120);
        // the cache of pack pictures keeps its floor
        assert_eq!(scaled(1024, 1).next_power_of_two().max(4096), 4096);
    }

    /// half asks for depth blits, else draws at 1x; whole scales are as before.
    #[test]
    fn half_needs_depth_blits_and_whole_scales_are_unchanged() {
        assert_eq!(scale2_for(0, true, 16384), 1);
        assert_eq!(scale2_for(0, false, 16384), 2);
        for scale in 1..=10u32 {
            assert_eq!(scale2_for(scale, true, 16384), scale.clamp(1, 8).min(16) * 2);
            assert_eq!(scale2_for(scale, false, 4096), scale.clamp(1, 8).min(4) * 2);
        }
    }

    /// a crop at half takes the rows between the halved edges.
    #[test]
    fn crop_at_half_takes_the_halved_rect() {
        // a 4x2-pixel picture of a 8 pixel wide, 4 row surface (upright: 4 wide, 8 tall at 1x)
        let screen = ScreenRef { addr: 0, size: (8, 4), format: crate::format::ColorFormat::Rgba8, batch: 0, rows: (2, 2), columns: 6 };
        let image: Vec<u8> = (0..(2 * 4 * 4) as u8).collect();
        // upright 2 wide (rows 4 / 2), 4 tall (row_pixels 8 / 2): columns 1..2, rows 1..4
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

    /// textures nothing draws with go a few a batch, not all at once, and
    /// all of them in the end.
    #[test]
    fn stale_textures_go_a_few_a_batch() {
        assert_eq!((going(3, LET_GO), going(100, LET_GO), going(6400, LET_GO), going(5, 0)), (3, LET_GO, 100, 0));
        let Ok(mut hardware) = Hardware::new() else { return };
        for key in 0..20 {
            hardware.begin().unwrap();
            let image = hardware.image(8, 8, COLOR_FORMAT, vk::ImageUsageFlags::SAMPLED, vk::ImageAspectFlags::COLOR).unwrap();
            hardware.textures.insert(key, Texture { image, _texels: Arc::from([[0u8; 4]; 64]), used: hardware.batch });
        }
        // held here, so that being old is all they go for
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

    /// a texture no one can draw with again goes early, but not while a batch
    /// in flight may read it, and one still held stays.
    #[test]
    fn replaced_textures_go_once_the_gpu_is_done() {
        let Ok(mut hardware) = Hardware::new() else { return };
        let held: Arc<[[u8; 4]]> = Arc::from([[0u8; 4]; 64]);
        hardware.begin().unwrap();
        for (key, texels) in [(1, held.clone()), (2, Arc::from([[1u8; 4]; 64]))] {
            let image = hardware.image(8, 8, COLOR_FORMAT, vk::ImageUsageFlags::SAMPLED, vk::ImageAspectFlags::COLOR).unwrap();
            hardware.textures.insert(key, Texture { image, _texels: texels, used: hardware.batch });
        }
        // handed over and not yet known to be done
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

    fn sample_keys() -> Vec<PipelineKey> {
        let mut fragment = GENERIC;
        fragment[3] = 0xDEAD_BEEF;
        vec![
            PipelineKey { blend: Some(0x1234_5678), logic_op: None, mask: 0xA, depth: true, vertex: VertexStage::Interpreted, fragment },
            PipelineKey { blend: None, logic_op: Some(LogicOp::OrInverted), mask: 0xF, depth: false, vertex: VertexStage::Placed, fragment: GENERIC },
        ]
    }

    #[test]
    fn pipeline_keys_round_trip_and_bad_files_are_ignored() {
        let dynamic = Dynamic { blend: true, logic_op: false };
        let keys = sample_keys();
        let bytes = encode_keys(&keys, dynamic);
        assert_eq!(decode_keys(&bytes, dynamic), keys);
        assert!(decode_keys(&bytes, Dynamic::default()).is_empty(), "another blend state");
        for cut in [0, 3, 11, 12 + KEY_BYTES / 2, bytes.len() - 1] {
            assert!(decode_keys(&bytes[..cut], dynamic).is_empty(), "cut at {cut}");
        }
        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert!(decode_keys(&bad, dynamic).is_empty());
        let mut bad = bytes.clone();
        bad[13] = 200;
        assert!(decode_keys(&bad, dynamic).is_empty(), "unknown logic op");
        let path = std::env::temp_dir().join(format!("zakuro-keys-{}.keys", std::process::id()));
        save_keys(&path, &keys, dynamic);
        assert_eq!(read_keys(&path, dynamic), keys);
        std::fs::write(&path, b"junk").unwrap();
        assert!(read_keys(&path, dynamic).is_empty());
        let _ = std::fs::remove_file(&path);
        assert!(read_keys(&path, dynamic).is_empty(), "missing");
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

    /// a picture copied on another thread waits for a refresh with time left
    /// before it uploads, and then does.
    #[test]
    fn copied_pictures_keep_to_the_refreshs_time() {
        let Ok(mut hardware) = Hardware::new() else { return };
        // more than goes through the ring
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

    /// tables apart in any one entry, in its value or its step, by any
    /// one bit, never share a hash, and the same entries always do.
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

    /// a block gathered with the words of the last one staged is read from
    /// where that went, any other is staged anew, and nothing is read from
    /// a batch handed over.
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

    /// what a surface keeps of guest memory, through a pixel standing in for
    /// its shadow or not, is what the plain bytes would be, after uploads of
    /// memory of one pixel or not, fills over all of it or rows of it, and
    /// write-backs that have the bytes written out.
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
            };
            let (size, bpp, row) = (surface.size() as usize, kind.bytes() as usize, surface.row_bytes() as usize);
            // the bytes the shadow stands for, none before the first upload
            let mut bytes: Option<Vec<u8>> = None;
            let mut pixel: Vec<u8> = vec![0; bpp];
            for step in 0..300 {
                // a pixel of its own, or the last one again
                if random(2) == 0 {
                    pixel = (0..bpp).map(|_| random(256) as u8).collect();
                }
                match random(5) {
                    0 | 1 => {
                        // an upload of memory, of one pixel or not
                        let mut uploaded = pixel.repeat(size / bpp);
                        if random(2) == 0 {
                            uploaded[random(size)] ^= 1 + random(255) as u8;
                        }
                        surface.keep(&uploaded);
                        bytes = Some(uploaded);
                    }
                    2 => {
                        // a fill over all of it
                        surface.keep_pixel(&pixel);
                        bytes = Some(pixel.repeat(size / bpp));
                    }
                    3 => {
                        // a fill over rows of tiles
                        let from = random(height as usize / 8) * 8;
                        let to = from + 8 * (1 + random((height as usize - from) / 8));
                        surface.keep_rows(from * row..to * row, &pixel);
                        if let Some(bytes) = &mut bytes {
                            bytes[from * row..to * row].copy_from_slice(&pixel.repeat((to - from) * row / bpp));
                        }
                    }
                    _ => {
                        // a write-back, which reads the bytes and changes rows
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
                        // rows of it, as a screen shows them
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

    /// a surface checked for some rows is not taken as checked for others.
    #[test]
    fn rows_nobody_checked_do_not_count_as_checked() {
        assert!(within((0, 16), (8, 16)));
        assert!(!within((8, 16), (0, 8)));
        assert!(!within((8, 16), (0, 16)));
        assert_eq!(joined(None, (8, 16)), (8, 16));
        assert_eq!(joined(Some((8, 16)), (0, 8)), (0, 16));
        assert_eq!(joined(Some((0, 8)), (4, 24)), (0, 24));
        // the rows between were never looked at
        assert_eq!(joined(Some((0, 8)), (16, 24)), (16, 24));
    }

    /// the generic pipelines made at the start are every one a draw can ask
    /// for while the blend state is dynamic.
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
            // whether the draw is lit
            fragment[26] &= 1;
            for vertex in [VertexStage::Placed, VertexStage::Interpreted] {
                let key = PipelineKey { blend: None, logic_op: None, mask: 0xF, depth: random() & 1 != 0, vertex, fragment };
                // as pipeline_for asks for it
                assert!(made.contains(&PipelineKey { fragment: generic(&key.fragment), ..key }));
            }
        }
    }

    /// a draw of a shape never seen does not compile anything itself once
    /// the fallbacks made at the start are there, those with a blend state
    /// in the pipeline being the ones the run before drew through.
    #[test]
    fn a_new_draw_does_not_wait_for_a_compile_once_the_fallbacks_are_made() {
        let Ok(shared) = own_device().map(Arc::new) else { return };
        let dir = std::env::temp_dir().join(format!("zakuro-fallbacks-{}", std::process::id()));
        let started = || {
            let mut hardware = Hardware::with_device(shared.clone(), false, Some(dir.join("pipelines/game.bin"))).unwrap();
            hardware.waits = false;
            hardware.start_pipelines();
            let since = std::time::Instant::now();
            while hardware.compiler.outstanding > 0 {
                assert!(since.elapsed().as_secs() < 120, "the pipelines are never made");
                hardware.collect();
                thread::sleep(std::time::Duration::from_millis(1));
            }
            hardware
        };
        // a draw whose own pipeline the compiler is still on
        let draw = |hardware: &mut Hardware, blend: Option<u32>| {
            let key = PipelineKey { blend, logic_op: None, mask: 0xF, depth: true, vertex: VertexStage::Placed, fragment: [0; FRAGMENT_CONSTANTS] };
            hardware.compiler.asked.insert(key);
            hardware.pipeline_for(key, false).unwrap();
            hardware.waited[0]
        };
        let blend = Some(0x7676_0000);
        let mut first = started();
        if first.dynamic.blend {
            assert_eq!(draw(&mut first, None), 0, "one of the generic pipelines made at every start");
        }
        assert_eq!(draw(&mut first, blend), 1, "the first run has yet to learn of it");
        drop(first);
        let mut second = started();
        assert_eq!(draw(&mut second, blend), 0, "a draw compiled its own fallback");
        drop(second);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// a depth buffer scaled up and then down the way blits would comes back
    /// the same, and going down takes the middle of each square, the pixel
    /// a nearest blit takes.
    #[test]
    fn depth_scaled_up_and_down_comes_back_the_same() {
        let (width, height) = (5u32, 3u32);
        let words: Vec<u32> = (0..width * height).map(|i| 0x0100_0000 * (i % 3) + i * 0x1111).collect();
        let stencil: Vec<u8> = (0..width * height).map(|i| (i * 7) as u8).collect();
        for n in 1..=8 {
            let (up_words, up_stencil) = (scale_up(&words, width, height, n), scale_up(&stencil, width, height, n));
            assert_eq!(up_words.len(), (width * height * n * n) as usize);
            // each texel fills its square of n by n
            let scaled = (width * n) as usize;
            for (i, &word) in up_words.iter().enumerate() {
                let (x, y) = ((i % scaled) / n as usize, (i / scaled) / n as usize);
                assert_eq!(word, words[y * width as usize + x], "n {n}, texel {i}");
            }
            let mut data: Vec<u8> = up_words.iter().flat_map(|w| w.to_le_bytes()).collect();
            data.extend_from_slice(&up_stencil);
            let mut expected: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            expected.extend_from_slice(&stencil);
            assert_eq!(scale_down_depth(&data, width, height, n), expected, "n {n}");
        }
        // down, the middle of each square: x * n + n / 2, 4 * 3 + 2 at 4x
        let n = 4;
        let mut data = vec![0u8; (width * height * n * n * 5) as usize];
        let scaled = width * n;
        let at = (2 * n + n / 2) * scaled + 3 * n + n / 2;
        data[(at * 4) as usize..(at * 4 + 4) as usize].copy_from_slice(&0xABCDEFu32.to_le_bytes());
        data[(width * height * n * n * 4 + at) as usize] = 0x5A;
        let down = scale_down_depth(&data, width, height, n);
        let to = (2 * width + 3) as usize;
        assert_eq!(&down[to * 4..to * 4 + 4], &0xABCDEFu32.to_le_bytes());
        assert_eq!(down[(width * height) as usize * 4 + to], 0x5A);
    }

    /// every 24-bit depth held as a float comes back the same, and the
    /// floats go up as the depths do, so depth tests against them pass and
    /// fail as against the 24 bits.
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

    /// depth.comp's way of making a float into 24 bits, in floats as the
    /// GPU works them, gives what d24_from_float does, for every float from
    /// a half to one, where the two ways part the most, a spread of those
    /// below, and those past either end.
    #[test]
    fn the_depth_shader_rounds_floats_as_the_cpu_does() {
        // as depth.comp has it
        let shader = |depth: f32| -> u32 {
            // !(depth > 0.0)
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

    /// writing a color buffer up to the GPU against a pixel at a time, then
    /// timed.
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

    /// guest memory in one piece, watched a page at a time as the console's.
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

    /// what a draw costs the emulation thread past its vertices, over frames
    /// like a title's: 300 draws of 40 materials, 1 to 4 in a row of each,
    /// with a matrix of its own every one, half of them lit. run with
    /// --ignored --nocapture.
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
        // position by a matrix, the color and the coordinates as they are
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
                // two lights the scene shares, in the material's own colors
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
        // the fastest each draw went, whatever else the machine is doing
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
